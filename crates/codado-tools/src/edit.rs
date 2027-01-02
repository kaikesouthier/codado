//! `edit` tool: exact string replacement with a conservative fallback ladder.
//!
//! Matching tiers, tried in order, each requiring a unique match unless `replace_all`:
//! 1. exact match on the raw text (only when `old_string` itself contains `\r`),
//! 2. exact match on the LF view of the file (CRLF files match LF `old_string`s),
//! 3. typographic quotes / dashes / unicode spaces normalized to ASCII,
//! 4. trailing whitespace ignored per line (plus the normalization of 3).
//!
//! Matches are mapped back to the original text, so untouched bytes (CRLF, BOM, other
//! encodings) stay exactly as they were. The model is told when a fallback tier was used.

use crate::access::network_path_error;
use crate::args::{normalize_args, parse_args};
use crate::ctx::{FileEdit, FileStatus, Stamp};
use crate::fsutil::{
    LineEnding, TextEncoding, count_lines, decode_text, detect_bom, detect_line_ending, display_relative,
    encode_edit, lock_path, not_found_message, to_lf, unified_diff, with_line_ending,
};
use crate::write::{
    FileChange, META_DIFF_LINES, PROMPT_DIFF_LINES, Preview, ensure_parent, io_write_error, preview_existing,
    unreadable,
};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub struct EditTool;

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

const ALIASES: &[(&str, &str)] = &[
    ("file_path", "path"),
    ("file", "path"),
    ("filename", "path"),
    ("old_str", "old_string"),
    ("old", "old_string"),
    ("old_text", "old_string"),
    ("search", "old_string"),
    ("find", "old_string"),
    ("new_str", "new_string"),
    ("new", "new_string"),
    ("new_text", "new_string"),
    ("replace", "new_string"),
    ("replacement", "new_string"),
    ("all", "replace_all"),
];

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File to edit: absolute, or relative to the working directory"},
            "old_string": {"type": "string", "description": "Exact text to replace, copied from the file (without read's line-number prefix)"},
            "new_string": {"type": "string", "description": "Replacement text (must differ from old_string)"},
            "replace_all": {"type": "boolean", "default": false, "description": "Replace every occurrence instead of requiring exactly one"}
        },
        "required": ["path", "old_string", "new_string"],
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".to_owned(),
            description: "Replace text in a file. old_string must match the file exactly, including \
                indentation and blank lines, and must occur exactly once unless replace_all is true; include \
                enough surrounding lines to make it unique. Copy old_string from read output WITHOUT the \
                line-number prefix (number + tab). Read the file before editing it. Line endings (LF/CRLF), \
                BOM and encoding are preserved automatically; write plain \\n newlines. If there is no exact \
                match, matching is retried treating typographic quotes, dashes and unicode spaces as ASCII, \
                then ignoring trailing whitespace on each line; the result says when that happened. Use \
                replace_all for renames across a file. To create a new file use write (or edit with an \
                empty old_string on a path that does not exist)."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        crate::args::repaired(input, &schema(), ALIASES).get("path").and_then(Value::as_str).map(str::to_owned)
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        // The same reading of the arguments `run` applies: aliases, key spellings, coercions.
        let Some(args) = parsed(input) else { return unreadable("Edit", input) };
        let abs = ctx.resolve(&args.path);
        let (old, new, replace_all) = (&args.old_string, &args.new_string, args.replace_all);
        let label = display_relative(&abs, &ctx.cwd);
        let detail = match preview_existing(&abs) {
            Preview::Missing if old.is_empty() => {
                format!("Create {} ({} lines)", abs.display(), count_lines(new))
            }
            Preview::Missing => format!("Edit {} (file does not exist; the edit will fail)", abs.display()),
            Preview::Unavailable(why) => format!("Edit {} ({why})", abs.display()),
            Preview::Text(text) => match plan_edit(&text, old, new, replace_all) {
                Ok(plan) => {
                    let d = unified_diff(&to_lf(&text), &to_lf(&plan.new_text), &label, PROMPT_DIFF_LINES);
                    format!(
                        "Edit {}: {} replacement(s), +{} -{} lines\n{}",
                        abs.display(),
                        plan.count,
                        d.added,
                        d.removed,
                        d.unified
                    )
                }
                Err(_) => format!("Edit {} (old_string does not match; the edit will fail)", abs.display()),
            },
        };
        PermissionInfo { title: format!("Edit {}", args.path), detail, pattern: Some(abs.display().to_string()) }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<EditArgs>("edit", input, &schema(), ALIASES)
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(vec![ctx.resolve(&parsed(input)?.path)])
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: EditArgs = match parse_args("edit", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        if args.path.trim().is_empty() {
            return ToolOutput::error("Error: `path` is empty. Pass the file to edit.");
        }
        if args.old_string == args.new_string {
            return ToolOutput::error(
                "Error: old_string and new_string are identical, so there is nothing to change. \
                 Put the modified text in new_string.",
            );
        }
        let path = ctx.resolve(&args.path);
        if crate::is_network_path(&path) {
            return ToolOutput::error(network_path_error(&path));
        }
        if path.is_dir() {
            return ToolOutput::error(format!("Error: {} is a directory; pass a file path.", path.display()));
        }
        let _guard = lock_path(&path).await;
        let status = ctx.files.status(&path);
        match status {
            FileStatus::Missing if !args.old_string.is_empty() => {
                return ToolOutput::error(format!(
                    "{} To create a new file use write (or edit with an empty old_string).",
                    not_found_message(&path)
                ));
            }
            _ => {}
        }
        let label = display_relative(&path, &ctx.cwd);
        let p = path.clone();
        let result =
            tokio::task::spawn_blocking(move || edit_blocking(&p, &args, status, &label)).await;
        let (change, message) = match result {
            Ok(Ok(r)) => r,
            Ok(Err(msg)) => return ToolOutput::error(msg),
            Err(e) => return ToolOutput::error(format!("Error: editing {} failed unexpectedly: {e}", path.display())),
        };
        ctx.files.record_stamp(&path, change.stamp);
        let mut change = change;
        if let (Some(history), Some(edit)) = (&ctx.history, change.edit.take()) {
            history.record(edit).await;
        }
        ToolOutput::ok(message + crate::canvas::reminder(&ctx.session_id, &path)).with_metadata(change.metadata(&path))
    }
}

/// The call's arguments as `run` reads them, or `None` when they are not valid.
fn parsed(input: &Value) -> Option<EditArgs> {
    parse_args::<EditArgs>("edit", input.clone(), &schema(), ALIASES).ok()
}

/// A file that changed since it was read, or was never read with `read`, is edited only where
/// `old_string` is its exact text and occurs once: then the model has seen what it replaces (in a
/// command's output, a search, or before a restart), and nothing else is touched.
fn edit_blocking(path: &Path, args: &EditArgs, status: FileStatus, label: &str) -> Result<(FileChange, String), String> {
    let stale = status == FileStatus::Modified;
    let unread = status == FileStatus::NotRead;
    let bytes = match std::fs::read(path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("Error: cannot read {}: {e}", path.display())),
    };
    let Some(bytes) = bytes else {
        // Missing file with an empty old_string: create it.
        ensure_parent(path)?;
        std::fs::write(path, args.new_string.as_bytes()).map_err(|e| io_write_error(path, &e))?;
        let diff = unified_diff("", &to_lf(&args.new_string), label, META_DIFF_LINES);
        let lines = count_lines(&args.new_string);
        let stamp = Stamp::for_written(path, args.new_string.as_bytes());
        let edit = Some(FileEdit { path: path.to_path_buf(), before: None, after: args.new_string.as_bytes().to_vec() });
        let change = FileChange {
            created: true,
            unchanged: false,
            lines,
            bytes: args.new_string.len(),
            diff,
            notes: vec![],
            stamp,
            edit,
        };
        return Ok((change, format!("Created {} ({lines} lines).", path.display())));
    };
    if detect_bom(&bytes).is_none() && bytes.contains(&0) {
        return Err(format!(
            "Error: {} is a binary file; edit only works on text. Use write to replace it entirely.",
            path.display()
        ));
    }
    let decoded = decode_text(&bytes);
    if decoded.lossy {
        // Only UTF-16 with unpaired surrogates gets here; every other encoding decodes losslessly.
        return Err(format!(
            "Error: {} is {} text with invalid code units (shown as U+FFFD); editing it could destroy them. \
             Repair the file with the shell tool first, or ask the user how it should be handled.",
            path.display(),
            decoded.encoding.label()
        ));
    }
    let text = &decoded.text;
    let (new_text, count, tier, first_lf_start, replacement_lf_len, ranges, replacement) = if args.old_string.is_empty() {
        if !text.is_empty() {
            return Err(format!(
                "Error: old_string is empty but {} is not empty. Put the existing text you want to replace \
                 (or text next to where the new text goes) in old_string, or use write to replace the whole file.",
                path.display()
            ));
        }
        let new = args.new_string.clone();
        (new.clone(), 1, Tier::Exact, 0, to_lf(&new).len(), vec![(0, 0)], new)
    } else {
        let read_first = || {
            format!(
                "Error: {} has not been read in this session, and old_string does not match it exactly once. \
                 Read it first (read tool), then retry the edit.",
                path.display()
            )
        };
        let plan = plan_edit(text, &args.old_string, &args.new_string, args.replace_all)
            .map_err(|e| if unread { read_first() } else { e.message(path) })?;
        if unread && (plan.tier > Tier::Exact || plan.count != 1) {
            return Err(read_first());
        }
        if stale && (plan.tier > Tier::Exact || plan.count != 1) {
            return Err(format!(
                "Error: {} was modified on disk since you last read it, and old_string does not match its \
                 current content exactly once. Read the file again, then retry the edit.",
                path.display()
            ));
        }
        let lf_start = lf_offset(text, plan.first_start);
        (plan.new_text, plan.count, plan.tier, lf_start, plan.replacement_lf_len, plan.ranges, plan.replacement)
    };
    // In the file's own encoding, every byte outside the replaced ranges unchanged.
    let out_bytes = encode_edit(&decoded, &ranges, &replacement, &new_text)
        .map_err(|e| e.message(path, "nothing was changed"))?;
    std::fs::write(path, &out_bytes).map_err(|e| io_write_error(path, &e))?;
    let stamp = Stamp::for_written(path, &out_bytes);

    let old_lf = to_lf(text);
    let new_lf = to_lf(&new_text);
    let diff = unified_diff(&old_lf, &new_lf, label, META_DIFF_LINES);
    let mut msg = format!(
        "Edited {}: {} {} (+{} -{} lines).",
        path.display(),
        count,
        if count == 1 { "replacement" } else { "replacements" },
        diff.added,
        diff.removed
    );
    match tier {
        Tier::Unicode => msg.push_str(
            " Note: old_string matched only after treating typographic quotes/dashes/unicode spaces as ASCII.",
        ),
        Tier::TrailingWhitespace => {
            msg.push_str(" Note: old_string matched only after ignoring trailing whitespace on each line.")
        }
        Tier::Raw | Tier::Exact => {}
    }
    if stale {
        msg.push_str(" Note: the file had changed on disk since your last read; old_string still matched exactly.");
    }
    match decoded.encoding {
        TextEncoding::Windows1252 => msg.push_str(" (kept the file's Windows-1252 encoding)"),
        _ if decoded.mixed.is_some() => {
            msg.push_str(" (the file is not entirely valid UTF-8; bytes outside the replaced text are unchanged)")
        }
        _ => {}
    }
    if count == 1
        && count_lines(&args.new_string) <= 30
        && let Some(snippet) = snippet(&new_lf, first_lf_start, replacement_lf_len)
    {
        msg.push_str("\nResult:\n");
        msg.push_str(&snippet);
    }
    let change = FileChange {
        created: false,
        unchanged: false,
        lines: count_lines(&new_text),
        bytes: out_bytes.len(),
        diff,
        notes: vec![],
        stamp,
        edit: Some(FileEdit { path: path.to_path_buf(), before: Some(bytes), after: out_bytes }),
    };
    Ok((change, msg))
}

/// Numbered lines around `[start, start + len)` of `text` (2 lines of context each side).
fn snippet(text: &str, start: usize, len: usize) -> Option<String> {
    if start > text.len() {
        return None;
    }
    let first_line = text[..start].matches('\n').count();
    let end = (start + len).min(text.len());
    let last_line = first_line + text[start..end].trim_end_matches('\n').matches('\n').count();
    let from = first_line.saturating_sub(2);
    let to = last_line + 2;
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate().skip(from).take(to - from + 1) {
        let _ = writeln!(out, "{:>6}\t{}", i + 1, crate::text::cut_line(line, 300));
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Tier {
    Raw,
    Exact,
    Unicode,
    TrailingWhitespace,
}

impl Tier {
    fn describe(self) -> &'static str {
        match self {
            Tier::Raw | Tier::Exact => "",
            Tier::Unicode => " (after normalizing typographic quotes/dashes/spaces)",
            Tier::TrailingWhitespace => " (ignoring trailing whitespace)",
        }
    }
}

pub(crate) struct EditPlan {
    pub new_text: String,
    pub count: usize,
    pub tier: Tier,
    /// Offset of the first replaced range in the original text.
    pub first_start: usize,
    /// Length of the replacement in LF form.
    pub replacement_lf_len: usize,
    /// The replaced ranges of the original text (ascending) and what each became.
    pub ranges: Vec<(usize, usize)>,
    pub replacement: String,
}

pub(crate) enum PlanError {
    NotFound { hint: String },
    Ambiguous { count: usize, lines: Vec<usize>, tier: Tier },
}

impl PlanError {
    fn message(&self, path: &Path) -> String {
        match self {
            PlanError::NotFound { hint } => format!(
                "Error: old_string was not found in {}.{hint}",
                path.display()
            ),
            PlanError::Ambiguous { count, lines, tier } => {
                let shown: Vec<String> = lines.iter().take(20).map(usize::to_string).collect();
                let more = if lines.len() > 20 { ", ..." } else { "" };
                format!(
                    "Error: old_string matches {count} locations in {}{} (lines {}{more}). Add surrounding \
                     lines to old_string to make it unique, or set replace_all=true to replace all of them.",
                    path.display(),
                    tier.describe(),
                    shown.join(", ")
                )
            }
        }
    }
}

/// Computes the edited text. `text` is the decoded file content (original line endings).
pub(crate) fn plan_edit(text: &str, old: &str, new: &str, replace_all: bool) -> Result<EditPlan, PlanError> {
    let view = LfView::new(text);
    let old_lf = to_lf(old);
    let ending = detect_line_ending(text);

    let mut found: Option<(Tier, Vec<(usize, usize)>)> = None;
    if old.contains('\r') {
        let ranges = find_all(text, old);
        if !ranges.is_empty() {
            found = Some((Tier::Raw, ranges));
        }
    }
    if found.is_none() && !old_lf.is_empty() {
        let ranges = find_all(&view.lf, &old_lf);
        if !ranges.is_empty() {
            found = Some((Tier::Exact, ranges.into_iter().map(|(s, e)| (view.to_orig(s), view.to_orig(e))).collect()));
        }
    }
    if found.is_none() {
        let norm_text = normalize(&view.lf);
        let norm_old = normalize(&old_lf);
        if (norm_text != view.lf || norm_old != old_lf) && !norm_old.is_empty() {
            let ranges = find_all(&norm_text, &norm_old);
            if !ranges.is_empty() {
                let offsets: Vec<usize> = ranges.iter().flat_map(|&(s, e)| [s, e]).collect();
                let mapped = map_char_offsets(&norm_text, &view.lf, &offsets);
                let pairs = mapped.chunks(2).map(|c| (view.to_orig(c[0]), view.to_orig(c[1]))).collect();
                found = Some((Tier::Unicode, pairs));
            }
        }
    }
    if found.is_none() {
        let ranges = trailing_ws_matches(&view.lf, &old_lf);
        if !ranges.is_empty() {
            found = Some((
                Tier::TrailingWhitespace,
                ranges.into_iter().map(|(s, e)| (view.to_orig(s), view.to_orig(e))).collect(),
            ));
        }
    }
    let Some((tier, ranges)) = found else {
        return Err(PlanError::NotFound { hint: near_match_hint(&view.lf, &old_lf) });
    };
    if ranges.len() > 1 && !replace_all {
        let lines = line_numbers(text, ranges.iter().map(|r| r.0));
        return Err(PlanError::Ambiguous { count: ranges.len(), lines, tier });
    }
    let replacement = if tier == Tier::Raw {
        new.to_owned()
    } else if ending == LineEnding::Crlf {
        with_line_ending(new, LineEnding::Crlf)
    } else {
        to_lf(new)
    };
    let mut out = String::with_capacity(text.len() + ranges.len() * replacement.len());
    let mut last = 0;
    for &(s, e) in &ranges {
        out.push_str(&text[last..s]);
        out.push_str(&replacement);
        last = e;
    }
    out.push_str(&text[last..]);
    Ok(EditPlan {
        new_text: out,
        count: ranges.len(),
        tier,
        first_start: ranges[0].0,
        replacement_lf_len: to_lf(&replacement).len(),
        ranges,
        replacement,
    })
}

/// Non-overlapping occurrences of `needle` in `hay`, as byte ranges.
fn find_all(hay: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    hay.match_indices(needle).map(|(i, m)| (i, i + m.len())).collect()
}

/// 1-based line numbers of byte offsets (ascending) in `text`.
fn line_numbers(text: &str, offsets: impl Iterator<Item = usize>) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut line = 1;
    let mut pos = 0;
    offsets
        .map(|off| {
            let off = off.min(bytes.len());
            if off >= pos {
                line += memchr::memchr_iter(b'\n', &bytes[pos..off]).count();
                pos = off;
            }
            line
        })
        .collect()
}

/// Offset in the LF view of an offset in `text`.
fn lf_offset(text: &str, orig: usize) -> usize {
    let prefix = &text.as_bytes()[..orig.min(text.len())];
    orig - memchr::memmem::find_iter(prefix, b"\r\n").count()
}

/// The file with `\r\n` folded to `\n`, plus a map back to original offsets.
struct LfView {
    lf: String,
    /// LF-view positions of `\n`s that were `\r\n` in the original, ascending.
    crs: Vec<usize>,
}

impl LfView {
    fn new(text: &str) -> Self {
        if !text.contains("\r\n") {
            return Self { lf: text.to_owned(), crs: Vec::new() };
        }
        let mut lf = String::with_capacity(text.len());
        let mut crs = Vec::new();
        let mut last = 0;
        for i in memchr::memmem::find_iter(text.as_bytes(), b"\r\n") {
            lf.push_str(&text[last..i]);
            crs.push(lf.len());
            last = i + 1;
        }
        lf.push_str(&text[last..]);
        Self { lf, crs }
    }

    fn to_orig(&self, lf_off: usize) -> usize {
        lf_off + self.crs.partition_point(|&c| c < lf_off)
    }
}

fn normalize_char(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' | '\u{00B4}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}' => '-',
        '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
        _ => c,
    }
}

/// Char-for-char normalization (every char maps to exactly one char).
fn normalize(s: &str) -> String {
    s.chars().map(normalize_char).collect()
}

/// Maps ascending byte offsets in `norm` (= `normalize(orig)`) to byte offsets in `orig`.
fn map_char_offsets(norm: &str, orig: &str, offsets: &[usize]) -> Vec<usize> {
    let mut out = Vec::with_capacity(offsets.len());
    let mut it = norm.char_indices().zip(orig.char_indices()).peekable();
    let mut idx = 0;
    while idx < offsets.len() {
        let target = offsets[idx];
        match it.peek() {
            Some(&((n, _), (o, _))) if n == target => {
                out.push(o);
                idx += 1;
            }
            Some(&((n, _), _)) if n < target => {
                it.next();
            }
            Some(_) => {
                // Offset inside a char cannot happen for match boundaries; clamp.
                out.push(orig.len());
                idx += 1;
            }
            None => {
                out.push(orig.len());
                idx += 1;
            }
        }
    }
    out
}

/// Byte offset of the `n`-th char of `s` counted from its end.
fn offset_from_end(s: &str, n_chars: usize) -> usize {
    if n_chars == 0 {
        return s.len();
    }
    s.char_indices().rev().nth(n_chars - 1).map_or(0, |(i, _)| i)
}

/// Line-based matching that ignores trailing whitespace (and normalizes like tier 3).
///
/// Only whitespace at the end of a line is ignored. Wherever old_string's text ends a line (it is
/// followed by a newline, or ends in whitespace), the matching file line must end there too:
/// `count = 1 ` matches `count = 1` at the end of a line, never the prefix of `count = 10`.
fn trailing_ws_matches(lf: &str, old_lf: &str) -> Vec<(usize, usize)> {
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut start = 0;
    for line in lf.split('\n') {
        lines.push((start, line));
        start += line.len() + 1;
    }
    let ol: Vec<&str> = old_lf.split('\n').collect();
    if ol.len() < 2 {
        let o = normalize(old_lf.trim_end());
        if o.is_empty() || o.len() == old_lf.len() {
            return Vec::new();
        }
        // At most one candidate per line: the one ending where the line's content ends. The match
        // covers the line's own trailing whitespace, which old_string's trailing whitespace stands for.
        let o_chars = o.chars().count();
        return lines
            .iter()
            .filter_map(|&(line_start, line)| {
                let content = line.trim_end();
                normalize(content)
                    .ends_with(&o)
                    .then(|| (line_start + offset_from_end(content, o_chars), line_start + line.len()))
            })
            .collect();
    }
    let norm_lines: Vec<String> = lines.iter().map(|(_, l)| normalize(l.trim_end())).collect();
    let n = ol.len();
    let first = normalize(ol[0].trim_end());
    let last = normalize(ol[n - 1].trim_end());
    // Trailing whitespace on old_string's last line marks the end of a line, as a newline would.
    let last_ends_line = ol[n - 1].len() != ol[n - 1].trim_end().len();
    let mids: Vec<String> = ol[1..n - 1].iter().map(|l| normalize(l.trim_end())).collect();
    if first.is_empty() && last.is_empty() && mids.iter().all(String::is_empty) {
        return Vec::new();
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + n <= lines.len() {
        let ok_first = norm_lines[i].ends_with(&first);
        let ok_mids = ok_first && mids.iter().enumerate().all(|(k, m)| norm_lines[i + 1 + k] == *m);
        let last_idx = i + n - 1;
        let end = if !ok_mids {
            None
        } else if last.is_empty() && !last_ends_line {
            Some(lines[last_idx].0)
        } else if norm_lines[last_idx] == last {
            Some(lines[last_idx].0 + lines[last_idx].1.len())
        } else if !last_ends_line && norm_lines[last_idx].starts_with(&last) {
            let (line_start, line) = lines[last_idx];
            Some(line_start + crate::text::char_boundary(line, last.chars().count()))
        } else {
            None
        };
        let Some(end) = end else {
            i += 1;
            continue;
        };
        let (line_start, line) = lines[i];
        let begin = line_start + offset_from_end(line.trim_end(), first.chars().count());
        if out.last().is_none_or(|&(_, prev_end)| begin >= prev_end) {
            out.push((begin, end));
            // The next match may start on this match's last line, after its end.
            i += n - 1;
        } else {
            // Overlaps the previous match: keep looking from the next line, so a later
            // non-overlapping match is still found (and an ambiguous edit is reported).
            i += 1;
        }
    }
    out
}

fn squash(s: &str) -> String {
    normalize(s).chars().filter(|c| !c.is_whitespace()).collect()
}

/// Explains the closest whitespace-insensitive match, if any.
/// Whether every non-blank line starts like `read` output (`    12\t`).
fn has_line_number_prefixes(old_lf: &str) -> bool {
    let mut any = false;
    for line in old_lf.lines().filter(|l| !l.trim().is_empty()) {
        let rest = line.trim_start_matches(' ');
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 || !rest[digits..].starts_with('\t') {
            return false;
        }
        any = true;
    }
    any
}

fn near_match_hint(lf: &str, old_lf: &str) -> String {
    if has_line_number_prefixes(old_lf) {
        return " old_string seems to include the line-number prefixes from read output (like `    12<TAB>`); \
                remove them, they are not part of the file."
            .to_owned();
    }
    const REREAD: &str = " Re-read the file (read tool) and copy the exact current text.";
    let old_lines: Vec<&str> = old_lf.split('\n').collect();
    let file_lines: Vec<&str> = lf.split('\n').collect();
    let wanted: Vec<(usize, String)> =
        old_lines.iter().enumerate().map(|(k, l)| (k, squash(l))).filter(|(_, l)| !l.is_empty()).collect();
    let Some((first_idx, target)) = wanted.first() else {
        return REREAD.to_owned();
    };
    let squashed: Vec<String> = file_lines.iter().map(|l| squash(l)).collect();
    // How many lines of old_string the file has where they would be if it started at `base`.
    // Bounded work: with very many places to compare, their first lines decide.
    let score = |base: isize, places: usize| {
        let most = (2_000_000 / places.max(1)).max(8);
        wanted.iter().take(most).filter(|(k, w)| usize::try_from(base + *k as isize).ok().and_then(|i| squashed.get(i)) == Some(w)).count()
    };
    let candidates: Vec<usize> = squashed
        .iter()
        .enumerate()
        .filter(|(_, s)| *s == target || (target.chars().count() >= 12 && s.contains(target.as_str())))
        .map(|(i, _)| i)
        .collect();
    let mut hint = String::new();
    let scored: Vec<(usize, isize)> = candidates
        .iter()
        .map(|&i| i as isize - *first_idx as isize)
        .map(|b| (score(b, candidates.len()), b))
        .collect();
    // The candidate with the most lines in common, the first one on a tie.
    let base = match scored.iter().rev().max_by_key(|(n, _)| *n) {
        Some(&(best, base)) => {
            let ties = scored.iter().filter(|(n, _)| *n == best).count();
            if ties > 1 {
                let _ = write!(hint, " {ties} places in the file look equally close to old_string.");
                hint.push_str(REREAD);
                return hint;
            }
            let exact = file_lines.get((base + *first_idx as isize) as usize) == old_lines.get(*first_idx);
            let _ = write!(
                hint,
                " The first line of old_string matches line {} of the file{}.",
                base + *first_idx as isize + 1,
                if exact { "" } else { " only when whitespace is ignored: its indentation or spacing differs" }
            );
            base
        }
        None => {
            hint.push_str(" No line resembling the first line of old_string was found (even ignoring whitespace).");
            // The place that has the most of its other lines, if that is a good part of them.
            let mut bases: Vec<isize> = wanted
                .iter()
                .filter(|(_, w)| w.chars().count() >= 8)
                .take(50)
                .flat_map(|(k, w)| {
                    squashed.iter().enumerate().filter(move |(_, s)| *s == w).take(20).map(move |(i, _)| i as isize - *k as isize)
                })
                .collect();
            bases.sort_unstable();
            bases.dedup();
            let places = bases.len();
            match bases.into_iter().rev().map(|b| (score(b, places), b)).max_by_key(|&(n, _)| n) {
                Some((n, base)) if n * 3 >= wanted.len() => base,
                _ => {
                    hint.push_str(REREAD);
                    return hint;
                }
            }
        }
    };
    // The first real difference there, else the first one in whitespace only. What follows a final
    // newline is not a line.
    let last = old_lines.len() - usize::from(old_lines.len() > 1 && old_lines.last() == Some(&""));
    let mut differs: Option<(usize, bool)> = None;
    for (k, ol) in old_lines.iter().enumerate().take(last) {
        let Ok(fi) = usize::try_from(base + k as isize) else { continue };
        match (file_lines.get(fi), squashed.get(fi)) {
            (Some(fl), Some(s)) if *s == squash(ol) => {
                if differs.is_none() && fl != ol {
                    differs = Some((k, true));
                }
            }
            (Some(_), _) => {
                differs = Some((k, false));
                break;
            }
            _ => {
                hint.push_str(" old_string continues past the end of the file there.");
                break;
            }
        }
    }
    if let Some((k, only_space)) = differs {
        let fi = (base + k as isize) as usize;
        let _ = if only_space {
            write!(hint, " old_string line {} differs from file line {} in whitespace only (tabs, spaces or indentation).", k + 1, fi + 1)
        } else {
            write!(
                hint,
                " Starting there, old_string line {} differs from file line {}: file has `{}`, old_string has `{}`.",
                k + 1,
                fi + 1,
                crate::text::cut_line(file_lines[fi].trim(), 120),
                crate::text::cut_line(old_lines[k].trim(), 120)
            )
        };
    }
    const SHOWN: usize = 40;
    let first = usize::try_from(base).unwrap_or(0);
    let end = usize::try_from(base + last as isize + 2).unwrap_or(0).min(file_lines.len());
    // A long old_string: the lines around the difference.
    let at = differs.map_or(0, |(k, _)| k);
    let start = if end.saturating_sub(first) > SHOWN { usize::try_from(base + at as isize - SHOWN as isize / 2).unwrap_or(0).max(first) } else { first };
    let stop = end.min(start + SHOWN);
    let mut cut = start > first || stop < end;
    hint.push_str(" The file has this there now (copy old_string from it, without the line numbers):\n");
    for (i, l) in file_lines.iter().enumerate().take(stop).skip(start) {
        let shown = crate::text::cut_line(l, 400);
        cut |= shown != *l;
        let _ = writeln!(hint, "{:>6}\t{}", i + 1, shown);
    }
    if cut {
        hint.push_str("This is only a part of it.");
        hint.push_str(REREAD);
    }
    hint.truncate(hint.trim_end().len());
    hint
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, old: &str, new: &str, all: bool) -> (String, Tier) {
        match plan_edit(text, old, new, all) {
            Ok(p) => (p.new_text, p.tier),
            Err(PlanError::NotFound { hint }) => panic!("not found: {hint}"),
            Err(PlanError::Ambiguous { count, .. }) => panic!("ambiguous: {count}"),
        }
    }

    #[test]
    fn exact_lf() {
        assert_eq!(apply("a\nb\nc\n", "b\n", "B\nB2\n", false), ("a\nB\nB2\nc\n".to_owned(), Tier::Exact));
    }

    #[test]
    fn crlf_file_with_lf_old_string() {
        let (out, tier) = apply("one\r\ntwo\r\nthree\r\n", "two\nthree", "2\n3\n3b", false);
        assert_eq!(out, "one\r\n2\r\n3\r\n3b\r\n");
        assert_eq!(tier, Tier::Exact);
        // Old string beginning with a newline keeps the CRLF intact.
        let (out, _) = apply("a\r\nb\r\n", "\nb", "\nc", false);
        assert_eq!(out, "a\r\nc\r\n");
    }

    #[test]
    fn mixed_endings_only_touch_the_replaced_region() {
        let text = "a\r\nb\nc\r\nd\r\n";
        let (out, _) = apply(text, "c\nd", "C\nD", false);
        assert_eq!(out, "a\r\nb\nC\r\nD\r\n");
    }

    #[test]
    fn raw_tier_changes_line_endings_deliberately() {
        let (out, tier) = apply("a\r\nb\r\n", "a\r\n", "a\n", false);
        assert_eq!(out, "a\nb\r\n");
        assert_eq!(tier, Tier::Raw);
    }

    #[test]
    fn unicode_tier() {
        let text = "let s = \u{201C}hello\u{201D}; // it\u{2019}s \u{2014} ok\n";
        let (out, tier) = apply(text, "\"hello\"; // it's - ok", "\"bye\";", false);
        assert_eq!(out, "let s = \"bye\";\n");
        assert_eq!(tier, Tier::Unicode);
        let (out, _) = apply("x\u{00A0}=\u{00A0}1;\n", "x = 1;", "x = 2;", false);
        assert_eq!(out, "x = 2;\n");
    }

    #[test]
    fn trailing_whitespace_tier() {
        let text = "fn a() {   \n    body();  \n}\nrest\n";
        let (out, tier) = apply(text, "fn a() {\n    body();\n}", "fn a() {}", false);
        assert_eq!(out, "fn a() {}\nrest\n");
        assert_eq!(tier, Tier::TrailingWhitespace);
        // Single line with extra trailing spaces in old_string.
        let (out, tier) = apply("value = 1\n", "value = 1   ", "value = 2", false);
        assert_eq!(out, "value = 2\n");
        assert_eq!(tier, Tier::TrailingWhitespace);
    }

    fn not_found(text: &str, old: &str) -> bool {
        matches!(plan_edit(text, old, "REPLACED", false), Err(PlanError::NotFound { .. }))
    }

    #[test]
    fn trailing_whitespace_marks_a_line_end() {
        // Trimmed, `count = 1 ` is a prefix of `count = 10`; the fallback must not take it.
        assert!(not_found("count = 10\n", "count = 1 "));
        assert!(not_found("let x = foobar();\n", "let x = foo "));
        assert!(not_found("a = 1\nb = 20\n", "a = 1\nb = 2  "));
        assert!(not_found("[net]\ntimeout = 30\n", "[net]\ntimeout = 3  "));
        // ...but still matches where the file line ends, covering that line's own trailing
        // whitespace, and keeps working for fragments that do not end a line.
        assert_eq!(apply("count = 1\nnext\n", "count = 1 ", "count = 2", false).0, "count = 2\nnext\n");
        assert_eq!(apply("  x = 1\t\ny\n", "x = 1  ", "x = 2", false).0, "  x = 2\ny\n");
        assert_eq!(apply("a = 1\nb = 2\t\nc\n", "a = 1\nb = 2  ", "A\nB", false).0, "A\nB\nc\n");
        assert_eq!(apply("f(a,  \n  b);\n", "f(a,\n  b", "f(a, b", false).0, "f(a, b);\n");
    }

    #[test]
    fn trailing_whitespace_tier_reports_overlapping_runs_as_ambiguous() {
        // Six identical lines with trailing spaces and a three-line old_string: two
        // non-overlapping matches (lines 1-3 and 4-6), so the edit is ambiguous.
        let text = "x  \nx  \nx  \nx  \nx  \nx  \n";
        match plan_edit(text, "x\nx\nx", "y", false) {
            Err(PlanError::Ambiguous { count, lines, tier }) => {
                assert_eq!((count, tier), (2, Tier::TrailingWhitespace));
                assert_eq!(lines, vec![1, 4]);
            }
            Err(PlanError::NotFound { hint }) => panic!("not found: {hint}"),
            Ok(p) => panic!("edited {} location(s): {:?}", p.count, p.new_text),
        }
        let (out, _) = apply(text, "x\nx\nx", "y", true);
        assert_eq!(out, "y\ny\n");
        // The same without trailing spaces goes through the exact tier and agrees.
        assert!(matches!(plan_edit("x\nx\nx\nx\nx\nx\n", "x\nx\nx", "y", false), Err(PlanError::Ambiguous { count: 2, .. })));
    }

    #[test]
    fn trailing_whitespace_partial_first_and_last_lines() {
        let text = "  let x = compute(a,  \n      b);\nnext();\n";
        let (out, _) = apply(text, "compute(a,\n      b)", "compute(a, b)", false);
        assert_eq!(out, "  let x = compute(a, b);\nnext();\n");
    }

    #[test]
    fn ambiguity_reports_lines() {
        let err = plan_edit("x\ny\nx\nx\n", "x", "z", false).err().unwrap();
        match err {
            PlanError::Ambiguous { count, lines, .. } => {
                assert_eq!(count, 3);
                assert_eq!(lines, vec![1, 3, 4]);
            }
            PlanError::NotFound { .. } => panic!(),
        }
        let (out, _) = apply("x\ny\nx\n", "x", "z", true);
        assert_eq!(out, "z\ny\nz\n");
    }

    #[test]
    fn not_found_shows_the_current_lines() {
        let hint = |text: &str, old: &str| match plan_edit(text, old, "x", false) {
            Err(PlanError::NotFound { hint }) => hint,
            _ => panic!(),
        };
        // The second place has more of the lines: it is the one shown, with its indentation.
        let text = "fn a() {\n    one();\n}\n\nfn a() {\n    two();\n    three();\n}\n";
        let h = hint(text, "fn a() {\n    two();\n    four();\n}\n");
        assert!(h.contains("     7\t    three();") && !h.contains("one();") && !h.contains("spacing differs"), "{h}");
        // A wrong first line, the rest right.
        let h = hint(text, "fn b() {\n    two();\n    three();\n}\n");
        assert!(h.contains("No line resembling") && h.contains("     5\tfn a() {"), "{h}");
        assert!(hint(text, "nothing like it at all\n").contains("Re-read the file"));
    }

    #[test]
    fn the_hint_finds_the_right_one_of_many_similar_places() {
        let hint = |text: &str, old: &str| match plan_edit(text, old, "x", false) {
            Err(PlanError::NotFound { hint }) => hint,
            other => panic!("{:?}", other.is_ok()),
        };
        let file: String = (0..80).map(|i| format!("#[test]\nfn t{i}() {{\n    check({i});\n}}\n\n")).collect();
        let h = hint(&file, "#[test]\nfn t70() {\n    check(wrong);\n}\n");
        assert!(h.contains("file has `check(70);`") && h.contains("fn t70()") && !h.contains("fn t0()"), "{h}");
        // Nothing but the common first line fits: no place is named.
        let h = hint(&file, "#[test]\nfn other() {\n");
        assert!(h.contains("80 places") && h.contains("Re-read the file") && !h.contains("fn t0()"), "{h}");
        // Whitespace is the only difference.
        let h = hint("a\n\tb\nc\nd", "a\n    b\nc\n");
        assert!(h.contains("line 2 differs from file line 2 in whitespace only"), "{h}");
        // A long one shows the lines around the difference.
        let long: String = (0..100).map(|i| format!("line number {i}\n")).collect();
        let h = hint(&long, &long.replace("number 61\n", "number x\n"));
        assert!(h.contains("    62\tline number 61") && h.contains("only a part") && h.contains("Re-read the file"), "{h}");
    }

    #[test]
    fn not_found_hint_explains_indentation() {
        let text = "fn main() {\n    let a = 1;\n    let b = 2;\n}\n";
        let err = plan_edit(text, "fn main() {\n  let a = 1;\n  let b = 3;", "x", false).err().unwrap();
        let PlanError::NotFound { hint } = err else { panic!() };
        assert!(hint.contains("matches line 1"), "{hint}");
        assert!(hint.contains("file line 3"), "{hint}");
        assert!(hint.contains("let b = 2;"), "{hint}");
        let err = plan_edit(text, "nothing like it", "x", false).err().unwrap();
        let PlanError::NotFound { hint } = err else { panic!() };
        assert!(hint.contains("No line resembling"), "{hint}");
    }

    #[test]
    fn line_number_prefixes_are_explained() {
        let err = plan_edit("fn a() {}\nfn b() {}\n", "     1\tfn a() {}\n     2\tfn b() {}", "x", false).err().unwrap();
        let PlanError::NotFound { hint } = err else { panic!() };
        assert!(hint.contains("line-number prefixes"), "{hint}");
        assert!(!has_line_number_prefixes("let x = 1;\n\tindented"));
    }

    #[test]
    fn unicode_content_offsets() {
        let text = "日本語\r\nção = “x”\r\n🎉 end\r\n";
        let (out, _) = apply(text, "ção = \"x\"", "ção = \"y\"", false);
        assert_eq!(out, "日本語\r\nção = \"y\"\r\n🎉 end\r\n");
    }

    #[test]
    fn snippet_shows_context() {
        let text = "1\n2\n3\nNEW\n5\n6\n7\n";
        let start = text.find("NEW").unwrap();
        let s = snippet(text, start, 3).unwrap();
        assert_eq!(s, "     2\t2\n     3\t3\n     4\tNEW\n     5\t5\n     6\t6\n");
    }

    #[test]
    fn lf_offset_mapping() {
        let text = "a\r\nbc\r\nd";
        assert_eq!(lf_offset(text, 0), 0);
        assert_eq!(lf_offset(text, 3), 2);
        assert_eq!(lf_offset(text, 7), 5);
        let v = LfView::new(text);
        assert_eq!(v.lf, "a\nbc\nd");
        assert_eq!(v.to_orig(2), 3);
        assert_eq!(v.to_orig(1), 1);
        assert_eq!(v.to_orig(4), 5);
    }
}
