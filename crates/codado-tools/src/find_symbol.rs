//! Where a code symbol is defined and where it is used: `grep` with `symbol: true`, and the
//! `find_symbol` tool of older sessions, which still runs but is no longer shown to models.
//!
//! A whole-identifier text search over source files (the grep walk: `.gitignore` honoured inside
//! and outside git repositories, hidden files, `.git`, links, secret-named files and protected
//! locations left out, see [`crate::WalkFilter`]), with each hit classified as a definition when
//! the line declares that name (`fn`, `class`, `def`, `func (r T) name`, `export const name =`, a
//! C-style `type name(...)`...) and as a reference otherwise. Results are sorted by path and line,
//! so the same tree always gives the same answer.

use crate::access::{WalkFilter, network_path_error};
use crate::args::{normalize_args, parse_args};
use crate::file_outline::{is_return_type, is_type_body, joined_lines, paren_balance, strip_line_comment, type_head};
use crate::fsutil::{decode_text, display_relative, not_found_message};
use crate::grep::{Filters, SEARCH_TIME, read_share, walk_builder};
use crate::text::{cut_line, truncate_middle};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use ignore::WalkState;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

pub struct FindSymbolTool;

#[derive(Deserialize)]
struct SymbolArgs {
    query: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    kind: Option<String>,
}

const ALIASES: &[(&str, &str)] = &[
    ("symbol", "query"),
    ("name", "query"),
    ("q", "query"),
    ("target", "path"),
    ("scope", "path"),
    ("dir", "path"),
    ("directory", "path"),
    ("filter", "kind"),
];

const MAX_DEFS: usize = 30;
const MAX_REFS: usize = 60;
/// Each result line is cut to this many characters.
const MAX_LINE_CHARS: usize = 300;
/// Larger files (minified bundles, generated code) are not scanned.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Hits kept in memory; beyond this the search stops and says so.
const MAX_STORED: usize = 50_000;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "The exact identifier to find (a function, type, class, constant or variable name), e.g. `parse_args` or `SessionStore`"
            },
            "path": {
                "type": "string",
                "description": "File or directory to search (default: the working directory)"
            },
            "kind": {
                "type": "string",
                "enum": ["all", "definition", "reference"],
                "description": "all (default): definitions and references; definition: declarations only; reference: usages only"
            }
        },
        "required": ["query"],
        "additionalProperties": false
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Definitions,
    References,
}

impl Filter {
    fn parse(raw: Option<&str>) -> Result<Filter, String> {
        match raw.map(|k| k.trim().to_ascii_lowercase()).as_deref() {
            None | Some("" | "all" | "both" | "any") => Ok(Filter::All),
            Some("definition" | "definitions" | "def" | "defs" | "declaration" | "declarations") => Ok(Filter::Definitions),
            Some("reference" | "references" | "ref" | "refs" | "usage" | "usages") => Ok(Filter::References),
            Some(other) => Err(format!("Error: unknown kind `{other}`; use all, definition or reference.")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Filter::All => "all",
            Filter::Definitions => "definition",
            Filter::References => "reference",
        }
    }
}

fn parsed(input: &Value) -> Option<SymbolArgs> {
    parse_args::<SymbolArgs>("find_symbol", input.clone(), &schema(), ALIASES).ok()
}

/// The file or directory searched, resolved like `run` does (the working directory by default).
fn search_root(args: &SymbolArgs, ctx: &ToolCtx) -> PathBuf {
    root_of(args.path.as_deref(), ctx)
}

fn root_of(path: Option<&str>, ctx: &ToolCtx) -> PathBuf {
    ctx.resolve(path.map(str::trim).filter(|p| !p.is_empty()).unwrap_or("."))
}

/// The query as an identifier, or the message for the model.
fn check_query(raw: &str) -> Result<String, String> {
    let q = raw.trim();
    if q.is_empty() {
        return Err("Error: `query` must not be empty.".to_owned());
    }
    if !q.chars().all(is_ident_char) {
        return Err(format!(
            "Error: `{}` is not a single identifier. A symbol search looks for one name such as `parse_args` (for \
             `Type::method` or `obj.method`, search for the last part); use grep without symbol for other text.",
            cut_line(q, 80)
        ));
    }
    Ok(q.to_owned())
}

#[async_trait]
impl Tool for FindSymbolTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find_symbol".to_owned(),
            description: "Find where an identifier (function, type, class, constant, variable) is defined and \
                where it is used, across the source files of the project or under path. Matches whole \
                identifiers only and lists definitions first, sorted by path and line. Respects .gitignore and \
                skips hidden, secret and very large files. Use grep for arbitrary text."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let q = parsed(input)?.query;
        let q = q.trim();
        if q.is_empty() { None } else { Some(format!("Symbol \"{}\"", cut_line(q, 80))) }
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let Some(args) = parsed(input) else { return crate::write::unreadable("Find symbol", input) };
        let root = search_root(&args, ctx);
        PermissionInfo {
            title: format!("Find symbol \"{}\"", cut_line(args.query.trim(), 80)),
            detail: root.display().to_string(),
            pattern: Some(root.display().to_string()),
        }
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let args = parsed(input)?;
        Some(vec![search_root(&args, ctx)])
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<SymbolArgs>("find_symbol", input, &schema(), ALIASES)
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: SymbolArgs = match parse_args("find_symbol", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        search(&args.query, args.path.as_deref(), args.kind.as_deref(), Filters::default(), None, &ctx).await
    }
}

/// Which uses `grep` shows.
#[derive(Clone, Copy)]
pub(crate) struct Page {
    pub skip: usize,
    pub max: Option<usize>,
}

/// The search itself, for both tools. `kind`: see [`Filter::parse`]. `page`: the call came through
/// `grep`, which has pages and no `kind`.
pub(crate) async fn search(query: &str, path: Option<&str>, kind: Option<&str>, files: Filters, page: Option<Page>, ctx: &ToolCtx) -> ToolOutput {
    let query = match check_query(query) {
        Ok(q) => q,
        Err(e) => return ToolOutput::error(e),
    };
    let filter = match Filter::parse(kind) {
        Ok(f) => f,
        Err(e) => return ToolOutput::error(e),
    };
    let root = root_of(path, ctx);
    if crate::is_network_path(&root) {
        return ToolOutput::error(network_path_error(&root));
    }
    let job = Job {
        root,
        cwd: ctx.cwd.clone(),
        query,
        filter,
        files,
        page,
        cancel: ctx.cancel.clone(),
        walk: ctx.policy.walk_filter(),
        cap: ctx.limits.tool_output_chars.max(1000),
    };
    match tokio::task::spawn_blocking(move || job.run()).await {
        Ok(out) => out,
        Err(e) => ToolOutput::error(format!("Error: symbol search failed unexpectedly: {e}")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SymbolMatch {
    file: String,
    line: usize,
    text: String,
    is_definition: bool,
}

struct Job {
    root: PathBuf,
    cwd: PathBuf,
    query: String,
    filter: Filter,
    files: Filters,
    page: Option<Page>,
    cancel: CancellationToken,
    walk: WalkFilter,
    cap: usize,
}

impl Job {
    fn run(self) -> ToolOutput {
        let meta = match std::fs::metadata(&self.root) {
            Ok(m) => m,
            Err(_) => return ToolOutput::error(not_found_message(&self.root)),
        };
        let root_is_file = meta.is_file();
        let hits: Mutex<Vec<SymbolMatch>> = Mutex::new(Vec::new());
        let stopped = AtomicBool::new(false);
        let too_large = AtomicUsize::new(0);
        let mut wb = walk_builder(&self.root, false, false, self.walk.clone());
        if let Err(e) = self.files.apply(&mut wb, &self.root) {
            return ToolOutput::error(e);
        }
        let share = read_share();
        wb.threads(share.threads);
        let started = std::time::Instant::now();
        let out_of_time = AtomicBool::new(false);
        wb.build_parallel().run(|| {
            let (hits, stopped, too_large, out_of_time) = (&hits, &stopped, &too_large, &out_of_time);
            let job = &self;
            Box::new(move |entry| {
                if job.cancel.is_cancelled() || stopped.load(Ordering::Relaxed) {
                    return WalkState::Quit;
                }
                let Ok(entry) = entry else { return WalkState::Continue };
                // Links are listed by the walk but never followed or read.
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    return WalkState::Continue;
                }
                let path = entry.path();
                let lang = match Lang::of(path) {
                    Some(l) => l,
                    // A file named explicitly is searched whatever its type.
                    None if root_is_file => Lang::Other,
                    None => return WalkState::Continue,
                };
                if started.elapsed() > SEARCH_TIME {
                    out_of_time.store(true, Ordering::Relaxed);
                    return WalkState::Quit;
                }
                if entry.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
                    too_large.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                }
                let Ok(bytes) = std::fs::read(path) else { return WalkState::Continue };
                let utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
                if !utf16 && memchr::memchr(0, &bytes[..bytes.len().min(8192)]).is_some() {
                    return WalkState::Continue; // binary
                }
                let text = decode_text(&bytes).text;
                if !text.contains(job.query.as_str()) {
                    return WalkState::Continue;
                }
                let display = display_relative(path, &job.cwd);
                // What is left of the cap, so one file of many short matching lines stops at it.
                let budget = MAX_STORED.saturating_sub(hits.lock().unwrap_or_else(|p| p.into_inner()).len());
                let mut local = Vec::new();
                let full = scan(&text, &job.query, lang, &display, budget, &mut local);
                if local.is_empty() && !full {
                    return WalkState::Continue;
                }
                let mut h = hits.lock().unwrap_or_else(|p| p.into_inner());
                h.extend(local);
                if full || h.len() >= MAX_STORED {
                    stopped.store(true, Ordering::Relaxed);
                    return WalkState::Quit;
                }
                WalkState::Continue
            })
        });
        if self.cancel.is_cancelled() {
            return ToolOutput::error("Error: symbol search cancelled.");
        }
        let mut hits = hits.into_inner().unwrap_or_else(|p| p.into_inner());
        hits.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
        let stopped = stopped.load(Ordering::Relaxed);
        let too_large = too_large.load(Ordering::Relaxed);
        let mut out = self.report(&hits, stopped, too_large);
        if out_of_time.load(Ordering::Relaxed) {
            let _ = write!(
                out.content,
                "\n[INCOMPLETE: stopped after {} seconds, so there can be more; name a subfolder with path, or search again: files already searched open faster]",
                SEARCH_TIME.as_secs()
            );
        }
        out
    }

    fn report(&self, hits: &[SymbolMatch], stopped: bool, too_large: usize) -> ToolOutput {
        let defs: Vec<&SymbolMatch> = hits.iter().filter(|m| m.is_definition).collect();
        let refs: Vec<&SymbolMatch> = hits.iter().filter(|m| !m.is_definition).collect();
        let mut files: Vec<&str> = hits.iter().map(|m| m.file.as_str()).collect();
        files.dedup();
        let q = &self.query;
        let show_defs = self.filter != Filter::References;
        let show_refs = self.filter != Filter::Definitions;
        let skip = self.page.map_or(0, |p| p.skip).min(refs.len());
        let max_refs = self.page.and_then(|p| p.max).unwrap_or(MAX_REFS);
        let narrow = if self.page.is_some() { "narrow with path, glob or type" } else { "narrow with path or kind" };
        let mut out = String::new();
        let mut notes = Vec::new();
        if too_large > 0 {
            notes.push(format!("{too_large} file(s) over {} MB were not scanned", MAX_FILE_BYTES / (1024 * 1024)));
        }
        if stopped {
            notes.push(format!("the search stopped after {MAX_STORED} matches; narrow it with path"));
        }
        if let Some(note) = self.walk.note() {
            notes.push(note);
        }
        let shown_defs = if show_defs { defs.len() } else { 0 };
        let shown_refs = if show_refs { refs.len() } else { 0 };
        if shown_defs + shown_refs == 0 {
            let what = match self.filter {
                Filter::All => "No definitions or references",
                Filter::Definitions => "No definitions",
                Filter::References => "No references",
            };
            let _ = write!(out, "{what} of `{q}` found in {}.", self.root.display());
            if self.filter == Filter::Definitions && !refs.is_empty() {
                let _ = write!(out, " ({} reference(s) exist; kind \"reference\" lists them.)", refs.len());
            }
            out.push_str(" Only whole identifiers in source files are matched, in their exact case; hidden and .gitignored files are skipped.");
        } else {
            let _ = writeln!(
                out,
                "`{q}`: {} definition(s), {} reference(s) in {} file(s).",
                defs.len(),
                refs.len(),
                files.len()
            );
            fn section(title: &str, list: &[&SymbolMatch], max: usize, more: &str, out: &mut String) {
                let _ = writeln!(out, "\n{title}:");
                for m in list.iter().take(max) {
                    let _ = writeln!(out, "{}:{}: {}", m.file, m.line, m.text);
                }
                if list.len() > max {
                    let _ = writeln!(out, "[{} more not shown; {more}]", list.len() - max);
                }
            }
            if show_defs && !defs.is_empty() {
                section("Definitions", &defs, MAX_DEFS, narrow, &mut out);
            }
            if show_refs && !refs.is_empty() {
                let more = if self.page.is_some() { format!("continue with offset: {}", skip + max_refs) } else { narrow.to_owned() };
                section("References", &refs[skip..], max_refs, &more, &mut out);
            }
        }
        for n in &notes {
            let _ = write!(out, "\n[{n}]");
        }
        let (content, truncated) = truncate_middle(out.trim_end(), self.cap, narrow);
        let entry = |m: &&SymbolMatch| json!({"file": m.file, "line": m.line, "text": m.text});
        let mut result = ToolOutput::ok(content).with_metadata(json!({
            "query": q,
            "kind": self.filter.name(),
            "definitions_count": defs.len(),
            "references_count": refs.len(),
            "files": files.len(),
            "definitions": if show_defs { defs.iter().take(MAX_DEFS).map(entry).collect::<Vec<_>>() } else { Vec::new() },
            "references": if show_refs { refs.iter().skip(skip).take(max_refs).map(entry).collect::<Vec<_>>() } else { Vec::new() },
        }));
        result.truncated = truncated || stopped || (show_defs && defs.len() > MAX_DEFS) || (show_refs && refs.len() - skip > max_refs);
        result
    }
}

// ---- classification ---------------------------------------------------------------------------

/// Source languages, as far as definition syntax goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lang {
    Rust,
    Script, // TypeScript, JavaScript and their component formats
    Python,
    Go,
    CLike, // C, C++, Java, C#, Kotlin, Scala, Swift, Dart, PHP, Objective-C
    Ruby,
    Shell,
    Other,
}

impl Lang {
    fn of(path: &Path) -> Option<Lang> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "rs" => Lang::Rust,
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" | "vue" | "svelte" => Lang::Script,
            "py" | "pyi" => Lang::Python,
            "go" => Lang::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hh" | "hpp" | "hxx" | "inl" | "java" | "cs" | "kt" | "kts"
            | "scala" | "swift" | "dart" | "m" | "mm" | "php" => Lang::CLike,
            "rb" | "rake" => Lang::Ruby,
            "sh" | "bash" | "zsh" | "ps1" | "psm1" => Lang::Shell,
            "lua" | "zig" | "ex" | "exs" | "erl" | "hs" | "ml" | "fs" | "jl" | "r" | "pl" | "pm" | "nim" | "v" | "sol" => {
                Lang::Other
            }
            _ => return None,
        })
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Classifies the lines of `content` that hold `query`, keeping at most `budget` of them; true when
/// more were left (the budget ran out).
fn scan(content: &str, query: &str, lang: Lang, file: &str, budget: usize, out: &mut Vec<SymbolMatch>) -> bool {
    let lines: Vec<&str> = content.lines().collect();
    // Go: inside `const (`, `var (` or `type (`, with the bracket depth inside it.
    let mut go_group: Option<i64> = None;
    for (idx, line) in lines.iter().copied().enumerate() {
        let go_member = lang == Lang::Go && go_group_step(&mut go_group, line);
        if !line.contains(query) || !has_identifier(line, query) {
            continue;
        }
        if out.len() >= budget {
            return true;
        }
        let is_definition = is_definition(line, query, lang)
            || (go_member && go_member_declares(line, query))
            || spread_definition(&lines, idx, query, lang);
        out.push(SymbolMatch {
            file: file.to_owned(),
            line: idx + 1,
            text: cut_line(line.trim(), MAX_LINE_CHARS).into_owned(),
            is_definition,
        });
    }
    false
}

/// Go: follows `const (`, `var (` and `type (` groups through `line`; true when `line` is a member
/// at the group's top level (`Name = ...`, `Name Type`, `A, B = 1, 2`).
fn go_group_step(group: &mut Option<i64>, line: &str) -> bool {
    let t = strip_line_comment(line).trim();
    let Some(depth) = group.as_mut() else {
        if matches!(t, "const (" | "const(" | "var (" | "var(" | "type (" | "type(") {
            *group = Some(0);
        }
        return false;
    };
    let member = *depth == 0 && !t.is_empty() && !t.starts_with(')');
    *depth += bracket_balance(t);
    // The group's own `)`.
    if *depth < 0 {
        *group = None;
    }
    member
}

/// Opening minus closing brackets of any kind in `s`, quoted text left out.
fn bracket_balance(s: &str) -> i64 {
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut n = 0;
    for b in s.bytes() {
        match quote {
            Some(_) if escaped => escaped = false,
            Some(q) if b == b'\\' && q != b'`' => escaped = true,
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'"' | b'\'' | b'`' => quote = Some(b),
                b'(' | b'{' | b'[' => n += 1,
                b')' | b'}' | b']' => n -= 1,
                _ => {}
            },
        }
    }
    n
}

/// A Go group member's names (`A`, `A, B`) include `query`.
fn go_member_declares(line: &str, query: &str) -> bool {
    let mut s = line.trim_start();
    loop {
        let id = ident(s);
        if id.is_empty() {
            return false;
        }
        if id == query {
            return true;
        }
        match s[id.len()..].trim_start().strip_prefix(',') {
            Some(r) => s = r.trim_start(),
            None => return false,
        }
    }
}

/// Definitions spread over lines: a script method whose parameters continue below (`load(` ...
/// `): Promise<T> {`), judged on the joined lines so a call spread the same way stays a reference;
/// and a GNU-style C function, whose return type stands alone on the line above (`static int` /
/// `parse (const char *s)`).
fn spread_definition(lines: &[&str], idx: usize, query: &str, lang: Lang) -> bool {
    let line = lines[idx];
    match lang {
        Lang::Script => {
            paren_balance(strip_line_comment(line)) > 0 && joined_lines(&lines[idx..]).is_some_and(|j| is_definition(&j, query, lang))
        }
        Lang::CLike if idx > 0 && line.starts_with(query) => {
            let prev = lines[idx - 1];
            !prev.starts_with(char::is_whitespace) && is_return_type(prev) && is_definition(&format!("{} {line}", prev.trim_end()), query, lang)
        }
        _ => false,
    }
}

/// Whether `query` occurs in `line` as a whole identifier: the characters around it (real
/// characters, not bytes) are not identifier characters.
fn has_identifier(line: &str, query: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = line[from..].find(query) {
        let at = from + pos;
        let end = at + query.len();
        let prev_ok = line[..at].chars().next_back().is_none_or(|c| !is_ident_char(c));
        let next_ok = line[end..].chars().next().is_none_or(|c| !is_ident_char(c));
        if prev_ok && next_ok {
            return true;
        }
        from = at + line[at..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// The leading identifier of `s` (possibly empty).
fn ident(s: &str) -> &str {
    let end = s.find(|c: char| !is_ident_char(c)).unwrap_or(s.len());
    &s[..end]
}

/// `s` without the leading word `w` (which must be followed by whitespace), trimmed.
fn strip_word<'a>(s: &'a str, w: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(w)?;
    rest.starts_with(char::is_whitespace).then(|| rest.trim_start())
}

/// `s` after a balanced bracket group that it starts with (`(..)`, `<..>`), trimmed.
fn skip_group(s: &str, open: char, close: char) -> Option<&str> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(s[i + c.len_utf8()..].trim_start());
            }
        }
        if depth == 0 {
            return None;
        }
    }
    None
}

/// Words that can precede a declaration without changing what it declares.
const MODIFIERS: &[&str] = &[
    "pub", "export", "default", "declare", "async", "unsafe", "extern", "static", "public", "private", "protected",
    "internal", "abstract", "final", "sealed", "override", "virtual", "inline", "open", "data", "partial", "readonly",
    "fileprivate", "mut", "local", "lazy", "suspend", "operator", "tailrec", "external", "const", "constexpr",
    "explicit", "friend", "synchronized", "native", "transient", "volatile", "dyn", "get", "set", "auto", "new",
];

/// Keywords whose next name is the thing declared.
const DEFINERS: &[&str] = &[
    "fn", "struct", "enum", "union", "trait", "type", "mod", "static", "const", "let", "var", "val", "class",
    "interface", "function", "def", "func", "fun", "namespace", "module", "object", "protocol", "record", "typedef",
    "typealias", "extension", "actor", "alias", "macro_rules!", "#define", "constexpr",
];

/// Whether `line` declares `query` (see the module documentation).
fn is_definition(line: &str, query: &str, lang: Lang) -> bool {
    let t = line.trim_start();
    let hash_comment = matches!(lang, Lang::Python | Lang::Ruby | Lang::Shell);
    if t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') || t.starts_with("--") || (hash_comment && t.starts_with('#')) {
        return false;
    }
    // Python module-level assignments (`NAME = ...`, `NAME: T = ...`) declare constants and globals.
    if lang == Lang::Python && line.starts_with(query) {
        let rest = line[query.len()..].trim_start();
        if (rest.starts_with('=') && !rest.starts_with("==")) || rest.starts_with(':') {
            return true;
        }
    }
    // Shell functions: `name() {`.
    if lang == Lang::Shell && ident(t) == query && t[query.len()..].trim_start().starts_with("()") {
        return true;
    }
    let mut s = t;
    for _ in 0..12 {
        if declares(s, query, lang) {
            return true;
        }
        // Visibility with a scope: `pub(crate)`, `pub(in a::b)`.
        if s.starts_with("pub(") {
            match skip_group(&s[3..], '(', ')') {
                Some(after) => {
                    s = after;
                    continue;
                }
                None => return false,
            }
        }
        // `extern "C"`.
        if let Some(rest) = strip_word(s, "extern")
            && rest.starts_with('"')
        {
            s = rest[1..].find('"').map_or(rest, |q| rest[q + 2..].trim_start());
            continue;
        }
        match MODIFIERS.iter().find_map(|m| strip_word(s, m)) {
            Some(rest) => s = rest,
            None => break,
        }
    }
    callable_definition(s, query, lang)
}

/// `s` starts with a declaring keyword whose name is `query`.
fn declares(s: &str, query: &str, lang: Lang) -> bool {
    // `impl<T> Trait for Type<T>` / `impl Type`: the implemented type.
    if lang == Lang::Rust
        && let Some(rest) = s.strip_prefix("impl").filter(|r| r.starts_with([' ', '<']))
    {
        let rest = rest.trim_start();
        let rest = if rest.starts_with('<') { skip_group(rest, '<', '>').unwrap_or(rest) } else { rest };
        let target = match rest.find(" for ") {
            Some(i) => rest[i + 5..].trim_start(),
            None => rest,
        };
        let target = target.trim_start_matches(['&', '*']).trim_start_matches("dyn ").trim_start();
        // A path (`crate::a::Type`) names its last segment.
        let path_end = target.find(|c: char| !(is_ident_char(c) || c == ':')).unwrap_or(target.len());
        return target[..path_end].rsplit("::").next() == Some(query);
    }
    for d in DEFINERS {
        let rest = match strip_word(s, d) {
            Some(r) => r,
            // Generators: `function* name` and `function*name`.
            None if *d == "function" => match s.strip_prefix("function*") {
                Some(r) => r.trim_start(),
                None => continue,
            },
            None => continue,
        };
        let mut rest = rest.trim_start_matches('*').trim_start();
        // `enum class X`, `static mut X`, `let mut x`, `def self.x`, `const enum X`.
        let mut type_keyword = matches!(*d, "struct" | "enum" | "union" | "class" | "interface" | "record");
        for skip in ["class", "struct", "mut", "enum"] {
            if let Some(r) = strip_word(rest, skip) {
                rest = r;
                type_keyword |= skip != "mut";
            }
        }
        rest = rest.strip_prefix("self.").unwrap_or(rest);
        // Go methods: `func (r *T) Name(`.
        if *d == "func" && rest.starts_with('(') {
            rest = skip_group(rest, '(', ')').unwrap_or("");
        }
        // C family: `struct stat st;` and `static struct option opts[] = {` use the type; only
        // `struct node {`, `class Foo : Base`, `record Point(...)`... declare it.
        if lang == Lang::CLike && type_keyword {
            let (name, after) = type_head(rest);
            if ident(&name) == query && is_type_body(after) {
                return true;
            }
            continue;
        }
        if last_segment(rest) == query {
            return true;
        }
    }
    false
}

/// The last part of the (possibly dotted) name `s` starts with: `M.name`, `Type::name` and
/// `obj:name` give `name`; a separator not followed by a name ends it (`Name:` gives `Name`).
fn last_segment(s: &str) -> &str {
    let (mut start, mut end) = (0, 0);
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap_or(' ');
        if is_ident_char(c) {
            i += c.len_utf8();
            end = i;
            continue;
        }
        if matches!(c, '.' | ':') && end == i && end > start {
            let j = if s[i..].starts_with("::") { i + 2 } else { i + 1 };
            if s[j..].chars().next().is_some_and(is_ident_char) {
                start = j;
                end = j;
                i = j;
                continue;
            }
        }
        break;
    }
    &s[start..end]
}

/// Methods and functions without a declaring keyword: class methods and object members in
/// scripts (`name(args) {`, `name = (args) =>`, `name: function`), and C-style definitions
/// (`Type name(args) {`, `Type Class::name(args)`).
fn callable_definition(s: &str, query: &str, lang: Lang) -> bool {
    match lang {
        Lang::Script => {
            if ident(s) != query {
                return false;
            }
            let rest = s[query.len()..].trim_start();
            let rest = rest.strip_prefix('?').unwrap_or(rest).trim_start();
            // A method: `name(args) {`, `name<T>(args): T {`.
            let params = if rest.starts_with('<') { skip_group(rest, '<', '>').unwrap_or("") } else { rest };
            if params.starts_with('(') {
                return skip_group(params, '(', ')')
                    .is_some_and(|tail| tail.starts_with('{') || (tail.starts_with(':') && tail.trim_end().ends_with('{')));
            }
            // A field or member holding a function: `name = (args) =>`, `name: async function`.
            let value = match (rest.strip_prefix('='), rest.strip_prefix(':')) {
                (Some(v), _) if !v.starts_with(['=', '>']) => v,
                (None, Some(v)) => v,
                _ => return false,
            };
            let value = value.trim_start();
            let value = strip_word(value, "async").unwrap_or(value);
            value.starts_with("function") || is_arrow(value)
        }
        Lang::CLike => c_style_definition(s, query),
        _ => false,
    }
}

/// `(args) => ...`, `(args): T => ...` or `arg => ...`.
fn is_arrow(value: &str) -> bool {
    if value.starts_with('(') {
        return skip_group(value, '(', ')').is_some_and(|t| t.starts_with("=>") || (t.starts_with(':') && t.contains("=>")));
    }
    let id = ident(value);
    !id.is_empty() && value[id.len()..].trim_start().starts_with("=>")
}

const CONTROL_WORDS: &[&str] = &[
    "if", "else", "while", "for", "foreach", "switch", "case", "return", "throw", "new", "delete", "sizeof", "await",
    "yield", "catch", "do", "goto", "using", "import", "echo", "print", "assert", "typeof", "when",
];

fn c_style_definition(s: &str, query: &str) -> bool {
    // `int foo(int x) { // note` ends where the comment starts.
    let s = strip_line_comment(s);
    if !(s.ends_with('{') || s.ends_with(')') || s.ends_with(';') || s.ends_with("const") || s.ends_with("override")) {
        return false;
    }
    // The first `query(` that is a whole identifier.
    let mut from = 0;
    while let Some(pos) = s[from..].find(query) {
        let at = from + pos;
        let end = at + query.len();
        from = at + query.len();
        let prev = s[..at].chars().next_back();
        if prev.is_some_and(is_ident_char) || s[end..].chars().next().is_some_and(is_ident_char) {
            continue;
        }
        if !s[end..].trim_start().starts_with('(') {
            continue;
        }
        let prefix = s[..at].trim_end();
        // `Class::name(` (a C++ member definition) or `Type name(`.
        let prefix = prefix.strip_suffix("::").map(|p| p.trim_end_matches(|c: char| is_ident_char(c))).unwrap_or(prefix).trim_end();
        if prefix.is_empty() || prefix.contains(['=', '(', ',', '.', '"', '\'', '!', '?', '|', '+']) || prefix.contains("->") || prefix.contains("<<") {
            return false;
        }
        if !prefix.ends_with(|c: char| is_ident_char(c) || matches!(c, '*' | '&' | '>' | ']')) {
            return false;
        }
        let first = ident(prefix);
        if CONTROL_WORDS.contains(&first) {
            return false;
        }
        // A call ends with `);` and has no type in front (`foo(x);`, already excluded); `Type name(args);`
        // is a declaration (a prototype or a constructed object): both declare the name.
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_matched_whole_with_real_neighbouring_characters() {
        assert!(has_identifier("fn run()", "run"));
        assert!(has_identifier("let run_task = 1;", "run_task"));
        assert!(!has_identifier("let run_task = 1;", "run"));
        assert!(!has_identifier("let rerun = 1;", "run"));
        // Non-ASCII around or inside the identifier: no panic, real characters decide.
        assert!(!has_identifier("let éfoo = 1;", "foo"));
        assert!(!has_identifier("let fooé = 1;", "foo"));
        assert!(has_identifier("x = «foo»", "foo"));
        assert!(has_identifier("let ação = 1; ação()", "ação"));
        assert!(has_identifier("é ação", "ação"));
        assert!(!has_identifier("éação", "ação"));
        assert!(has_identifier("日本 foo", "foo"));
    }

    #[test]
    fn definitions_are_recognized() {
        let rs = |l: &str, q: &str| is_definition(l, q, Lang::Rust);
        for (l, q) in [
            ("pub fn build_tool()", "build_tool"),
            ("pub(crate) fn helper() {", "helper"),
            ("pub(super) const LIMIT: usize = 3;", "LIMIT"),
            ("pub(in crate::a) static mut COUNTER: u32 = 0;", "COUNTER"),
            ("    pub(crate) async unsafe fn go() {}", "go"),
            ("extern \"C\" fn callback()", "callback"),
            ("pub const fn new() -> Self {", "new"),
            ("macro_rules! my_macro {", "my_macro"),
            ("impl<T: Clone> Store<T> {", "Store"),
            ("impl<'a> fmt::Display for Wrapper<'a> {", "Wrapper"),
            ("pub enum Mode {", "Mode"),
            ("union Bits {", "Bits"),
        ] {
            assert!(rs(l, q), "{l}");
        }
        assert!(!rs("let x = build_tool();", "build_tool"));
        assert!(!rs("// fn helper() is old", "helper"));
        let js = |l: &str, q: &str| is_definition(l, q, Lang::Script);
        for (l, q) in [
            ("export function calculateTotal()", "calculateTotal"),
            ("export async function load(url) {", "load"),
            ("export default function App() {", "App"),
            ("export default class Store {", "Store"),
            ("export const handler = async (req) => {", "handler"),
            ("const fmt = x => x.trim();", "fmt"),
            ("  async fetchAll(ids: string[]): Promise<void> {", "fetchAll"),
            ("  static create() {", "create"),
            ("  onClick = (e) => {", "onClick"),
            ("export abstract class Base {", "Base"),
            ("export const enum Color {", "Color"),
            ("export namespace Utils {", "Utils"),
            ("function* walk(node) {", "walk"),
        ] {
            assert!(js(l, q), "{l}");
        }
        for l in ["let x = calculateTotal();", "if (calculateTotal(a)) {", "calculateTotal(a, function () {", "return calculateTotal(x);"] {
            assert!(!js(l, "calculateTotal"), "{l}");
        }
        assert!(is_definition("class SessionStore:", "SessionStore", Lang::Python));
        assert!(is_definition("async def fetch(url):", "fetch", Lang::Python));
        assert!(is_definition("MAX_SIZE = 10", "MAX_SIZE", Lang::Python));
        assert!(!is_definition("    MAX_SIZE == 10", "MAX_SIZE", Lang::Python));
        let go = |l: &str, q: &str| is_definition(l, q, Lang::Go);
        assert!(go("func (s *Server) Serve(l net.Listener) error {", "Serve"));
        assert!(go("func NewServer() *Server {", "NewServer"));
        assert!(go("type Server struct {", "Server"));
        assert!(!go("srv.Serve(l)", "Serve"));
        let c = |l: &str, q: &str| is_definition(l, q, Lang::CLike);
        for (l, q) in [
            ("int parse_header(const char *buf, size_t len) {", "parse_header"),
            ("static void *alloc_page(void)", "alloc_page"),
            ("void Parser::reset() {", "reset"),
            ("public static void main(String[] args) {", "main"),
            ("private async Task<int> LoadAsync(string path)", "LoadAsync"),
            ("public class OrderService {", "OrderService"),
            ("struct node {", "node"),
            ("#define BUF_SIZE 64", "BUF_SIZE"),
            ("namespace codado {", "codado"),
            ("enum class Color {", "Color"),
        ] {
            assert!(c(l, q), "{l}");
        }
        for l in ["parse_header(buf, n);", "x = parse_header(buf, n);", "return parse_header(b, n);", "if (parse_header(b, n)) {", "obj.parse_header(b);", "p->parse_header(b);"] {
            assert!(!c(l, "parse_header"), "{l}");
        }
        assert!(is_definition("def self.build(opts)", "build", Lang::Ruby));
        assert!(is_definition("deploy() {", "deploy", Lang::Shell));
        assert!(is_definition("local function setup(opts)", "setup", Lang::Other));
        assert!(is_definition("function M.setup(opts)", "setup", Lang::Other));
    }

    /// `(line, is_definition)` of each hit of `query` in `code`.
    fn hits(code: &str, query: &str, lang: Lang) -> Vec<(usize, bool)> {
        let mut out = Vec::new();
        assert!(!scan(code, query, lang, "f", usize::MAX, &mut out));
        out.into_iter().map(|m| (m.line, m.is_definition)).collect()
    }

    #[test]
    fn go_grouped_declarations_are_definitions() {
        let go = "const (\n\tMaxSize = 10 // bytes\n\tA, B = 1, 2\n)\nvar (\n\tErrX = errors.New(\"bad (x\")\n\tcfg = load(\n\t\tMaxSize,\n\t)\n) // end\ntype (\n\tServer struct {\n\t\tAddr string\n\t}\n)\nfunc f() { _ = MaxSize; _ = B; _ = Server{Addr: \"\"} }\n";
        assert_eq!(hits(go, "MaxSize", Lang::Go), vec![(2, true), (8, false), (16, false)]);
        assert_eq!(hits(go, "B", Lang::Go), vec![(3, true), (16, false)]);
        assert_eq!(hits(go, "ErrX", Lang::Go), vec![(6, true)]);
        assert_eq!(hits(go, "cfg", Lang::Go), vec![(7, true)]);
        assert_eq!(hits(go, "Server", Lang::Go), vec![(12, true), (16, false)]);
        assert_eq!(hits(go, "Addr", Lang::Go), vec![(13, false), (16, false)]);
    }

    #[test]
    fn definitions_spread_over_lines() {
        let ts = "class Store {\n  async load(\n    id: string,\n  ): Promise<T> {\n    return load(\n      id,\n    );\n  }\n}\n";
        assert_eq!(hits(ts, "load", Lang::Script), vec![(2, true), (5, false)]);
        let c = "static int\nparse (const char *s)\n{\n  return parse(s + 1);\n}\nint foo(int x) { // note\n}\nint y = foo(1); // foo(\n";
        assert_eq!(hits(c, "parse", Lang::CLike), vec![(2, true), (4, false)]);
        assert_eq!(hits(c, "foo", Lang::CLike), vec![(6, true), (8, false)]);
    }

    #[test]
    fn c_family_type_uses_are_not_definitions() {
        let c = |l: &str, q: &str| is_definition(l, q, Lang::CLike);
        for (l, q) in [("struct stat st;", "stat"), ("static struct option opts[] = {", "option"), ("enum color c = RED;", "color"), ("struct node;", "node")] {
            assert!(!c(l, q), "{l}");
        }
        for (l, q) in [
            ("struct node {", "node"),
            ("class Q_CORE_EXPORT QObject : public QBase", "QObject"),
            ("public class Repo<T> where T : class", "Repo"),
            ("public record Point(int X, int Y);", "Point"),
            ("data class User(val name: String)", "User"),
            ("class Session private constructor(val id: Long) {", "Session"),
            ("public interface Listener extends EventListener {", "Listener"),
            ("struct node *make_node(int v)", "make_node"),
        ] {
            assert!(c(l, q), "{l}");
        }
    }

    #[test]
    fn one_file_stops_at_its_budget() {
        let code = "x\n".repeat(1000);
        let mut out = Vec::new();
        assert!(scan(&code, "x", Lang::Other, "f", 10, &mut out), "more matches than the budget");
        assert_eq!(out.len(), 10);
        let mut out = Vec::new();
        assert!(!scan("x\nx\n", "x", Lang::Other, "f", 2, &mut out));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn queries_and_kinds_are_checked() {
        assert!(check_query("  parse_args ").is_ok());
        assert!(check_query("ação").is_ok());
        assert!(check_query("").is_err());
        assert!(check_query("Foo::new").unwrap_err().contains("last part"));
        assert_eq!(Filter::parse(Some("Definitions")).unwrap(), Filter::Definitions);
        assert_eq!(Filter::parse(None).unwrap(), Filter::All);
        assert!(Filter::parse(Some("callers")).unwrap_err().contains("unknown kind"));
    }
}
