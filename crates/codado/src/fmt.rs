//! Small text formatting helpers shared by the headless runner and the management commands.

use std::borrow::Cow;
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// `999`, `1.2k`, `45.6k`, `123k`, `1.23M`.
pub fn tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 100_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else if n < 1_000_000 {
        format!("{:.0}k", n as f64 / 1_000.0)
    } else {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    }
}

pub fn cost(usd: f64) -> String {
    if usd < 1.0 { format!("${usd:.4}") } else { format!("${usd:.2}") }
}

/// `0.4s`, `12.3s`, `2m05s`, `1h02m`.
pub fn elapsed(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else if secs < 3600.0 {
        let s = d.as_secs();
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        let s = d.as_secs();
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// `now`, `5m ago`, `3h ago`, `12d ago`; future timestamps (clock skew) read as `now`.
pub fn relative_time(then_ms: i64, now_ms: i64) -> String {
    let secs = (now_ms - then_ms).max(0) / 1000;
    if secs < 60 {
        "now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

// ---- untrusted text -----------------------------------------------------------------------------
//
// Model text, reasoning, tool titles, permission prompts, notices and error messages come from a
// model, a tool result or a remote server. A terminal acts on control characters instead of
// printing them: ESC starts every escape sequence (CSI, OSC, DCS, ...), U+009B is a one-character
// CSI, BEL rings, BS and CR move the cursor so later text overwrites earlier text, and the
// bidirectional controls reorder what is displayed. All of it would let that text rewrite what the
// person reads, including the approval prompt that decides whether a command runs.
//
// The helpers below make such characters visible instead of dropping them (`\x1b`, `\u{202e}`):
// the person sees that something odd was sent, and every call is stateless, so a sequence split
// across streamed deltas is neutralised just the same. They are idempotent: escaped text
// contains only printable characters, so escaping it again changes nothing. Plain UTF-8 text,
// including emoji sequences, passes through unchanged.

/// Bidirectional controls: they reorder displayed text without changing the bytes that run.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Characters no terminal output may carry raw: C0 controls (ESC among them), DEL, C1 controls,
/// bidirectional controls and the line and paragraph separators.
fn is_hostile(c: char) -> bool {
    c.is_control() || is_bidi_control(c) || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Zero-width and invisible format characters, fillers and tag characters. Harmless in prose
/// (a zero-width joiner builds emoji), but in a line the person approves they can hide text.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200D}'
            | '\u{2060}'..='\u{2064}'
            | '\u{206A}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// `\x1b` for ASCII, `\u{9b}` / `\u{202e}` above it.
fn push_escape(out: &mut String, c: char) {
    use std::fmt::Write as _;
    let u = u32::from(c);
    // Writing to a `String` cannot fail.
    let _ = if u < 0x80 { write!(out, "\\x{u:02x}") } else { write!(out, "\\u{{{u:x}}}") };
}

fn escape_where(s: &str, escape: impl Fn(char) -> bool) -> Cow<'_, str> {
    let Some((first, _)) = s.char_indices().find(|&(_, c)| escape(c)) else { return Cow::Borrowed(s) };
    let mut out = String::with_capacity(s.len() + 16);
    out.push_str(&s[..first]);
    for c in s[first..].chars() {
        if escape(c) {
            push_escape(&mut out, c);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// `s` for one line of the person's approval decision (a tool name, a title, a path, a command):
/// every control character, including newline, tab and CR, bidirectional control and invisible
/// character is written as a visible escape. Use [`one_line`] when the text should also be cut.
pub fn sanitize_line(s: &str) -> Cow<'_, str> {
    escape_where(s, |c| is_hostile(c) || is_invisible(c))
}

/// `s` for running text (model answer, reasoning, notices, error messages): newline and tab stay
/// and CRLF reads as a newline; every other control character, a lone CR (it would let the next
/// text overwrite the line) and the bidirectional controls become visible escapes.
///
/// A CR that ends one streamed chunk while its LF starts the next is escaped like a lone one.
pub fn sanitize_text(s: &str) -> Cow<'_, str> {
    let escape = |c: char| is_hostile(c) && !matches!(c, '\n' | '\t');
    if !s.chars().any(escape) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        if escape(c) {
            push_escape(&mut out, c);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// `json` (one value, compact or pretty) with the characters a terminal acts on written as
/// `\uXXXX`. Every JSON reader restores the exact same string, so the `--json` channel stays
/// value-exact, but a stream shown on a terminal cannot carry C1 or bidirectional controls.
/// `serde_json` already escapes the C0 controls; the rest can only occur inside strings.
pub fn json_terminal_safe(json: &str) -> Cow<'_, str> {
    let escape = |c: char| is_hostile(c) && !matches!(c, '\n' | '\t' | '\r');
    let Some((first, _)) = json.char_indices().find(|&(_, c)| escape(c)) else { return Cow::Borrowed(json) };
    let mut out = String::with_capacity(json.len() + 16);
    out.push_str(&json[..first]);
    for c in json[first..].chars() {
        if escape(c) {
            out.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Collapses line breaks and tabs to spaces, makes control and invisible characters visible
/// (see [`sanitize_line`]) and cuts to `max_chars` with an ellipsis. Sanitising comes first, so a
/// cut never leaves a raw control character and the cut counts what is displayed.
pub fn one_line(s: &str, max_chars: usize) -> String {
    let flat: String = s.trim().chars().map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c }).collect();
    let safe = sanitize_line(&flat);
    let mut out = String::new();
    for (i, c) in safe.chars().enumerate() {
        if i + 1 > max_chars {
            out.push('…');
            return out;
        }
        out.push(c);
    }
    out
}

/// Cuts `s` to at most `max` terminal columns, ending with `…` when cut.
pub fn truncate_width(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Pads `s` with spaces to `width` terminal columns.
pub fn pad(s: &str, width: usize) -> String {
    let w = s.width();
    let mut out = s.to_owned();
    out.extend(std::iter::repeat_n(' ', width.saturating_sub(w)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts() {
        assert_eq!(tokens(0), "0");
        assert_eq!(tokens(999), "999");
        assert_eq!(tokens(1_000), "1.0k");
        assert_eq!(tokens(12_345), "12.3k");
        assert_eq!(tokens(123_456), "123k");
        assert_eq!(tokens(1_234_567), "1.23M");
    }

    #[test]
    fn costs_and_durations() {
        assert_eq!(cost(0.0), "$0.0000");
        assert_eq!(cost(0.01234), "$0.0123");
        assert_eq!(cost(12.345), "$12.35");
        assert_eq!(elapsed(Duration::from_millis(400)), "0.4s");
        assert_eq!(elapsed(Duration::from_secs(125)), "2m05s");
        assert_eq!(elapsed(Duration::from_secs(3720)), "1h02m");
    }

    #[test]
    fn relative_times() {
        let now = 10_000_000_000;
        assert_eq!(relative_time(now, now), "now");
        assert_eq!(relative_time(now + 5_000, now), "now");
        assert_eq!(relative_time(now - 5 * 60_000, now), "5m ago");
        assert_eq!(relative_time(now - 3 * 3_600_000, now), "3h ago");
        assert_eq!(relative_time(now - 12 * 86_400_000, now), "12d ago");
    }

    #[test]
    fn one_line_flattens_and_cuts() {
        assert_eq!(one_line("  a\r\nb\tc  ", 10), "a  b c");
        assert_eq!(one_line("héllo wörld", 5), "héllo…");
        assert_eq!(one_line("", 5), "");
        assert_eq!(one_line("abc", 3), "abc");
    }

    fn raw_active(s: &str) -> Vec<char> {
        s.chars().filter(|&c| is_hostile(c) && !matches!(c, '\n' | '\t')).collect()
    }

    #[test]
    fn one_line_makes_controls_visible_and_keeps_the_neighbours() {
        assert_eq!(one_line("a\u{1b}[31mb", 50), "a\\x1b[31mb");
        assert_eq!(one_line("a\u{7}b\u{8}c\u{7f}d\0e", 50), "a\\x07b\\x08c\\x7fd\\x00e");
        assert_eq!(one_line("a\u{9b}8mb", 50), "a\\u{9b}8mb");
        assert_eq!(one_line("safe\u{202e}txt.exe", 50), "safe\\u{202e}txt.exe");
        assert_eq!(one_line("a\u{200b}b\u{feff}c", 50), "a\\u{200b}b\\u{feff}c");
        // CR, LF and TAB are flattened first, so a carriage return cannot overwrite the line.
        assert_eq!(one_line("good\rEVIL", 50), "good EVIL");
        // The cut counts displayed characters and never splits raw controls.
        assert_eq!(one_line("\u{1b}[31mabc", 5), "\\x1b[…");
        assert_eq!(one_line("日本語\u{1b}", 50), "日本語\\x1b");
    }

    #[test]
    fn sanitizers_pass_plain_utf8_through_unchanged() {
        for s in [
            "",
            "plain ascii",
            "héllo wörld — ✓ ✗ ⊘ ■ …",
            "日本語のタイトル",
            "👨\u{200d}👩\u{200d}👧 family",
            "tab\there\nnewline",
        ] {
            assert!(matches!(sanitize_text(s), Cow::Borrowed(_)), "{s:?}");
        }
        assert_eq!(sanitize_text("👨\u{200d}👩"), "👨\u{200d}👩", "joiners stay in running text");
        assert_eq!(sanitize_line("héllo ✓ 日本"), "héllo ✓ 日本");
        assert_eq!(sanitize_text("a\tb\nc"), "a\tb\nc");
    }

    #[test]
    fn running_text_keeps_newline_and_tab_and_escapes_the_rest() {
        assert_eq!(sanitize_text("a\r\nb\r\n"), "a\nb\n", "CRLF is a line break");
        assert_eq!(sanitize_text("good\rEVIL"), "good\\x0dEVIL", "a lone CR would overwrite the line");
        assert_eq!(sanitize_text("\r\r\n"), "\\x0d\n");
        assert_eq!(sanitize_text("x\u{1b}]0;title\u{7}y"), "x\\x1b]0;title\\x07y");
        assert_eq!(sanitize_text("x\u{9b}31my\u{85}"), "x\\u{9b}31my\\u{85}");
        assert_eq!(sanitize_text("a\u{2028}b\u{202d}c"), "a\\u{2028}b\\u{202d}c");
        assert_eq!(sanitize_text("line\u{b}feed\u{c}"), "line\\x0bfeed\\x0c");
    }

    #[test]
    fn a_sequence_split_across_chunks_is_neutralised_in_each_part() {
        let joined: String =
            ["ok \u{1b}", "[31", "mred \u{1b}]0;ti", "tle\u{7} done"].iter().map(|c| sanitize_text(c)).collect();
        assert!(raw_active(&joined).is_empty(), "{joined:?}");
        assert!(joined.contains("ok ") && joined.contains("red") && joined.contains("done"), "{joined}");
    }

    #[test]
    fn escaping_is_idempotent() {
        for s in ["a\u{1b}[31mb", "x\u{202e}y", "tab\there", "z\u{9b}", "cr\rlf\r\nend", "\u{200b}hidden"] {
            let once = sanitize_line(s).into_owned();
            assert_eq!(sanitize_line(&once), once, "{s:?}");
            let once = sanitize_text(s).into_owned();
            assert_eq!(sanitize_text(&once), once, "{s:?}");
        }
    }

    #[test]
    fn every_control_character_is_neutralised() {
        let controls = (0x00u32..=0x1f).chain(0x7f..=0x9f).chain([0x2028, 0x2029]).filter_map(char::from_u32);
        for c in controls {
            let input = format!("a{c}b");
            assert!(raw_active(&sanitize_line(&input)).is_empty(), "line U+{:04X}", c as u32);
            let text = sanitize_text(&input);
            assert!(raw_active(&text).is_empty(), "text U+{:04X}", c as u32);
            assert!(text.starts_with('a') && text.ends_with('b'), "text U+{:04X}: {text:?}", c as u32);
        }
        for c in ('\u{202A}'..='\u{202E}').chain('\u{2066}'..='\u{2069}').chain(['\u{200E}', '\u{200F}', '\u{061C}']) {
            let input = format!("a{c}b");
            assert!(!sanitize_text(&input).contains(c), "text U+{:04X}", c as u32);
            assert!(!sanitize_line(&input).contains(c), "line U+{:04X}", c as u32);
        }
    }

    #[test]
    fn json_stays_value_exact_and_terminal_safe() {
        let value = serde_json::json!({
            "text": "a\u{1b}[31mb\u{9b}c\u{7f}d\u{202e}e\u{2028}f\ng\th\"q\" \\ é 日本",
            "n": [1, 2.5, null, true],
        });
        for json in [serde_json::to_string(&value).unwrap(), serde_json::to_string_pretty(&value).unwrap()] {
            let safe = json_terminal_safe(&json);
            assert!(raw_active(&safe).is_empty(), "{safe:?}");
            assert_eq!(serde_json::from_str::<serde_json::Value>(&safe).unwrap(), value);
        }
        let plain = r#"{"a":"plain é"}"#;
        assert!(matches!(json_terminal_safe(plain), Cow::Borrowed(_)));
    }

    #[test]
    fn width_aware_truncation_and_padding() {
        assert_eq!(truncate_width("hello", 10), "hello");
        assert_eq!(truncate_width("hello world", 8), "hello w…");
        // CJK characters are two columns wide.
        assert_eq!(truncate_width("日本語のタイトル", 7), "日本語…");
        assert_eq!(pad("日本", 6), "日本  ");
        assert_eq!(pad("toolong", 3), "toolong");
    }
}
