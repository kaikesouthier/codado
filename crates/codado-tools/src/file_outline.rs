//! `file_outline` tool: the declarations of a source file (types, functions, methods...) with
//! their line numbers, so the model can read just the part it needs.
//!
//! A line-based recognizer per language, not a parser: lines inside block comments and multi-line
//! strings (Rust raw strings, template literals, Python triple quotes, Go raw strings) are never
//! taken for declarations. Unsupported languages are reported as such.

use crate::access::network_path_error;
use crate::args::{normalize_args, parse_args};
use crate::fsutil::{decode_text, display_relative, human_size, not_found_message};
use crate::text::{cut_line, truncate_middle};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub struct FileOutlineTool;

#[derive(Deserialize)]
struct OutlineArgs {
    path: String,
}

const ALIASES: &[(&str, &str)] = &[("file", "path"), ("filename", "path"), ("file_path", "path"), ("target", "path")];

const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_SYMBOLS: usize = 2000;
const MAX_NAME_CHARS: usize = 160;
const SUPPORTED: &str = "Rust, TypeScript/JavaScript, Python, Go, C/C++, Java and C#";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {
                "type": "string",
                "description": "Source file to outline"
            }
        },
        "required": ["path"],
        "additionalProperties": false
    })
}

fn parsed(input: &Value) -> Option<OutlineArgs> {
    parse_args::<OutlineArgs>("file_outline", input.clone(), &schema(), ALIASES).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lang {
    Rust,
    Script,
    Python,
    Go,
    /// C and C++; `header` files also list prototypes (declarations ending in `;`).
    C { header: bool },
    Java,
    CSharp,
}

impl Lang {
    fn of(path: &Path) -> Option<Lang> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "rs" => Lang::Rust,
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => Lang::Script,
            "py" | "pyi" => Lang::Python,
            "go" => Lang::Go,
            "c" | "cc" | "cpp" | "cxx" | "c++" => Lang::C { header: false },
            "h" | "hh" | "hpp" | "hxx" | "inl" => Lang::C { header: true },
            "java" => Lang::Java,
            "cs" => Lang::CSharp,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SymbolEntry {
    pub line: usize,
    pub kind: &'static str,
    pub name: String,
    /// Nesting level, from indentation.
    pub depth: usize,
}

#[async_trait]
impl Tool for FileOutlineTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "file_outline".to_owned(),
            description: format!(
                "List the declarations in a source file (types, functions, methods, traits, interfaces, enums, \
                 modules, constants) with their line numbers and nesting, without reading the whole file. Use it \
                 on large files first, then read the lines you need with offset/limit. Supports {SUPPORTED}; for \
                 other files use grep or read."
            ),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let p = parsed(input)?.path;
        Some(format!("Outline {}", Path::new(p.trim()).file_name()?.to_string_lossy()))
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let Some(args) = parsed(input) else { return crate::write::unreadable("Outline", input) };
        let abs = ctx.resolve(&args.path);
        PermissionInfo {
            title: format!("Outline {}", display_relative(&abs, &ctx.cwd)),
            detail: abs.display().to_string(),
            pattern: Some(abs.to_string_lossy().into_owned()),
        }
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let p = parsed(input)?.path;
        Some(vec![ctx.resolve(&p)])
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<OutlineArgs>("file_outline", input, &schema(), ALIASES)
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: OutlineArgs = match parse_args("file_outline", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        if args.path.trim().is_empty() {
            return ToolOutput::error("Error: `path` is empty: name the source file to outline.");
        }
        let abs = ctx.resolve(&args.path);
        if crate::is_network_path(&abs) {
            return ToolOutput::error(network_path_error(&abs));
        }
        // Everything is checked before a byte is read.
        let meta = match tokio::fs::metadata(&abs).await {
            Ok(m) => m,
            Err(_) => return ToolOutput::error(not_found_message(&abs)),
        };
        if meta.is_dir() {
            return ToolOutput::error(format!(
                "Error: {} is a directory. Use the list tool (or glob) to see its files, then outline one file.",
                abs.display()
            ));
        }
        if !meta.is_file() {
            return ToolOutput::error(format!("Error: {} is not a regular file.", abs.display()));
        }
        if meta.len() > MAX_FILE_BYTES {
            return ToolOutput::error(format!(
                "Error: {} is {}; file_outline reads files up to {} MB. Use grep to find declarations in it.",
                abs.display(),
                human_size(meta.len()),
                MAX_FILE_BYTES / (1024 * 1024)
            ));
        }
        let Some(lang) = Lang::of(&abs) else {
            return ToolOutput::error(format!(
                "Error: file_outline does not support {} (supported: {SUPPORTED}). Use grep to find declarations, \
                 or read with offset/limit.",
                abs.file_name().map_or_else(|| abs.display().to_string(), |n| n.to_string_lossy().into_owned())
            ));
        };
        let bytes = match tokio::fs::read(&abs).await {
            Ok(b) => b,
            Err(e) => return ToolOutput::error(format!("Error: could not read {}: {e}", abs.display())),
        };
        let utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
        if !utf16 && memchr::memchr(0, &bytes[..bytes.len().min(8192)]).is_some() {
            return ToolOutput::error(format!("Error: {} is a binary file.", abs.display()));
        }
        let outlined = tokio::task::spawn_blocking(move || {
            let text = decode_text(&bytes).text;
            let lines = text.lines().count();
            (extract_symbols(&text, lang), lines)
        })
        .await;
        let (symbols, lines) = match outlined {
            Ok(v) => v,
            Err(e) => return ToolOutput::error(format!("Error: outlining failed unexpectedly: {e}")),
        };
        let display = display_relative(&abs, &ctx.cwd);
        if symbols.is_empty() {
            return ToolOutput::ok(format!(
                "No declarations found in {display} ({lines} lines). Use read (with offset/limit) or grep instead."
            ))
            .with_metadata(json!({"path": display, "total_lines": lines, "symbols_count": 0}));
        }
        let mut out = format!("Outline of {display} ({lines} lines, {} declarations):\n\n", symbols.len());
        for s in symbols.iter().take(MAX_SYMBOLS) {
            let _ = writeln!(out, "{}- L{:<5} {:<9} {}", "  ".repeat(s.depth.min(12)), s.line, s.kind, s.name);
        }
        if symbols.len() > MAX_SYMBOLS {
            let _ = writeln!(out, "[{} more declarations not shown; read the file in parts]", symbols.len() - MAX_SYMBOLS);
        }
        let (content, truncated) =
            truncate_middle(out.trim_end(), ctx.limits.tool_output_chars.max(1000), "read the file in parts or grep");
        let mut result = ToolOutput::ok(content).with_metadata(json!({
            "path": display,
            "total_lines": lines,
            "symbols_count": symbols.len(),
        }));
        result.truncated = truncated || symbols.len() > MAX_SYMBOLS;
        result
    }
}

// ---- scanning ---------------------------------------------------------------------------------

/// Where a line starts: in code, or inside something that continues from an earlier line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Code,
    /// Nesting depth (Rust block comments nest).
    BlockComment(u32),
    /// A quoted string (only Rust strings continue across lines).
    Str(u8),
    /// A Rust raw string with this many `#`.
    RawStr(usize),
    /// A JavaScript template literal or a Go raw string.
    Backtick,
    /// A Python triple-quoted string.
    Triple(u8),
}

struct Scanner {
    lang: Lang,
    state: State,
}

impl Scanner {
    fn new(lang: Lang) -> Self {
        Self { lang, state: State::Code }
    }

    /// Updates the state through one line.
    fn feed(&mut self, line: &str) {
        let b = line.as_bytes();
        let py = self.lang == Lang::Python;
        let rust = self.lang == Lang::Rust;
        let mut i = 0;
        while i < b.len() {
            match self.state {
                State::Code => match b[i] {
                    b'/' if !py && b.get(i + 1) == Some(&b'/') => break,
                    b'/' if !py && b.get(i + 1) == Some(&b'*') => {
                        self.state = State::BlockComment(1);
                        i += 2;
                    }
                    b'#' if py => break,
                    q @ (b'"' | b'\'') if py && b[i..].starts_with(&[q, q, q]) => {
                        self.state = State::Triple(q);
                        i += 3;
                    }
                    // A regular expression may hold `/*` or a quote (`/\/*$/`): skipped whole.
                    b'/' if self.lang == Lang::Script && regex_can_start(&b[..i]) => i = skip_regex(b, i),
                    b'\'' if rust => i = skip_rust_quote(b, i),
                    b'r' if rust && (i == 0 || !is_ident_byte(b[i - 1]) || (b[i - 1] == b'b' && (i == 1 || !is_ident_byte(b[i - 2])))) => {
                        let mut j = i + 1;
                        while b.get(j) == Some(&b'#') {
                            j += 1;
                        }
                        if b.get(j) == Some(&b'"') {
                            self.state = State::RawStr(j - i - 1);
                            i = j + 1;
                        } else {
                            i += 1;
                        }
                    }
                    q @ (b'"' | b'\'') => {
                        self.state = State::Str(q);
                        i += 1;
                    }
                    b'`' if matches!(self.lang, Lang::Script | Lang::Go) => {
                        self.state = State::Backtick;
                        i += 1;
                    }
                    _ => i += 1,
                },
                State::BlockComment(depth) => {
                    if b[i..].starts_with(b"*/") {
                        self.state = if depth <= 1 { State::Code } else { State::BlockComment(depth - 1) };
                        i += 2;
                    } else if rust && b[i..].starts_with(b"/*") {
                        self.state = State::BlockComment(depth + 1);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                State::Str(q) => {
                    if b[i] == b'\\' {
                        i += 2;
                    } else {
                        if b[i] == q {
                            self.state = State::Code;
                        }
                        i += 1;
                    }
                }
                State::RawStr(hashes) => {
                    if b[i] == b'"' && b.len() >= i + 1 + hashes && b[i + 1..i + 1 + hashes].iter().all(|&c| c == b'#') {
                        self.state = State::Code;
                        i += 1 + hashes;
                    } else {
                        i += 1;
                    }
                }
                State::Backtick => {
                    if b[i] == b'\\' && self.lang == Lang::Script {
                        i += 2;
                    } else {
                        if b[i] == b'`' {
                            self.state = State::Code;
                        }
                        i += 1;
                    }
                }
                State::Triple(q) => {
                    if b[i..].starts_with(&[q, q, q]) {
                        self.state = State::Code;
                        i += 3;
                    } else if b[i] == b'\\' {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
        }
        // Only Rust strings continue on the next line; elsewhere an unclosed quote was an
        // apostrophe in text, a regex or a line continuation, none of which should hide code.
        if matches!(self.state, State::Str(_)) && !rust {
            self.state = State::Code;
        }
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether a `/` that follows `before` (and does not start a comment) opens a JavaScript regular
/// expression rather than dividing: at the start of the line, after an operator or opening
/// punctuation, or after a keyword such as `return`. Not after `<` (JSX closing tags).
fn regex_can_start(before: &[u8]) -> bool {
    let Some(end) = before.iter().rposition(|c| !c.is_ascii_whitespace()) else { return true };
    let c = before[end];
    if is_ident_byte(c) || c == b'$' {
        let start = before[..end].iter().rposition(|&c| !(is_ident_byte(c) || c == b'$')).map_or(0, |p| p + 1);
        return matches!(&before[start..=end], b"return" | b"typeof" | b"case" | b"yield" | b"await" | b"void" | b"delete" | b"in" | b"of");
    }
    matches!(c, b'(' | b',' | b'=' | b':' | b'[' | b'!' | b'&' | b'|' | b'?' | b'{' | b'}' | b';' | b'+' | b'-' | b'%' | b'~' | b'^')
}

/// Past the regular expression literal that starts at `i` (escapes and `[...]` classes respected);
/// without a closing `/` on the line it was a division after all: just past it.
fn skip_regex(b: &[u8], i: usize) -> usize {
    let mut class = false;
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => return j + 1,
            _ => {}
        }
        j += 1;
    }
    i + 1
}

/// Past a Rust `'`: a char literal (`'x'`, `'\n'`, `'é'`) or a lifetime (`'a`).
fn skip_rust_quote(b: &[u8], i: usize) -> usize {
    if b.get(i + 1) == Some(&b'\\') {
        // Past the escaped character, which may be a quote itself (`'\''`).
        let mut j = (i + 3).min(b.len());
        while j < b.len() && b[j] != b'\'' {
            j += 1;
        }
        return j + 1;
    }
    // One character (1 to 4 bytes) then a closing quote: a char literal.
    let len = match b.get(i + 1) {
        Some(&c) if c < 0x80 => 1,
        Some(&c) if c >= 0xF0 => 4,
        Some(&c) if c >= 0xE0 => 3,
        Some(_) => 2,
        None => return i + 1,
    };
    if b.get(i + 1 + len) == Some(&b'\'') { i + 2 + len } else { i + 1 }
}

/// The declarations of `content`, read as `lang`.
fn extract_symbols(content: &str, lang: Lang) -> Vec<SymbolEntry> {
    let mut out: Vec<(usize, &'static str, String, usize)> = Vec::new();
    let mut scanner = Scanner::new(lang);
    // Go: inside `type ( ... )`, with the brace depth inside it.
    let mut go_group: Option<i64> = None;
    // C: the previous line when it starts at column 0 and declared nothing (a GNU-style return
    // type, `static int` above `parse (const char *s)`).
    let mut return_type = "";
    let lines: Vec<&str> = content.lines().collect();
    for (idx, raw) in lines.iter().copied().enumerate() {
        let in_code = scanner.state == State::Code;
        scanner.feed(raw);
        let prev_type = std::mem::take(&mut return_type);
        if !in_code {
            continue;
        }
        let t = raw.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') {
            continue;
        }
        let width: usize = raw.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum();
        let found = match lang {
            Lang::Rust => rust_symbol(t),
            Lang::Script => script_symbol(t, width > 0).or_else(|| {
                // A class member whose parameters continue on the next lines (`load(` then
                // `id: string,` then `): Promise<T> {`): judged on the joined lines, so a call
                // spread over lines (`foo(` ... `);`) stays out.
                if width == 0 || paren_balance(strip_line_comment(t)) <= 0 {
                    return None;
                }
                method(&joined_lines(&lines[idx..])?)
            }),
            Lang::Python => python_symbol(t),
            Lang::Go => {
                if let Some(depth) = go_group {
                    let found = if depth == 0 && strip_line_comment(t) == ")" {
                        go_group = None;
                        None
                    } else if depth == 0 {
                        go_type_spec(t)
                    } else {
                        None
                    };
                    if let Some(d) = go_group.as_mut() {
                        *d += t.matches('{').count() as i64 - t.matches('}').count() as i64;
                    }
                    found
                } else if t.starts_with("type (") || t == "type(" {
                    go_group = Some(0);
                    None
                } else {
                    go_symbol(t)
                }
            }
            Lang::C { .. } | Lang::Java | Lang::CSharp => c_like_symbol(t, lang).or_else(|| {
                let gnu = matches!(lang, Lang::C { .. }) && width == 0 && !prev_type.is_empty() && t.starts_with(is_ident_char);
                if !gnu {
                    return None;
                }
                c_like_symbol(&format!("{prev_type} {t}"), lang)
            }),
        };
        if found.is_none() && matches!(lang, Lang::C { .. }) && width == 0 && is_return_type(t) {
            return_type = t;
        }
        if let Some((kind, name)) = found {
            let name = cut_line(name.trim(), MAX_NAME_CHARS).into_owned();
            if !name.is_empty() {
                out.push((idx + 1, kind, name, width));
            }
        }
    }
    // Nesting from indentation, in units of the smallest indentation used by a declaration.
    let unit = out.iter().map(|e| e.3).filter(|w| *w > 0).min().unwrap_or(4).max(1);
    out.into_iter().map(|(line, kind, name, width)| SymbolEntry { line, kind, name, depth: width / unit }).collect()
}

/// `s` without the leading word `w` (followed by whitespace), trimmed.
fn word<'a>(s: &'a str, w: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(w)?;
    rest.starts_with(char::is_whitespace).then(|| rest.trim_start())
}

/// `s` after the balanced bracket group it starts with, trimmed.
fn after_group(s: &str, open: char, close: char) -> Option<&str> {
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

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn ident(s: &str) -> &str {
    &s[..s.find(|c: char| !is_ident_char(c)).unwrap_or(s.len())]
}

/// A signature up to its body or terminator: `name(args) -> T`.
fn signature(s: &str) -> String {
    let s = s.trim();
    let end = s.find('{').or_else(|| s.find(';')).unwrap_or(s.len());
    let mut sig = s[..end].trim_end();
    if let Some(w) = sig.find(" where ") {
        sig = sig[..w].trim_end();
    }
    sig.trim_end_matches(':').trim_end().to_owned()
}

/// A type name with its generics: `Name<T>` from `Name<T> {`, `Name(...)`, `Name: Base`.
fn type_name(s: &str) -> String {
    let s = s.trim();
    let id = ident(s);
    if id.is_empty() {
        return String::new();
    }
    let rest = &s[id.len()..];
    match rest.starts_with('<').then(|| after_group(rest, '<', '>')).flatten() {
        Some(after) => s[..s.len() - after.len()].trim_end().to_owned(),
        None => id.to_owned(),
    }
}

fn rust_symbol(t: &str) -> Option<(&'static str, String)> {
    if t.starts_with('#') {
        return None;
    }
    let mut s = t;
    if let Some(r) = s.strip_prefix("pub") {
        if r.starts_with('(') {
            s = after_group(r, '(', ')')?;
        } else if r.starts_with(char::is_whitespace) {
            s = r.trim_start();
        }
    }
    loop {
        if let Some(r) = word(s, "default").or_else(|| word(s, "async")).or_else(|| word(s, "unsafe")) {
            s = r;
        } else if let Some(r) = word(s, "const").filter(|r| ["fn", "unsafe", "async", "extern"].iter().any(|k| word(r, k).is_some())) {
            s = r;
        } else if let Some(r) = word(s, "extern") {
            if word(r, "crate").is_some() {
                return None;
            }
            // `extern "C" fn`: the ABI string.
            s = match r.strip_prefix('"') {
                Some(abi) => abi.find('"').map(|q| abi[q + 1..].trim_start())?,
                None => r,
            };
        } else {
            break;
        }
    }
    if let Some(r) = word(s, "fn") {
        return Some(("fn", signature(r)));
    }
    for (kw, kind) in [("struct", "struct"), ("enum", "enum"), ("union", "union"), ("trait", "trait"), ("type", "type"), ("mod", "mod")] {
        if let Some(r) = word(s, kw)
            && r.starts_with(|c: char| c.is_alphabetic() || c == '_')
        {
            return Some((kind, type_name(r)));
        }
    }
    if let Some(r) = word(s, "auto").and_then(|r| word(r, "trait")) {
        return Some(("trait", type_name(r)));
    }
    if let Some(r) = s.strip_prefix("impl").filter(|r| r.starts_with(['<', ' '])) {
        let r = r.trim_start();
        let r = if r.starts_with('<') { after_group(r, '<', '>')? } else { r };
        return Some(("impl", signature(r)));
    }
    if let Some(r) = word(s, "static") {
        let r = word(r, "mut").unwrap_or(r);
        return Some(("static", ident(r).to_owned()));
    }
    if let Some(r) = word(s, "const") {
        return Some(("const", ident(r).to_owned()));
    }
    if let Some(r) = word(s, "macro_rules!") {
        return Some(("macro", ident(r).to_owned()));
    }
    None
}

const SCRIPT_CONTROL: &[&str] = &[
    "if", "for", "while", "switch", "catch", "return", "function", "else", "do", "try", "with", "new", "typeof", "await",
    "yield", "super", "this", "import", "export",
];

fn script_symbol(t: &str, indented: bool) -> Option<(&'static str, String)> {
    let mut s = t;
    while let Some(r) = ["export", "default", "declare", "abstract", "async"].iter().find_map(|w| word(s, w)) {
        s = r;
    }
    if let Some(r) = word(s, "function").or_else(|| s.strip_prefix("function*").map(str::trim_start)) {
        return Some(("function", signature(r.trim_start_matches('*').trim_start())));
    }
    if let Some(r) = word(s, "class") {
        return Some(("class", type_name(r)));
    }
    if let Some(r) = word(s, "interface") {
        return Some(("interface", type_name(r)));
    }
    if let Some(r) = word(s, "enum").or_else(|| word(s, "const").and_then(|r| word(r, "enum"))) {
        return Some(("enum", type_name(r)));
    }
    if let Some(r) = word(s, "namespace").or_else(|| word(s, "module").filter(|r| r.starts_with(|c: char| c.is_alphabetic()))) {
        return Some(("namespace", ident(r).to_owned()));
    }
    if let Some(r) = word(s, "type") {
        let name = type_name(r);
        let rest = r[name.len().min(r.len())..].trim_start();
        if !name.is_empty() && rest.starts_with('=') {
            return Some(("type", name));
        }
    }
    for kw in ["const", "let", "var"] {
        if let Some(r) = word(s, kw) {
            let name = ident(r);
            let rest = r[name.len()..].trim_start();
            // An optional type annotation: `name: Handler = (...) =>`.
            let value = match rest.find('=') {
                Some(eq) if !name.is_empty() && !rest[eq + 1..].starts_with(['=', '>']) => rest[eq + 1..].trim_start(),
                _ => return None,
            };
            return function_value(value).map(|params| ("function", format!("{name}{params}")));
        }
    }
    if indented {
        return method(s);
    }
    None
}

/// For a value that is a function (`function (a)`, `(a, b) =>`, `async x =>`, `memo(...)`), its
/// parameter text for the outline (`(a, b)`); `None` for other values.
fn function_value(value: &str) -> Option<String> {
    let v = word(value, "async").unwrap_or(value);
    if let Some(r) = v.strip_prefix("function") {
        let r = r.trim_start_matches('*').trim_start();
        let r = r[ident(r).len()..].trim_start();
        return Some(signature(r));
    }
    let v = if v.starts_with('<') { after_group(v, '<', '>').unwrap_or(v) } else { v };
    if v.starts_with('(') {
        return match after_group(v, '(', ')') {
            Some(tail) if tail.starts_with("=>") || (tail.starts_with(':') && tail.contains("=>")) => {
                let end = v.len() - tail.len();
                let ret = tail.find("=>").map_or("", |i| tail[..i].trim());
                Some(format!("{}{}", v[..end].trim_end(), if ret.is_empty() { String::new() } else { ret.to_owned() }))
            }
            // Parameters continue on the next lines.
            None if !v.contains(')') => Some("(...)".to_owned()),
            _ => None,
        };
    }
    let id = ident(v);
    if !id.is_empty() && v[id.len()..].trim_start().starts_with("=>") {
        return Some(format!("({id})"));
    }
    for wrapper in ["memo(", "React.memo(", "forwardRef(", "React.forwardRef(", "useCallback("] {
        if v.starts_with(wrapper) {
            return Some(format!(" = {wrapper}...)"));
        }
    }
    None
}

/// A class member: `name(args) {`, `async name(args): T {`, `get name() {`, `name = (args) =>`.
fn method(t: &str) -> Option<(&'static str, String)> {
    let mut s = t;
    while let Some(r) = ["public", "private", "protected", "static", "readonly", "override", "abstract", "async", "get", "set", "declare"]
        .iter()
        .find_map(|w| word(s, w))
    {
        s = r;
    }
    let s = s.trim_start_matches('*').trim_start_matches('#');
    let name = ident(s);
    if name.is_empty() || SCRIPT_CONTROL.contains(&name) {
        return None;
    }
    let rest = s[name.len()..].trim_start();
    let rest = rest.strip_prefix(['?', '!']).unwrap_or(rest).trim_start();
    let params = if rest.starts_with('<') { after_group(rest, '<', '>')? } else { rest };
    if params.starts_with('(') {
        let tail = after_group(params, '(', ')')?;
        if tail.starts_with('{') || (tail.starts_with(':') && tail.trim_end().ends_with('{')) {
            return Some(("method", signature(s)));
        }
        return None;
    }
    let value = rest.strip_prefix('=').filter(|v| !v.starts_with(['=', '>']))?.trim_start();
    function_value(value).map(|p| ("method", format!("{name}{p}")))
}

fn python_symbol(t: &str) -> Option<(&'static str, String)> {
    let s = word(t, "async").unwrap_or(t);
    if let Some(r) = word(s, "def") {
        return Some(("def", signature(r)));
    }
    if let Some(r) = word(s, "class") {
        let name = ident(r);
        let rest = &r[name.len()..];
        let bases = if rest.starts_with('(') { &rest[..rest.len() - after_group(rest, '(', ')').unwrap_or("").len()] } else { "" };
        return Some(("class", format!("{name}{}", bases.trim_end())));
    }
    None
}

fn go_symbol(t: &str) -> Option<(&'static str, String)> {
    if let Some(r) = word(t, "func") {
        // A method keeps its receiver: `(s *Server) Serve(l net.Listener) error`.
        return Some((if r.starts_with('(') { "method" } else { "func" }, signature(r)));
    }
    if let Some(r) = word(t, "type") {
        return go_type_spec(r);
    }
    None
}

/// `Name struct {`, `Name[T any] interface {`, `Name int`, `Name = other.Type`.
fn go_type_spec(s: &str) -> Option<(&'static str, String)> {
    let name = ident(s);
    if name.is_empty() {
        return None;
    }
    let rest = s[name.len()..].trim_start();
    let (params, rest) = match rest.starts_with('[').then(|| after_group(rest, '[', ']')).flatten() {
        Some(after) => (&rest[..rest.len() - after.len()], after),
        None => ("", rest),
    };
    let kind = if word(rest, "struct").is_some() || rest.starts_with("struct{") || rest == "struct" {
        "struct"
    } else if word(rest, "interface").is_some() || rest.starts_with("interface{") || rest == "interface" {
        "interface"
    } else {
        "type"
    };
    Some((kind, format!("{name}{}", params.trim_end())))
}

const C_MODIFIERS: &[&str] = &[
    "public", "private", "protected", "internal", "static", "final", "abstract", "sealed", "partial", "virtual",
    "override", "inline", "extern", "constexpr", "consteval", "explicit", "friend", "async", "unsafe", "readonly",
    "synchronized", "native", "default", "export", "new", "strictfp",
];

const C_CONTROL: &[&str] = &[
    "if", "else", "while", "for", "foreach", "switch", "case", "return", "throw", "new", "delete", "sizeof", "await",
    "yield", "catch", "do", "goto", "using", "lock", "fixed", "typeof", "nameof",
];

fn c_like_symbol(t: &str, lang: Lang) -> Option<(&'static str, String)> {
    // `int foo(int x) { // note` ends where the comment starts.
    let t = strip_line_comment(t);
    if let Some(r) = t.strip_prefix("#define").filter(|r| r.starts_with(char::is_whitespace)) {
        return Some(("macro", ident(r.trim_start()).to_owned()));
    }
    if t.starts_with('#') || t.starts_with('@') || t.starts_with('[') {
        return None;
    }
    let mut s = t;
    if let Some(r) = s.strip_prefix("template") {
        s = after_group(r.trim_start(), '<', '>')?;
        if s.is_empty() {
            return None;
        }
    }
    while let Some(r) = C_MODIFIERS.iter().find_map(|w| word(s, w)) {
        s = r;
    }
    if let Some(r) = word(s, "typedef") {
        let r = r.trim_end();
        if !r.ends_with(';') {
            return None;
        }
        // `typedef int (*handler)(int);` names the pointer; otherwise the last word does.
        if let Some(p) = r.find("(*") {
            return Some(("typedef", ident(r[p + 2..].trim_start()).to_owned()));
        }
        let body = r.trim_end_matches(';').trim_end();
        let start = body.rfind(|c: char| !is_ident_char(c)).map_or(0, |i| i + body[i..].chars().next().map_or(1, char::len_utf8));
        return Some(("typedef", body[start..].to_owned()));
    }
    for (kw, kind) in [
        ("class", "class"),
        ("struct", "struct"),
        ("union", "union"),
        ("interface", "interface"),
        ("record", "record"),
        ("namespace", "namespace"),
        ("enum", "enum"),
    ] {
        let Some(mut r) = word(s, kw) else { continue };
        if kw == "enum" {
            r = word(r, "class").or_else(|| word(r, "struct")).unwrap_or(r);
        }
        if kw == "namespace" {
            return Some((kind, ident_path(r))).filter(|(_, n)| !n.is_empty());
        }
        let (name, after) = type_head(r);
        if name.is_empty() {
            return None;
        }
        // Only a type declaration: not `struct node;` (a forward declaration), `struct stat st;`,
        // `static struct option opts[] = {` or `struct node *make_node(int v)` (a function
        // returning one, which the function rule below lists).
        if !is_type_body(after) {
            break;
        }
        return Some((kind, name));
    }
    c_function(s, lang)
}

/// The type name after `struct`/`class`/... with its generics, and the rest of the line. An export
/// macro in front of the name is passed over (`class Q_CORE_EXPORT QObject`).
pub(crate) fn type_head(r: &str) -> (String, &str) {
    let name = type_name(r);
    let after = r[name.len().min(r.len())..].trim_start();
    let macro_like = name.len() > 1 && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if macro_like && after.starts_with(|c: char| is_ident_char(c)) && !is_type_body(after) {
        let real = type_name(after);
        let rest = after[real.len().min(after.len())..].trim_start();
        return (real, rest);
    }
    (name, after)
}

/// What follows a type's name when the line declares the type: nothing (the body is on the next
/// line), the body, a base list, a parameter list (records, Kotlin) or Scala type parameters; not
/// a variable name (`struct stat st;`), a pointer or a `;`.
pub(crate) fn is_type_body(after: &str) -> bool {
    // Kotlin: `class Foo private constructor(...)`.
    let after = ["private", "protected", "internal", "public"].iter().find_map(|m| word(after, m)).unwrap_or(after);
    after.is_empty()
        || after.starts_with(['{', ':', '(', '[', '@'])
        || ["final", "extends", "implements", "where", "permits", "with", "constructor"]
            .iter()
            .any(|w| after == *w || word(after, w).is_some() || after.strip_prefix(w).is_some_and(|r| r.starts_with('(')))
}

/// A C line that can be a return type standing alone, above a GNU-style definition
/// (`static int`, `struct node *`, `const char *`): words and pointer marks only.
pub(crate) fn is_return_type(t: &str) -> bool {
    let t = strip_line_comment(t);
    t.starts_with(is_ident_char)
        && t.chars().all(|c| is_ident_char(c) || matches!(c, ' ' | '\t' | '*' | '&' | ':' | '<' | '>' | ','))
        && !t.ends_with([',', ':'])
        && !C_CONTROL.contains(&ident(t))
}

/// `line` without a trailing `//` comment (quotes respected), trimmed at the end.
pub(crate) fn strip_line_comment(line: &str) -> &str {
    let b = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < b.len() {
        match quote {
            Some(q) if b[i] == b'\\' && q != b'`' => i += 1,
            Some(q) if b[i] == q => quote = None,
            Some(_) => {}
            None if matches!(b[i], b'"' | b'\'' | b'`') => quote = Some(b[i]),
            None if b[i] == b'/' && b.get(i + 1) == Some(&b'/') => return line[..i].trim_end(),
            None => {}
        }
        i += 1;
    }
    line.trim_end()
}

/// `(` minus `)` in `s`.
pub(crate) fn paren_balance(s: &str) -> i64 {
    s.bytes().map(|b| i64::from(b == b'(') - i64::from(b == b')')).sum()
}

/// Lines joined until the parentheses opened on the first one close, comments left out:
/// `load(` / `id: string,` / `): Promise<T> {` gives `load(id: string): Promise<T> {`. `None` when
/// they do not close within a few lines.
pub(crate) fn joined_lines(lines: &[&str]) -> Option<String> {
    const MAX_JOINED_LINES: usize = 32;
    let mut out = String::new();
    let mut depth = 0;
    for line in lines.iter().take(MAX_JOINED_LINES) {
        let piece = strip_line_comment(line).trim();
        if piece.starts_with(')') {
            // The trailing comma of the last parameter.
            let kept = out.trim_end_matches(',').len();
            out.truncate(kept);
        } else if !out.is_empty() && !out.ends_with('(') && !piece.is_empty() {
            out.push(' ');
        }
        out.push_str(piece);
        depth += paren_balance(piece);
        if depth <= 0 {
            return Some(out);
        }
    }
    None
}

/// `a.b.c` / `a::b` names (namespaces).
fn ident_path(s: &str) -> String {
    let end = s.find(|c: char| !(is_ident_char(c) || c == '.' || c == ':')).unwrap_or(s.len());
    s[..end].to_owned()
}

/// A C-style function or method definition: `Type name(args) {`, `Type Class::name(args)`.
fn c_function(s: &str, lang: Lang) -> Option<(&'static str, String)> {
    let line = s.trim_end();
    let header = matches!(lang, Lang::C { header: true });
    let ends_ok = line.ends_with('{')
        || line.ends_with(')')
        || line.ends_with("const")
        || line.ends_with("override")
        || line.ends_with("noexcept")
        || (header && line.ends_with(';'))
        || (lang == Lang::Java && line.contains(" throws ") && line.ends_with('{'));
    if !ends_ok {
        return None;
    }
    let open = line.find('(')?;
    let before = line[..open].trim_end();
    // The name: an identifier, possibly qualified (`Class::name`, `~Class`, `operator==`).
    let name_start = before
        .rfind(|c: char| !(is_ident_char(c) || c == ':' || c == '~'))
        .map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
    let name = &before[name_start..];
    let prefix = before[..name_start].trim_end();
    if name.is_empty() || name.starts_with(':') || C_CONTROL.contains(&name) {
        return None;
    }
    // Constructors have no return type: only qualified ones (`Foo::Foo(`) or, in Java and C#,
    // a capitalized name in a class body.
    if prefix.is_empty() && !name.contains("::") && !(matches!(lang, Lang::Java | Lang::CSharp) && name.starts_with(char::is_uppercase)) {
        return None;
    }
    if prefix.contains(['=', '(', ',', '.', '"', '\'', '!', '?', '|', '+', ';']) || prefix.contains("->") || prefix.contains("<<") {
        return None;
    }
    if !prefix.is_empty() && !prefix.ends_with(|c: char| is_ident_char(c) || matches!(c, '*' | '&' | '>' | ']')) {
        return None;
    }
    if C_CONTROL.contains(&ident(prefix)) {
        return None;
    }
    // The parameter list must close on this line.
    after_group(&line[open..], '(', ')')?;
    Some(("fn", signature(&line[name_start..])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(code: &str, lang: Lang) -> Vec<(String, String)> {
        extract_symbols(code, lang).into_iter().map(|s| (s.kind.to_owned(), s.name)).collect()
    }

    fn has(list: &[(String, String)], kind: &str, name: &str) -> bool {
        list.iter().any(|(k, n)| k == kind && n == name)
    }

    #[test]
    fn rust_outline() {
        let code = r##"
pub struct User {
    pub name: String,
}

pub trait Greeter {
    fn greet(&self) -> String;
}

impl Greeter for User {
    fn greet(&self) -> String {
        format!("Hello {}", self.name)
    }
}
impl<T: Clone> Store<T> where T: Send {}
impl<'a> Iterator for Iter<'a> {}
pub(super) fn helper() {}
pub(in crate::a) struct Scoped;
extern "C" fn callback(x: i32) {}
pub const fn new_const() -> u32 { 1 }
macro_rules! my_macro { () => {} }
static GLOBAL: u32 = 1;
pub static mut COUNTER: u32 = 0;
pub(crate) const LIMIT: usize = 3;
const _: () = ();
/* block comment
fn not_a_function() {}
*/
const RAW: &str = r#"
fn fake_in_raw_string() {}
pub struct FakeStruct;
"#;
const S: &str = "line one
fn fake_in_string() {}
";
let c = '"'; fn after_char_literal() {}
fn lifetime<'a>(x: &'a str) {}
"##;
        let s = names(code, Lang::Rust);
        for (k, n) in [
            ("struct", "User"),
            ("trait", "Greeter"),
            ("fn", "greet(&self) -> String"),
            ("impl", "Greeter for User"),
            ("impl", "Store<T>"),
            ("impl", "Iterator for Iter<'a>"),
            ("fn", "helper()"),
            ("struct", "Scoped"),
            ("fn", "callback(x: i32)"),
            ("fn", "new_const() -> u32"),
            ("macro", "my_macro"),
            ("static", "GLOBAL"),
            ("static", "COUNTER"),
            ("const", "LIMIT"),
            ("fn", "lifetime<'a>(x: &'a str)"),
        ] {
            assert!(has(&s, k, n), "missing {k} {n}: {s:?}");
        }
        for fake in ["not_a_function", "fake_in_raw_string", "FakeStruct", "fake_in_string"] {
            assert!(!s.iter().any(|(_, n)| n.contains(fake)), "{fake}: {s:?}");
        }
        let entries = extract_symbols(code, Lang::Rust);
        let greet_impl = entries.iter().find(|e| e.name == "greet(&self) -> String").unwrap();
        assert_eq!(greet_impl.depth, 1);
    }

    #[test]
    fn script_outline() {
        let code = r#"
export interface Config {
  port: number;
}
export function startServer(cfg: Config) {
  return true;
}
export const handler = async (req: Request, res: Response): Promise<void> => {
};
const add = (a: number, b: number) => a + b;
const double = x => x * 2;
export const Button = memo(function Button(props) {});
export default abstract class Base<T> {
  constructor(private x: number) {}
  async load(id: string): Promise<T> {
    if (id) {
      return this.fetch(id);
    }
  }
  static create() {
  }
  get value() {
  }
  onClick = (e: Event) => {
  };
}
export const enum Color { Red }
export enum Mode { A }
export namespace Utils {}
export type Id = string;
declare module "x" {}
const tpl = `
function fakeInTemplate() {}
`;
/*
export function fakeInComment() {}
*/
"#;
        let s = names(code, Lang::Script);
        for (k, n) in [
            ("interface", "Config"),
            ("function", "startServer(cfg: Config)"),
            ("function", "handler(req: Request, res: Response): Promise<void>"),
            ("function", "add(a: number, b: number)"),
            ("function", "double(x)"),
            ("class", "Base<T>"),
            ("method", "constructor(private x: number)"),
            ("method", "load(id: string): Promise<T>"),
            ("method", "create()"),
            ("method", "value()"),
            ("method", "onClick(e: Event)"),
            ("enum", "Color"),
            ("enum", "Mode"),
            ("namespace", "Utils"),
            ("type", "Id"),
        ] {
            assert!(has(&s, k, n), "missing {k} {n}: {s:?}");
        }
        assert!(s.iter().any(|(k, n)| k == "function" && n.starts_with("Button")), "{s:?}");
        for fake in ["fakeInTemplate", "fakeInComment", "if", "fetch"] {
            assert!(!s.iter().any(|(_, n)| n.starts_with(fake)), "{fake}: {s:?}");
        }
    }

    #[test]
    fn python_and_go_outlines() {
        let py = "class Store(Base):\n    \"\"\"Docs.\n    def fake(self):\n    \"\"\"\n    def get(self, key):\n        pass\n\nasync def main():\n    pass\n";
        let s = names(py, Lang::Python);
        assert_eq!(s, vec![("class".into(), "Store(Base)".into()), ("def".into(), "get(self, key)".into()), ("def".into(), "main()".into())]);
        let go = "package x\n\ntype (\n\tServer struct {\n\t\tAddr string\n\t\tOpts struct {\n\t\t\tN int\n\t\t}\n\t}\n\tID int\n\tReader interface {\n\t\tRead() error\n\t}\n)\n\ntype Count int\ntype List[T any] struct {\n}\nfunc (s *Server) Serve(l net.Listener) error {\n}\nfunc New() *Server {\n}\nvar raw = `\nfunc fake() {}\n`\n";
        let s = names(go, Lang::Go);
        for (k, n) in [
            ("struct", "Server"),
            ("type", "ID"),
            ("interface", "Reader"),
            ("type", "Count"),
            ("struct", "List[T any]"),
            ("method", "(s *Server) Serve(l net.Listener) error"),
            ("func", "New() *Server"),
        ] {
            assert!(has(&s, k, n), "missing {k} {n}: {s:?}");
        }
        assert!(!s.iter().any(|(_, n)| n == "Addr" || n == "Opts" || n == "N" || n.starts_with("fake")), "{s:?}");
    }

    #[test]
    fn c_family_outlines() {
        let c = "#include <stdio.h>\n#define BUF 64\nstruct node;\nstruct node {\n  int v;\n};\ntypedef struct node node_t;\ntypedef int (*handler)(int);\nstatic int parse(const char *s, size_t n) {\n  if (x) {\n    return parse(s, n);\n  }\n}\nstruct node *make_node(int v)\n{\n}\nvoid Parser::reset() const {\n}\n";
        let s = names(c, Lang::C { header: false });
        for (k, n) in [
            ("macro", "BUF"),
            ("struct", "node"),
            ("typedef", "node_t"),
            ("typedef", "handler"),
            ("fn", "parse(const char *s, size_t n)"),
            ("fn", "make_node(int v)"),
            ("fn", "Parser::reset() const"),
        ] {
            assert!(has(&s, k, n), "missing {k} {n}: {s:?}");
        }
        assert_eq!(s.iter().filter(|(k, n)| k == "struct" && n == "node").count(), 1, "forward declaration skipped: {s:?}");
        let java = "package a;\npublic class OrderService extends Base {\n    private final Repo repo;\n    public OrderService(Repo repo) {\n    }\n    public static void main(String[] args) throws Exception {\n        foo(bar);\n    }\n    interface Listener {}\n    enum State { A, B }\n}\n";
        let s = names(java, Lang::Java);
        for (k, n) in [
            ("class", "OrderService"),
            ("fn", "OrderService(Repo repo)"),
            ("fn", "main(String[] args) throws Exception"),
            ("interface", "Listener"),
            ("enum", "State"),
        ] {
            assert!(has(&s, k, n), "missing {k} {n}: {s:?}");
        }
        assert!(!s.iter().any(|(_, n)| n.starts_with("foo")), "{s:?}");
        let cs = "namespace Codado.Tools;\npublic sealed record Point(int X, int Y);\npublic partial class Widget\n{\n    public async Task<int> LoadAsync(string path)\n    {\n    }\n}\n";
        let s = names(cs, Lang::CSharp);
        assert!(has(&s, "namespace", "Codado.Tools"), "{s:?}");
        assert!(has(&s, "record", "Point"), "{s:?}");
        assert!(has(&s, "class", "Widget"), "{s:?}");
        assert!(has(&s, "fn", "LoadAsync(string path)"), "{s:?}");
    }

    #[test]
    fn a_typedef_ending_in_a_multibyte_character_does_not_panic() {
        let c = "typedef int x; // a→;\ntypedef int y→;\ntypedef unsigned long size_é;\n";
        let s = names(c, Lang::C { header: true });
        assert!(has(&s, "typedef", "x"), "{s:?}");
        assert!(has(&s, "typedef", "size_é"), "{s:?}");
    }

    #[test]
    fn methods_whose_parameters_continue_on_the_next_lines() {
        let code = "export class Backoff {\n  constructor(\n    private readonly initialMs = Backoff.INITIAL_MS,\n    private readonly maxMs = Backoff.MAX_MS, // cap\n  ) {\n    this.nextMs = initialMs;\n    setTimer(\n      initialMs,\n    );\n    if (\n      a\n    ) {\n    }\n  }\n\n  async load(\n    id: string,\n  ): Promise<T> {\n    return fetchIt(\n      id,\n    ).then((r) => {\n      return r;\n    });\n  }\n}\n";
        let s = names(code, Lang::Script);
        assert!(
            has(&s, "method", "constructor(private readonly initialMs = Backoff.INITIAL_MS, private readonly maxMs = Backoff.MAX_MS)"),
            "{s:?}"
        );
        assert!(has(&s, "method", "load(id: string): Promise<T>"), "{s:?}");
        // Calls and conditions spread over lines are not methods.
        for call in ["setTimer", "if", "fetchIt"] {
            assert!(!s.iter().any(|(_, n)| n.starts_with(call)), "{call}: {s:?}");
        }
        assert_eq!(s.len(), 3, "{s:?}");
    }

    #[test]
    fn c_family_declarations_are_told_from_uses_of_a_type() {
        let c = "struct stat st;\nstatic struct option opts[] = {\n  {0},\n};\nunion u val;\nenum color c = RED;\nint foo(int x) { // note\n}\nstatic int\nparse (const char *s)\n{\n}\nstruct node *\nmake_node(int v)\n{\n}\nint\nmain(void)\n{\n  int\n  y = 1;\n}\nstruct entry {\n};\nenum mode : int {\n};\n";
        let s = names(c, Lang::C { header: false });
        for (k, n) in [("fn", "foo(int x)"), ("fn", "parse (const char *s)"), ("fn", "make_node(int v)"), ("fn", "main(void)"), ("struct", "entry"), ("enum", "mode")] {
            assert!(has(&s, k, n), "missing {k} {n}: {s:?}");
        }
        for not_a_type in ["stat", "option", "u", "color"] {
            assert!(!s.iter().any(|(_, n)| n == not_a_type), "{not_a_type}: {s:?}");
        }
        assert_eq!(s.len(), 6, "{s:?}");
        let cpp = "class Q_CORE_EXPORT QObject : public QBase\n{\n};\nclass Widget final {\n};\nclass Forward;\n";
        let s = names(cpp, Lang::C { header: true });
        assert_eq!(s, vec![("class".into(), "QObject".into()), ("class".into(), "Widget".into())]);
        let cs = "public class Repo<T> where T : class\n{\n}\n";
        assert!(has(&names(cs, Lang::CSharp), "class", "Repo<T>"));
    }

    #[test]
    fn a_regex_holding_comment_or_quote_characters_hides_nothing() {
        let code = "const strip = (p) => p.replace(/\\/*$/, \"\");\nconst q = s.split(/[\"'`]/);\nconst div = a / b / c;\nexport function after() {}\nconst t = <b>x</b>; /* real\nexport function inComment() {}\n*/\nexport function last() {}\n";
        let s = names(code, Lang::Script);
        assert!(has(&s, "function", "after()"), "{s:?}");
        assert!(has(&s, "function", "last()"), "{s:?}");
        assert!(!s.iter().any(|(_, n)| n.starts_with("inComment")), "{s:?}");
    }

    #[test]
    fn go_groups_closed_with_a_comment_and_rust_escaped_quotes() {
        let go = "type (\n\tA int\n) // end of types\n\nfunc Later() {}\n";
        let s = names(go, Lang::Go);
        assert_eq!(s, vec![("type".into(), "A".into()), ("func".into(), "Later()".into())]);
        let rs = "const Q: [char; 2] = ['\\'','\"'];\nfn after_quote() {}\nconst B: u8 = b'\\'';\nfn after_byte() {}\n";
        let s = names(rs, Lang::Rust);
        assert!(has(&s, "fn", "after_quote()") && has(&s, "fn", "after_byte()"), "{s:?}");
    }
}
