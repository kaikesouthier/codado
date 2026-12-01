//! Syntax highlighting with syntect (onig regex engine) + two-face's extra syntaxes.
//!
//! Highlighting is width-independent: blocks are cached per (language, code, color depth) as
//! styled runs per source line, so resizes and re-layouts never re-highlight. Streaming code
//! blocks use [`StreamHl`], which keeps the parser state after the last complete line.

use crate::theme::{ColorDepth, Theme};
use ratatui::style::{Color, Modifier, Style};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};
use syntect::highlighting::{FontStyle, HighlightIterator, HighlightState, Highlighter, Theme as SynTheme};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// Styled runs of one source line (no newline).
pub(crate) type HlLine = Vec<(Style, String)>;
pub(crate) type HlBlock = Arc<Vec<HlLine>>;

/// Blocks longer than this render unhighlighted (cost guard).
pub(crate) const MAX_HIGHLIGHT_LINES: usize = 2000;
/// Lines longer than this (minified code) stop highlighting for the block.
const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;
const CACHE_GENERATION: usize = 1024;

struct Assets {
    syntaxes: SyntaxSet,
    theme: SynTheme,
}

fn assets() -> &'static Assets {
    static ASSETS: OnceLock<Assets> = OnceLock::new();
    ASSETS.get_or_init(|| Assets {
        syntaxes: two_face::syntax::extra_newlines(),
        theme: two_face::theme::extra().get(two_face::theme::EmbeddedThemeName::CatppuccinMocha).clone(),
    })
}

/// Loads the syntax and theme sets and compiles the regexes of common languages (tens of ms
/// in total). Call once from a background thread at startup so the first frame that shows a
/// code block does not pay for it. Safe to call concurrently with rendering.
pub fn preload() {
    let a = assets();
    let highlighter = Highlighter::new(&a.theme);
    let samples = [
        ("rs", "fn main() { let s = \"x\"; } // c"),
        ("py", "def f(x):\n    return f\"{x}\" # c"),
        ("ts", "const f = (x: number): string => `${x}`; // c"),
        ("js", "const f = (x) => `${x}`;"),
        ("json", "{\"a\": [1, true, null]}"),
        ("toml", "[a]\nb = \"c\""),
        ("yaml", "a:\n  - b: c"),
        ("bash", "for f in *.rs; do echo \"$f\"; done"),
        ("ps1", "Get-ChildItem | Where-Object { $_.Length -gt 0 }"),
        ("go", "func main() { fmt.Println(\"x\") }"),
        ("diff", "@@ -1 +1 @@\n-a\n+b"),
        ("md", "# h\n*a*"),
        ("c", "int main(void) { return 0; }"),
        ("cpp", "auto main() -> int { return 0; }"),
        ("java", "class A { void f() {} }"),
        ("html", "<div class=\"a\">x</div>"),
        ("css", "a { color: red; }"),
        ("sql", "SELECT a FROM b WHERE c = 1;"),
    ];
    for (token, code) in samples {
        let Some(syntax) = find_syntax(token) else { continue };
        let mut parse = ParseState::new(syntax);
        let mut state = HighlightState::new(&highlighter, ScopeStack::new());
        for line in code_lines(code) {
            if highlight_line(line, &mut parse, &mut state, &highlighter, &Theme::dark()).is_none() {
                break;
            }
        }
    }
}

/// The first word of a fence info string, lowercased and with common aliases resolved.
pub(crate) fn lang_token(info: &str) -> String {
    let t = info
        .trim()
        .trim_start_matches('{')
        .trim_start_matches('.')
        .split(|c: char| c == ',' || c == '{' || c == '}' || c.is_whitespace())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let alias = match t.as_str() {
        "sh" | "shell" | "zsh" | "console" | "shellsession" | "bash" => "bash",
        "ps" | "ps1" | "pwsh" | "powershell" => "ps1",
        "jsonc" | "json5" => "json",
        "c++" | "cxx" | "hpp" => "cpp",
        "c#" | "csharp" => "cs",
        "golang" => "go",
        "make" => "makefile",
        "cmd" | "bat" | "batch" => "bat",
        "patch" => "diff",
        "yml" => "yaml",
        "py3" | "python3" => "py",
        "javascript" | "node" => "js",
        "typescript" => "ts",
        "rust" => "rs",
        other => other,
    };
    alias.to_owned()
}

/// The language label shown on code panels (first word of the info string, as written).
pub(crate) fn lang_display(info: &str) -> String {
    let word = info
        .trim()
        .trim_start_matches('{')
        .trim_start_matches('.')
        .split(|c: char| c == ',' || c == '{' || c == '}' || c.is_whitespace())
        .next()
        .unwrap_or("");
    let word: String = word.chars().filter(|c| !c.is_control()).take(16).collect();
    word.to_ascii_lowercase()
}

fn is_plain(token: &str) -> bool {
    matches!(token, "" | "text" | "txt" | "plain" | "plaintext" | "output" | "log" | "none" | "ansi")
}

fn find_syntax(token: &str) -> Option<&'static SyntaxReference> {
    if is_plain(token) {
        return None;
    }
    let ss = &assets().syntaxes;
    ss.find_syntax_by_token(token).or_else(|| ss.find_syntax_by_extension(token))
}

/// True when a highlighter exists for this fence info string.
pub(crate) fn has_syntax(info: &str) -> bool {
    find_syntax(&lang_token(info)).is_some()
}

fn convert(s: syntect::highlighting::Style, theme: &Theme) -> Style {
    let fg = s.foreground;
    let mut st = Style::new().fg(theme.color(Color::Rgb(fg.r, fg.g, fg.b)));
    if s.font_style.contains(FontStyle::BOLD) {
        st = st.add_modifier(Modifier::BOLD);
    }
    if s.font_style.contains(FontStyle::ITALIC) {
        st = st.add_modifier(Modifier::ITALIC);
    }
    st
}

struct Cache {
    current: HashMap<u64, HlBlock>,
    previous: HashMap<u64, HlBlock>,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Cache { current: HashMap::new(), previous: HashMap::new() }))
}

fn cache_key(token: &str, code: &str, depth: ColorDepth) -> u64 {
    let mut h = DefaultHasher::new();
    token.hash(&mut h);
    code.hash(&mut h);
    depth.hash(&mut h);
    h.finish()
}

fn cache_get(key: u64) -> Option<HlBlock> {
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(b) = c.current.get(&key) {
        return Some(b.clone());
    }
    let b = c.previous.remove(&key)?;
    cache_put_locked(&mut c, key, b.clone());
    Some(b)
}

fn cache_put_locked(c: &mut Cache, key: u64, block: HlBlock) {
    // Two generations approximate LRU with a hard bound of 2 × CACHE_GENERATION blocks.
    if c.current.len() >= CACHE_GENERATION {
        c.previous = std::mem::take(&mut c.current);
    }
    c.current.insert(key, block);
}

fn cache_put(key: u64, block: HlBlock) {
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    cache_put_locked(&mut c, key, block);
}

/// Splits code into source lines the same way the unhighlighted path does.
pub(crate) fn code_lines(code: &str) -> impl Iterator<Item = &str> {
    let trimmed = code.strip_suffix('\n').unwrap_or(code);
    trimmed.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))
}

fn highlight_line(
    line: &str,
    parse: &mut ParseState,
    state: &mut HighlightState,
    highlighter: &Highlighter<'_>,
    theme: &Theme,
) -> Option<HlLine> {
    let ss = &assets().syntaxes;
    let mut with_nl = String::with_capacity(line.len() + 1);
    with_nl.push_str(line);
    with_nl.push('\n');
    let ops = parse.parse_line(&with_nl, ss).ok()?;
    let mut runs: HlLine = Vec::new();
    for (style, text) in HighlightIterator::new(state, &ops, &with_nl, highlighter) {
        let text = text.trim_end_matches(['\n', '\r']);
        if text.is_empty() {
            continue;
        }
        let st = convert(style, theme);
        match runs.last_mut() {
            Some((s, t)) if *s == st => t.push_str(text),
            _ => runs.push((st, text.to_owned())),
        }
    }
    Some(runs)
}

/// Highlights a complete code block. `None` means "render plain" (unknown language, too big,
/// or syntect failed).
pub(crate) fn highlight_block(info: &str, code: &str, theme: &Theme) -> Option<HlBlock> {
    let token = lang_token(info);
    let syntax = find_syntax(&token)?;
    let key = cache_key(&token, code, theme.color_depth);
    if let Some(b) = cache_get(key) {
        return Some(b);
    }
    let lines: Vec<&str> = code_lines(code).collect();
    if lines.len() > MAX_HIGHLIGHT_LINES || lines.iter().any(|l| l.len() > MAX_HIGHLIGHT_LINE_BYTES) {
        return None;
    }
    let a = assets();
    let highlighter = Highlighter::new(&a.theme);
    let mut parse = ParseState::new(syntax);
    let mut state = HighlightState::new(&highlighter, ScopeStack::new());
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        out.push(highlight_line(line, &mut parse, &mut state, &highlighter, theme)?);
    }
    let block = Arc::new(out);
    cache_put(key, block.clone());
    Some(block)
}

/// Incremental highlighter for a code block that is still being streamed: complete lines are
/// highlighted once; the partial last line is highlighted on throwaway copies of the state.
pub(crate) struct StreamHl {
    token: String,
    depth: ColorDepth,
    parse: ParseState,
    state: HighlightState,
    /// Complete lines highlighted so far.
    lines: Vec<HlLine>,
    /// The source those lines came from (complete lines, each with its `\n`).
    consumed: String,
    failed: bool,
}

// SAFETY: with the onig backend, syntect's `ParseState` stores `onig::Region`s, which own raw
// pointers to memory from `onig_region_new`. They are deep-copied on clone (`onig_region_copy`),
// freed on drop, never aliased and have no thread affinity, so moving the owning value to
// another thread is sound. Nothing here is shared between threads (`StreamHl` is not `Sync`).
unsafe impl Send for StreamHl {}

impl StreamHl {
    pub(crate) fn new(info: &str, theme: &Theme) -> Option<Self> {
        let token = lang_token(info);
        let syntax = find_syntax(&token)?;
        let highlighter = Highlighter::new(&assets().theme);
        Some(Self {
            token,
            depth: theme.color_depth,
            parse: ParseState::new(syntax),
            state: HighlightState::new(&highlighter, ScopeStack::new()),
            lines: Vec::new(),
            consumed: String::new(),
            failed: false,
        })
    }

    /// True when this state can continue highlighting `code` written in `info`.
    pub(crate) fn matches(&self, info: &str, code: &str, theme: &Theme) -> bool {
        !self.failed
            && self.depth == theme.color_depth
            && self.token == lang_token(info)
            && code.starts_with(&self.consumed)
    }

    /// Highlights `code` (which extends what was seen before). Returns one entry per source line
    /// as split by [`code_lines`], or `None` to fall back to plain rendering.
    pub(crate) fn update(&mut self, code: &str, theme: &Theme) -> Option<Vec<HlLine>> {
        if self.failed {
            return None;
        }
        let highlighter = Highlighter::new(&assets().theme);
        let new = &code[self.consumed.len()..];
        let mut rest = new;
        while let Some(nl) = rest.find('\n') {
            let line = &rest[..nl];
            let line_clean = line.strip_suffix('\r').unwrap_or(line);
            if self.lines.len() >= MAX_HIGHLIGHT_LINES || line_clean.len() > MAX_HIGHLIGHT_LINE_BYTES {
                self.failed = true;
                return None;
            }
            match highlight_line(line_clean, &mut self.parse, &mut self.state, &highlighter, theme) {
                Some(l) => self.lines.push(l),
                None => {
                    self.failed = true;
                    return None;
                }
            }
            self.consumed.push_str(&rest[..=nl]);
            rest = &rest[nl + 1..];
        }
        let mut out = self.lines.clone();
        if !rest.is_empty() {
            let partial = rest.strip_suffix('\r').unwrap_or(rest);
            let mut parse = self.parse.clone();
            let mut state = self.state.clone();
            match highlight_line(partial, &mut parse, &mut state, &highlighter, theme) {
                Some(l) => out.push(l),
                None => out.push(vec![(Style::new(), partial.to_owned())]),
            }
        }
        if out.is_empty() {
            out.push(Vec::new());
        }
        Some(out)
    }

    /// Highlights one complete source line (`raw` includes its newline) and advances the state.
    /// `None` once highlighting gave up (too many or too long lines); render plain then.
    pub(crate) fn push_line(&mut self, raw: &str, theme: &Theme) -> Option<HlLine> {
        if self.failed {
            return None;
        }
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if self.lines.len() >= MAX_HIGHLIGHT_LINES || line.len() > MAX_HIGHLIGHT_LINE_BYTES {
            self.failed = true;
            return None;
        }
        let highlighter = Highlighter::new(&assets().theme);
        match highlight_line(line, &mut self.parse, &mut self.state, &highlighter, theme) {
            Some(l) => {
                self.lines.push(l.clone());
                self.consumed.push_str(raw);
                Some(l)
            }
            None => {
                self.failed = true;
                None
            }
        }
    }

    /// Highlights a partial last line on copies of the state (nothing is committed).
    pub(crate) fn peek(&self, partial: &str, theme: &Theme) -> Option<HlLine> {
        if self.failed || partial.len() > MAX_HIGHLIGHT_LINE_BYTES {
            return None;
        }
        let highlighter = Highlighter::new(&assets().theme);
        let mut parse = self.parse.clone();
        let mut state = self.state.clone();
        highlight_line(partial, &mut parse, &mut state, &highlighter, theme)
    }

    /// Stores the fully highlighted block in the shared cache once its fence closed, so the
    /// final (non-streaming) render does not highlight it again.
    pub(crate) fn finish_into_cache(&mut self, info: &str, code: &str, theme: &Theme) {
        if !self.matches(info, code, theme) {
            return;
        }
        if let Some(lines) = self.update(code, theme) {
            let n = code_lines(code).count();
            if lines.len() == n {
                cache_put(cache_key(&self.token, code, theme.color_depth), Arc::new(lines));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(block: &[HlLine]) -> Vec<String> {
        block.iter().map(|l| l.iter().map(|(_, t)| t.as_str()).collect()).collect()
    }

    #[test]
    fn highlights_rust_and_preserves_text() {
        let theme = Theme::dark();
        let code = "fn main() {\n    println!(\"hi\");\n}\n";
        let b = highlight_block("rust", code, &theme).expect("rust syntax");
        assert_eq!(text_of(&b), ["fn main() {", "    println!(\"hi\");", "}"]);
        assert!(b[0].len() > 1, "expected several styled runs");
        let again = highlight_block("rs", code, &theme).unwrap();
        assert!(Arc::ptr_eq(&b, &again), "second call is a cache hit");
    }

    #[test]
    fn knows_extra_syntaxes() {
        for lang in ["ts", "typescript", "toml", "powershell", "python", "json", "bash", "diff", "yaml", "go", "c++"] {
            assert!(has_syntax(lang), "{lang}");
        }
        for lang in ["", "text", "nonexistent-lang"] {
            assert!(!has_syntax(lang), "{lang}");
        }
        assert_eq!(lang_token("rust,ignore"), "rs");
        assert_eq!(lang_token("{.python}"), "python");
    }

    #[test]
    fn streaming_matches_full_block() {
        let theme = Theme::dark();
        let code = "def f(x):\n    return x * 2\n\nprint(f(3))\n";
        let full = highlight_block("python", code, &theme).unwrap();
        let mut s = StreamHl::new("python", &theme).unwrap();
        let mut last = Vec::new();
        for end in 1..=code.len() {
            if !code.is_char_boundary(end) {
                continue;
            }
            assert!(s.matches("python", &code[..end], &theme));
            last = s.update(&code[..end], &theme).unwrap();
        }
        assert_eq!(text_of(&last), text_of(&full));
        assert_eq!(&last[..], &full[..]);
    }

    #[test]
    fn crlf_and_trailing_newline() {
        let theme = Theme::dark();
        let b = highlight_block("rust", "let a = 1;\r\nlet b = 2;", &theme).unwrap();
        assert_eq!(text_of(&b), ["let a = 1;", "let b = 2;"]);
        assert_eq!(code_lines("a\r\nb\n").collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(code_lines("").collect::<Vec<_>>(), [""]);
    }
}
