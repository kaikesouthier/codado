//! `grep` tool: ripgrep's libraries over a parallel, .gitignore-aware walk.

use crate::access::{WalkFilter, network_path_error};
use crate::args::{normalize_args, parse_args};
use crate::fsutil::{display_relative, not_found_message};
use crate::text::{cut_line, truncate_middle};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkFinish, SinkMatch};
use ignore::WalkState;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub struct GrepTool;

#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default, rename = "type")]
    file_type: Option<String>,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default)]
    output_mode: Option<String>,
    #[serde(default)]
    context: Option<i64>,
    #[serde(default)]
    head_limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    multiline: bool,
    /// `pattern` is an identifier: the search of `find_symbol`, which this replaced in the list of tools.
    #[serde(default)]
    symbol: bool,
}

const ALIASES: &[(&str, &str)] = &[
    ("regex", "pattern"),
    ("query", "pattern"),
    ("search", "pattern"),
    ("dir", "path"),
    ("directory", "path"),
    ("file_path", "path"),
    ("include", "glob"),
    ("file_pattern", "glob"),
    ("files", "glob"),
    ("ignore_case", "case_insensitive"),
    ("i", "case_insensitive"),
    ("mode", "output_mode"),
    ("context_lines", "context"),
    ("c", "context"),
    ("limit", "head_limit"),
    ("max_results", "head_limit"),
    ("file_type", "type"),
];

/// Lines in content mode are cut to this many characters.
const MAX_MATCH_LINE_CHARS: usize = 500;
/// Matching files remembered in the first pass; beyond this the search stops early.
const MAX_FILES: usize = 200_000;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pattern": {"type": "string", "description": "Escape special characters for literal text: `fn main\\(\\)`"},
            "path": {"type": "string", "description": "File or folder (default: the working directory)"},
            "glob": {"type": "string", "description": "Only these files: `*.rs`, `src/**/*.{ts,tsx}`, `!*.min.js`; commas between several"},
            "type": {"type": "string", "description": "Only this ripgrep type: rust, py, ts"},
            "case_insensitive": {"type": "boolean"},
            "output_mode": {"type": "string", "enum": ["files_with_matches", "content", "count"], "default": "files_with_matches"},
            "context": {"type": "integer", "minimum": 0, "maximum": 20, "description": "Lines around each match (content)"},
            "head_limit": {"type": "integer", "minimum": 1},
            "offset": {"type": "integer", "minimum": 0, "description": "Results to skip"},
            "multiline": {"type": "boolean", "description": "Let the pattern span lines"},
            "symbol": {"type": "boolean", "description": "pattern is one whole name in source files: its exact case; definitions first, then uses (offset and head_limit page these)"}
        },
        "required": ["pattern"],
        "additionalProperties": false
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Files,
    Content,
    Count,
}

#[async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".to_owned(),
            description: "Search file contents with a regular expression (ripgrep syntax), without .gitignored, hidden and binary \
                files. To find where a function, type or variable is defined and used, give its name with symbol: true. \
                Returns matching files, or with output_mode content the lines as `path:line:text`; at most 500, page with offset."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let args = parsed(input)?;
        Some(match args.path.as_deref() {
            Some(p) => format!("{} in {p}", args.pattern),
            None => args.pattern,
        })
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let root = search_root(input, ctx);
        PermissionInfo {
            title: format!("Search: {}", self.title(input).unwrap_or_default()),
            detail: root.display().to_string(),
            pattern: Some(root.display().to_string()),
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<GrepArgs>("grep", input, &schema(), ALIASES)
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        parsed(input)?;
        Some(vec![search_root(input, ctx)])
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: GrepArgs = match parse_args("grep", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        if args.symbol {
            let filters = Filters { glob: args.glob, file_type: args.file_type };
            let page = crate::find_symbol::Page { skip: args.offset.unwrap_or(0).max(0) as usize, max: args.head_limit.map(|n| n.clamp(1, 500) as usize) };
            return crate::find_symbol::search(&args.pattern, args.path.as_deref(), None, filters, Some(page), &ctx).await;
        }
        let root = ctx.resolve(args.path.as_deref().unwrap_or("."));
        if crate::is_network_path(&root) {
            return ToolOutput::error(network_path_error(&root));
        }
        let cwd = ctx.cwd.clone();
        let cancel = ctx.cancel.clone();
        let max = ctx.limits.grep_max_results.max(1);
        let cap = ctx.limits.tool_output_chars;
        let filter = ctx.policy.walk_filter();
        match tokio::task::spawn_blocking(move || grep_blocking(&args, &root, &cwd, max, cap, &cancel, filter, SEARCH_TIME)).await {
            Ok(out) => out,
            Err(e) => ToolOutput::error(format!("Error: search failed unexpectedly: {e}")),
        }
    }
}

/// The call's arguments as `run` reads them, or `None` when they are not valid.
fn parsed(input: &Value) -> Option<GrepArgs> {
    parse_args::<GrepArgs>("grep", input.clone(), &schema(), ALIASES).ok()
}

/// The directory or file the call searches, resolved like `run` does.
fn search_root(input: &Value, ctx: &ToolCtx) -> PathBuf {
    ctx.resolve(parsed(input).and_then(|a| a.path).as_deref().unwrap_or("."))
}

struct FileHit {
    display: String,
    path: PathBuf,
    count: u64,
}

fn build_matcher(args: &GrepArgs) -> Result<RegexMatcher, String> {
    let mut b = RegexMatcherBuilder::new();
    b.case_insensitive(args.case_insensitive);
    // `^`/`$` are line anchors (as in ripgrep), and CRLF-aware: `;$` must match `x;\r\n`, since
    // CRLF working trees are the norm on Windows. `crlf(true)` also sets the matcher's line
    // terminator to CRLF, so the terminator is set again afterwards (it must match the searcher's).
    if args.multiline {
        b.multi_line(true).dot_matches_new_line(true).crlf(true).line_terminator(None);
    } else {
        b.multi_line(true).crlf(true).line_terminator(Some(b'\n'));
    }
    b.build(&args.pattern).map_err(|e| {
        let msg = e.to_string();
        if !args.multiline && (args.pattern.contains("\\n") || msg.contains("line terminator")) {
            format!("Error: the pattern can match a newline; set multiline=true to search across lines. ({msg})")
        } else {
            format!(
                "Error: invalid regular expression: {msg}\nFor a literal search escape special characters, e.g. \
                 pattern `{}`.",
                escape_regex(&args.pattern)
            )
        }
    })
}

fn escape_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Splits `a,b,{c,d}` on commas outside braces.
fn split_globs(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '{' => {
                depth += 1;
                cur.push(c);
            }
            '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth <= 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().map(|g| g.trim().to_owned()).filter(|g| !g.is_empty()).collect()
}

/// A tree walk that skips `.git`, secret-named files and protected locations (see [`WalkFilter`]).
pub(crate) fn walk_builder(root: &Path, hidden: bool, ignored: bool, filter: WalkFilter) -> ignore::WalkBuilder {
    let mut wb = ignore::WalkBuilder::new(root);
    wb.hidden(!hidden)
        .git_ignore(!ignored)
        .git_global(!ignored)
        .git_exclude(!ignored)
        .ignore(!ignored)
        .parents(!ignored)
        .require_git(false)
        .follow_links(false)
        .filter_entry(move |e| {
            e.file_name() != ".git" && !filter.skips(e.path(), e.file_type().is_some_and(|t| t.is_dir()))
        });
    wb
}

/// Longest a search of file contents runs before it reports what it has (see [`read_share`]).
pub(crate) const SEARCH_TIME: std::time::Duration = std::time::Duration::from_secs(45);

/// Files that hold no text, whatever they are called before the extension: a search skips them
/// without opening them. Opening is what costs on Windows, where the virus scanner reads a file
/// the first time anything opens it.
const NOT_TEXT: &[&str] = &[
    "7z", "a", "aac", "apk", "avi", "avif", "bin", "bmp", "bz2", "cab", "class", "db", "deb", "dll", "dmg", "doc", "docx", "dylib",
    "ear", "eot", "exe", "flac", "gch", "gif", "gz", "heic", "ico", "img", "iso", "jar", "jpeg", "jpg", "ko", "lib", "m4a", "mkv", "mov",
    "mp3", "mp4", "msi", "node", "o", "obj", "odt", "ogg", "otf", "parquet", "pch", "pdb", "pdf", "png", "ppt", "pptx", "pyc", "pyd",
    "rar", "rlib", "rmeta", "rpm", "safetensors", "so", "sqlite", "squashfs", "tar", "tgz", "tif", "tiff", "ttf", "vhd", "vhdx",
    "vmdk", "war", "wasm", "wav", "webm", "webp", "whl", "woff", "woff2", "xls", "xlsx", "xz", "zip", "zst",
];

/// Whether the name alone says that a search of its contents finds nothing.
pub(crate) fn is_not_text(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| NOT_TEXT.binary_search(&e.to_ascii_lowercase().as_str()).is_ok())
}

/// Tree walks running in this process right now (see [`walk_share`]).
static ACTIVE_WALKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One running tree walk's share of the machine; dropped when the walk is over.
pub(crate) struct WalkShare {
    pub threads: usize,
}

impl Drop for WalkShare {
    fn drop(&mut self) {
        ACTIVE_WALKS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The threads a tree walk that starts now may use: the cores (at most 12) divided among the walks
/// already running. Many sessions search at once when agents work side by side; each walk taking
/// every core for itself only makes them fight over the disk and the processor.
pub(crate) fn walk_share() -> WalkShare {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 12);
    let running = ACTIVE_WALKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    WalkShare { threads: threads_for(cores, running) }
}

/// Like [`walk_share`], for a walk that opens every file. On Windows each thread mostly waits for the
/// virus scanner (about 4 ms for a file's first opening), so more of them than cores finish several
/// times sooner.
pub(crate) fn read_share() -> WalkShare {
    let mut share = walk_share();
    if cfg!(windows) {
        share.threads = (share.threads * 3).min(36);
    }
    share
}

fn threads_for(cores: usize, running: usize) -> usize {
    (cores / running.max(1)).max(1)
}

/// The `glob` and `type` arguments: which files of a walk are searched.
#[derive(Default)]
pub(crate) struct Filters {
    pub glob: Option<String>,
    pub file_type: Option<String>,
}

impl Filters {
    pub fn apply(&self, wb: &mut ignore::WalkBuilder, root: &Path) -> Result<(), String> {
        if let Some(glob) = self.glob.as_deref().filter(|g| !g.trim().is_empty()) {
            let mut ob = ignore::overrides::OverrideBuilder::new(root);
            if cfg!(windows) {
                let _ = ob.case_insensitive(true);
            }
            for g in split_globs(glob) {
                let g = if cfg!(windows) { g.replace('\\', "/") } else { g };
                if let Err(e) = ob.add(&g) {
                    return Err(format!("Error: invalid glob `{g}`: {e}"));
                }
            }
            match ob.build() {
                Ok(o) => {
                    wb.overrides(o);
                }
                Err(e) => return Err(format!("Error: invalid glob: {e}")),
            }
        }
        if let Some(t) = self.file_type.as_deref().filter(|t| !t.trim().is_empty()) {
            let mut tb = ignore::types::TypesBuilder::new();
            tb.add_defaults();
            let known = tb.definitions().iter().any(|d| d.name() == t.trim());
            if !known {
                let names: Vec<String> = tb.definitions().iter().map(|d| d.name().to_owned()).take(60).collect();
                return Err(format!(
                    "Error: unknown file type `{t}`. Known types include: {}. Or use glob instead.",
                    names.join(", ")
                ));
            }
            tb.select(t.trim());
            match tb.build() {
                Ok(types) => {
                    wb.types(types);
                }
                Err(e) => return Err(format!("Error: invalid type: {e}")),
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn grep_blocking(
    args: &GrepArgs,
    root: &Path,
    cwd: &Path,
    max: usize,
    cap: usize,
    cancel: &CancellationToken,
    filter: WalkFilter,
    time: std::time::Duration,
) -> ToolOutput {
    if args.pattern.is_empty() {
        return ToolOutput::error("Error: `pattern` is empty.");
    }
    let mode = match args.output_mode.as_deref().map(str::trim) {
        None | Some("") | Some("files_with_matches") | Some("files") | Some("files_only") | Some("list") => Mode::Files,
        Some("content") | Some("lines") | Some("matches") => Mode::Content,
        Some("count") | Some("counts") => Mode::Count,
        Some(other) => {
            return ToolOutput::error(format!(
                "Error: unknown output_mode `{other}`; use files_with_matches, content or count."
            ));
        }
    };
    let meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(_) => return ToolOutput::error(not_found_message(root)),
    };
    let matcher = match build_matcher(args) {
        Ok(m) => m,
        Err(e) => return ToolOutput::error(e),
    };
    let base: PathBuf = if meta.is_dir() { root.to_path_buf() } else { cwd.to_path_buf() };

    let mut wb = walk_builder(root, false, false, filter.clone());
    let filters = Filters { glob: args.glob.clone(), file_type: args.file_type.clone() };
    if let Err(e) = filters.apply(&mut wb, root) {
        return ToolOutput::error(e);
    }
    let share = read_share();
    wb.threads(share.threads);
    let started = std::time::Instant::now();
    let searched = std::sync::atomic::AtomicUsize::new(0);
    let out_of_time = std::sync::atomic::AtomicBool::new(false);
    // Asked for by name or kind: then it is not for codado to say what is no text.
    let names_a_kind = |g: &str| !g.trim_start().starts_with('!') && g.rsplit('/').next().is_some_and(|n| n.contains('.'));
    let named = meta.is_file() || args.file_type.is_some() || args.glob.as_deref().is_some_and(|g| g.split(',').any(names_a_kind));

    // Pass 1: which files match, and how many matching lines each has.
    let hits: Mutex<Vec<FileHit>> = Mutex::new(Vec::new());
    let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let stopped_early = std::sync::atomic::AtomicBool::new(false);
    let count_all = mode != Mode::Files;
    wb.build_parallel().run(|| {
        let matcher = matcher.clone();
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(0))
            .line_number(false)
            .multi_line(args.multiline)
            .build();
        let hits = &hits;
        let errors = &errors;
        let stopped_early = &stopped_early;
        let (searched, out_of_time) = (&searched, &out_of_time);
        let base = &base;
        Box::new(move |entry| {
            if cancel.is_cancelled() {
                return WalkState::Quit;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    let mut errs = errors.lock().unwrap_or_else(|p| p.into_inner());
                    if errs.len() < 5 {
                        errs.push(e.to_string());
                    }
                    return WalkState::Continue;
                }
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return WalkState::Continue;
            }
            if !named && is_not_text(entry.path()) {
                return WalkState::Continue;
            }
            if started.elapsed() > time {
                out_of_time.store(true, std::sync::atomic::Ordering::Relaxed);
                return WalkState::Quit;
            }
            searched.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut sink = CountSink { count: 0, stop_at_first: !count_all, binary: false };
            if let Err(e) = searcher.search_path(&matcher, entry.path(), &mut sink) {
                // Reported, so a failed search is never mistaken for "no matches".
                let mut errs = errors.lock().unwrap_or_else(|p| p.into_inner());
                if errs.len() < 5 {
                    errs.push(format!("{}: {e}", entry.path().display()));
                }
                return WalkState::Continue;
            }
            if sink.binary || sink.count == 0 {
                return WalkState::Continue;
            }
            let mut h = hits.lock().unwrap_or_else(|p| p.into_inner());
            h.push(FileHit {
                display: display_relative(entry.path(), base),
                path: entry.path().to_path_buf(),
                count: sink.count,
            });
            if h.len() >= MAX_FILES {
                stopped_early.store(true, std::sync::atomic::Ordering::Relaxed);
                return WalkState::Quit;
            }
            WalkState::Continue
        })
    });
    if cancel.is_cancelled() {
        return ToolOutput::error("Error: search cancelled.");
    }
    let mut hits = hits.into_inner().unwrap_or_else(|p| p.into_inner());
    hits.sort_by(|a, b| a.display.cmp(&b.display));
    let head_limit = args.head_limit.map_or(max, |h| (h.max(1) as usize).min(max));
    let offset = args.offset.unwrap_or(0).max(0) as usize;
    let total_matches: u64 = hits.iter().map(|h| h.count).sum();
    let files = hits.len();
    let partial = stopped_early.load(std::sync::atomic::Ordering::Relaxed);

    let mut out = String::new();
    if base != cwd && meta.is_dir() {
        let _ = writeln!(out, "(paths are relative to {})", base.display());
    }
    let mut shown = 0usize;
    let mut total_entries = files;
    match mode {
        Mode::Files => {
            for h in hits.iter().skip(offset).take(head_limit) {
                out.push_str(&h.display);
                out.push('\n');
                shown += 1;
            }
        }
        Mode::Count => {
            for h in hits.iter().skip(offset).take(head_limit) {
                let _ = writeln!(out, "{}:{}", h.display, h.count);
                shown += 1;
            }
        }
        Mode::Content => {
            total_entries = total_matches as usize;
            let context = args.context.unwrap_or(0).clamp(0, 20) as usize;
            let mut searcher = SearcherBuilder::new()
                .binary_detection(BinaryDetection::quit(0))
                .line_number(true)
                .multi_line(args.multiline)
                .before_context(context)
                .after_context(context)
                .build();
            let mut skip = offset;
            for h in &hits {
                if shown >= head_limit || cancel.is_cancelled() {
                    break;
                }
                if (skip as u64) >= h.count {
                    skip -= h.count as usize;
                    continue;
                }
                let mut sink = ContentSink {
                    display: &h.display,
                    separators: context > 0,
                    out: &mut out,
                    skip,
                    remaining: head_limit - shown,
                    emitted: 0,
                    last_line: None,
                    pending_context: Vec::new(),
                };
                let _ = searcher.search_path(&matcher, &h.path, &mut sink);
                shown += sink.emitted;
                skip = 0;
            }
        }
    }
    let errors = errors.into_inner().unwrap_or_else(|p| p.into_inner());
    let unfinished = out_of_time.load(std::sync::atomic::Ordering::Relaxed).then(|| {
        format!(
            "\n[INCOMPLETE: stopped after {} seconds with {} files searched, so there can be more matches. Name a subfolder with \
             path, or a glob or type; the same search again gets further, as the files already searched open faster]",
            time.as_secs(),
            searched.load(std::sync::atomic::Ordering::Relaxed)
        )
    });
    if files == 0 {
        let mut msg = format!("No matches for `{}` in {}", args.pattern, root.display());
        if args.glob.is_some() || args.file_type.is_some() {
            msg.push_str(" (with the given glob/type filter)");
        }
        msg.push_str(". Hidden, binary and .gitignored files are skipped.");
        if let Some(first) = errors.first() {
            let _ = write!(msg, "\n[{} path(s) could not be searched, e.g.: {first}]", errors.len());
        }
        if let Some(note) = filter.note() {
            let _ = write!(msg, "\n[{note}]");
        }
        msg.extend(unfinished);
        return ToolOutput::ok(msg).with_metadata(json!({"files": 0, "matches": 0}));
    }
    let unit = match mode {
        Mode::Files | Mode::Count => "files",
        Mode::Content => "matching lines",
    };
    if offset >= total_entries {
        let _ = write!(out, "[offset {offset} is past the last of {total_entries} entries; use a smaller offset]");
    } else if offset + shown < total_entries || offset > 0 || partial {
        let _ = write!(
            out,
            "\n[showing {unit} {}-{} of {}{}",
            (offset + 1).min(total_entries),
            offset + shown,
            total_entries,
            if partial { "+ (search stopped early)" } else { "" }
        );
        if mode == Mode::Content {
            let _ = write!(out, " in {files} files");
        }
        if offset + shown < total_entries {
            let _ = write!(out, "; narrow with path/glob/type or use offset={}", offset + shown);
        }
        out.push_str("]\n");
    } else if mode == Mode::Count {
        let _ = writeln!(out, "\n[{total_matches} matching lines in {files} files]");
    }
    if let Some(first) = errors.first() {
        let _ = write!(out, "\n[some paths could not be searched, e.g.: {first}]");
    }
    if let Some(note) = filter.note() {
        let _ = write!(out, "\n[{note}]");
    }
    out.extend(unfinished);
    let (content, truncated) = truncate_middle(out.trim_end(), cap, "narrow the search to see the rest");
    let mut result = ToolOutput::ok(content).with_metadata(json!({
        "files": files,
        "matches": if mode == Mode::Files { Value::Null } else { json!(total_matches) },
        "shown": shown,
    }));
    result.truncated = truncated || offset + shown < total_entries;
    result
}

struct CountSink {
    count: u64,
    stop_at_first: bool,
    binary: bool,
}

impl Sink for CountSink {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, _: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.count += 1;
        Ok(!self.stop_at_first)
    }

    fn finish(&mut self, _: &Searcher, finish: &SinkFinish) -> Result<(), Self::Error> {
        self.binary = finish.binary_byte_offset().is_some();
        Ok(())
    }
}

struct ContentSink<'a> {
    display: &'a str,
    /// Print `--` between non-adjacent groups (only meaningful with context lines).
    separators: bool,
    out: &'a mut String,
    skip: usize,
    remaining: usize,
    emitted: usize,
    last_line: Option<u64>,
    /// Before-context lines waiting to see whether their match is shown.
    pending_context: Vec<(u64, String)>,
}

impl ContentSink<'_> {
    fn emit(&mut self, line_no: u64, text: &[u8], is_match: bool) {
        if self.separators
            && let Some(last) = self.last_line
            && line_no > last + 1
        {
            self.out.push_str("--\n");
        }
        let decoded = String::from_utf8_lossy(text);
        let line = decoded.trim_end_matches(['\n', '\r']);
        let sep = if is_match { ':' } else { '-' };
        let _ = writeln!(self.out, "{}{sep}{line_no}{sep}{}", self.display, cut_line(line, MAX_MATCH_LINE_CHARS));
        self.last_line = Some(line_no);
    }
}

impl Sink for ContentSink<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, m: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.skip > 0 {
            self.skip -= 1;
            self.pending_context.clear();
            return Ok(true);
        }
        if self.remaining == 0 {
            return Ok(false);
        }
        for (n, text) in std::mem::take(&mut self.pending_context) {
            self.emit(n, text.as_bytes(), false);
        }
        let first = m.line_number().unwrap_or(0);
        for (i, line) in m.lines().enumerate() {
            self.emit(first + i as u64, line, true);
        }
        self.emitted += 1;
        self.remaining -= 1;
        Ok(true)
    }

    fn context(&mut self, _: &Searcher, c: &SinkContext<'_>) -> Result<bool, Self::Error> {
        let n = c.line_number().unwrap_or(0);
        match c.kind() {
            SinkContextKind::Before => {
                self.pending_context.push((n, String::from_utf8_lossy(c.bytes()).into_owned()));
                Ok(true)
            }
            SinkContextKind::After => {
                if self.emitted > 0 && self.last_line.is_some() && self.skip == 0 {
                    self.emit(n, c.bytes(), false);
                }
                Ok(self.remaining > 0 || self.last_line.is_some_and(|l| n <= l + 20))
            }
            SinkContextKind::Other => Ok(true),
        }
    }

    fn context_break(&mut self, _: &Searcher) -> Result<bool, Self::Error> {
        self.pending_context.clear();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_walks_share_the_cores() {
        assert_eq!(threads_for(12, 1), 12);
        assert_eq!(threads_for(12, 4), 3);
        assert_eq!(threads_for(12, 30), 1, "never zero");
        assert_eq!(threads_for(1, 1), 1);
        // A walk holds its share while it lives: one that starts beside it gets no more threads.
        let first = walk_share();
        let second = walk_share();
        assert!(second.threads <= first.threads && second.threads >= 1);
    }

    #[test]
    fn names_that_are_never_text() {
        assert!(NOT_TEXT.is_sorted(), "looked up by binary search");
        for (path, skipped) in [("a/b.PNG", true), ("x.zip", true), ("main.rs", false), ("bin", false), ("data.bin.txt", false), ("a.ts", false)] {
            assert_eq!(is_not_text(Path::new(path)), skipped, "{path}");
        }
    }

    #[test]
    fn a_search_out_of_time_says_that_it_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle").unwrap();
        std::fs::write(dir.path().join("b.png"), "needle").unwrap();
        let args = || -> GrepArgs { serde_json::from_value(json!({"pattern": "needle"})).unwrap() };
        let run = |root: &Path, time| {
            let filter = crate::ToolPolicy::default().walk_filter();
            grep_blocking(&args(), root, dir.path(), 100, 10_000, &CancellationToken::new(), filter, time).content
        };
        let none = run(dir.path(), std::time::Duration::ZERO);
        assert!(none.starts_with("No matches") && none.contains("INCOMPLETE") && none.contains("0 files searched"), "{none}");
        let all = run(dir.path(), SEARCH_TIME);
        assert!(all.contains("a.txt") && !all.contains("b.png") && !all.contains("INCOMPLETE"), "{all}");
        // A file named outright is searched whatever its name.
        assert!(run(&dir.path().join("b.png"), SEARCH_TIME).contains("b.png"));
    }

    #[test]
    fn glob_splitting_respects_braces() {
        assert_eq!(split_globs("*.rs"), vec!["*.rs"]);
        assert_eq!(split_globs("*.ts, *.tsx"), vec!["*.ts", "*.tsx"]);
        assert_eq!(split_globs("src/**/*.{ts,tsx},!*.min.js"), vec!["src/**/*.{ts,tsx}", "!*.min.js"]);
    }

    #[test]
    fn regex_escaping() {
        assert_eq!(escape_regex("fn main() {"), "fn main\\(\\) \\{");
    }
}
