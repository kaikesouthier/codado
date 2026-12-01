//! Display-width measurement, text sanitizing and greedy word wrapping into styled lines.
//!
//! Widths are computed exactly like `ratatui::buffer::Buffer::set_stringn` (grapheme clusters,
//! `CellWidth`, zero-width clusters dropped), so a wrapped line never overflows when drawn.

use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const TAB: &str = "    ";

/// Display width of `s` in terminal cells.
pub(crate) fn str_width(s: &str) -> usize {
    if s.is_ascii() {
        return s.bytes().filter(|b| !b.is_ascii_control()).count();
    }
    s.graphemes(true).filter(|g| !g.contains(char::is_control)).map(|g| g.cell_width() as usize).sum()
}

pub(crate) fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| str_width(&s.content)).sum()
}

pub(crate) fn line_width(line: &Line<'_>) -> usize {
    spans_width(&line.spans)
}

/// Bidirectional controls (embeddings, overrides, isolates, directional marks and the Arabic letter
/// mark). They reorder the text around them on terminals that implement bidi, without changing the
/// bytes: a command or file name can read differently than it is.
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Zero-width and invisible format characters, fillers and the line and paragraph separators:
/// harmless in prose, but inside a line the person approves they can hide text.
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
            | '\u{2028}'
            | '\u{2029}'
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

/// `\x1b` below U+0080, `\u{202e}` above: visible, printable and idempotent (escaped text holds
/// only printable characters, so escaping it again changes nothing).
fn push_escape(out: &mut String, c: char) {
    use std::fmt::Write as _;
    let u = u32::from(c);
    // Writing to a `String` cannot fail.
    let _ = if u < 0x80 { write!(out, "\\x{u:02x}") } else { write!(out, "\\u{{{u:x}}}") };
}

/// Replaces tabs with spaces, removes control characters and ANSI/VT escape sequences, and shows
/// bidirectional controls as visible escapes (`\u{202e}`), so that every remaining grapheme has a
/// well-defined width and no character can make the line read differently than it is.
pub(crate) fn sanitize(s: &str) -> Cow<'_, str> {
    if !s.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\t' => out.push_str(TAB),
            '\u{1b}' => skip_escape(&mut chars),
            '\n' => out.push(' '),
            c if c.is_control() => {}
            c if is_bidi_control(c) => push_escape(&mut out, c),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Per-character sanitizing without escape-sequence parsing: the result of sanitizing a string
/// equals the concatenation of sanitizing any split of it (needed for highlighted code spans).
pub(crate) fn sanitize_local(s: &str) -> Cow<'_, str> {
    if !s.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\t' => out.push_str(TAB),
            '\n' => out.push(' '),
            c if c.is_control() => {}
            c if is_bidi_control(c) => push_escape(&mut out, c),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Text of an approval prompt (or any line the person decides on) with every character that could
/// make it read differently than it is shown as a visible escape: control characters other than
/// newline and tab (ESC would start a terminal sequence, CR would let later text overwrite the
/// line; a renderer that merely drops them leaves no trace that anything was there),
/// bidirectional controls, and zero-width or invisible characters. Newline and tab stay so that
/// multi-line commands and diffs keep their shape. A zero-width joiner counts as invisible here
/// (an emoji built with joiners shows its escapes): inside an approval prompt nobody expects one.
/// Everything else, accents and scripts of any language included, is returned unchanged.
///
/// The daemon already escapes the requests it sends the same way; this is the client's own safety
/// net, which holds for a daemon that does not.
pub fn display_safe(s: &str) -> Cow<'_, str> {
    let hostile = |c: char| (c.is_control() && c != '\n' && c != '\t') || is_bidi_control(c) || is_invisible(c);
    if !s.chars().any(hostile) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        if hostile(c) {
            push_escape(&mut out, c);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.peek() {
        Some('[') => {
            chars.next();
            // CSI: parameter/intermediate bytes, then one final byte in @..~
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
        Some(']') | Some('P') | Some('_') | Some('^') => {
            chars.next();
            // OSC/DCS/APC/PM: until BEL or ST (ESC \)
            while let Some(c) = chars.next() {
                if c == '\u{7}' {
                    break;
                }
                if c == '\u{1b}' {
                    if chars.peek() == Some(&'\\') {
                        chars.next();
                    }
                    break;
                }
            }
        }
        Some(_) => {
            chars.next();
        }
        None => {}
    }
}

/// Splits text into logical lines, normalizing CRLF and emulating carriage-return overwrites
/// (progress bars) by keeping the text after the last lone `\r`.
pub(crate) fn logical_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|l| {
        let l = l.strip_suffix('\r').unwrap_or(l);
        match l.rfind('\r') {
            Some(i) if i + 1 < l.len() => &l[i + 1..],
            Some(i) => &l[..i],
            None => l,
        }
    })
}

/// Truncates `s` to at most `max` cells, appending `…` when something was cut.
pub(crate) fn truncate(s: &str, max: usize) -> Cow<'_, str> {
    if str_width(s) <= max {
        return Cow::Borrowed(s);
    }
    if max == 0 {
        return Cow::Borrowed("");
    }
    let mut out = String::new();
    let mut w = 0;
    for g in s.graphemes(true) {
        if g.contains(char::is_control) {
            continue;
        }
        let gw = g.cell_width() as usize;
        if w + gw > max - 1 {
            break;
        }
        out.push_str(g);
        w += gw;
    }
    out.push('…');
    Cow::Owned(out)
}

/// Keeps the last `max` cells of `s`, prefixing `…` when something was cut.
pub(crate) fn truncate_start(s: &str, max: usize) -> Cow<'_, str> {
    if str_width(s) <= max {
        return Cow::Borrowed(s);
    }
    if max == 0 {
        return Cow::Borrowed("");
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut w = 0;
    for g in s.graphemes(true).rev() {
        if g.contains(char::is_control) {
            continue;
        }
        let gw = g.cell_width() as usize;
        if w + gw > max - 1 {
            break;
        }
        kept.push(g);
        w += gw;
    }
    let mut out = String::from("…");
    out.extend(kept.into_iter().rev());
    Cow::Owned(out)
}

/// Appends `text` with `style` to a span list, merging with the last span when styles match.
pub(crate) fn push_span(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    spans.push(Span::styled(text.to_owned(), style));
}

/// Cuts a single-row line to at most `width` cells (for headers and markers built by hand).
pub(crate) fn fit_line(mut line: Line<'static>, width: usize) -> Line<'static> {
    if line_width(&line) <= width {
        return line;
    }
    let mut used = 0;
    let mut keep = 0;
    for span in &mut line.spans {
        let w = str_width(&span.content);
        if used + w <= width {
            used += w;
            keep += 1;
            continue;
        }
        let room = width - used;
        let mut cut = String::new();
        let mut cw = 0;
        for g in span.content.graphemes(true) {
            let gw = if g.contains(char::is_control) { 0 } else { g.cell_width() as usize };
            if cw + gw > room {
                break;
            }
            cut.push_str(g);
            cw += gw;
        }
        span.content = Cow::Owned(cut);
        keep += 1;
        break;
    }
    line.spans.truncate(keep);
    line
}

/// Pads a line with `style`d spaces up to `width` cells (used for background panels).
pub(crate) fn pad_line(line: &mut Line<'static>, width: usize, style: Style) {
    let w = line_width(line);
    if w < width {
        push_span(&mut line.spans, &" ".repeat(width - w), style);
    }
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x20000..=0x3FFFD)
}

/// Characters that must not start a line (kinsoku): they stick to the previous cluster.
fn no_break_before(c: char) -> bool {
    matches!(
        c,
        '、' | '。'
            | '，'
            | '．'
            | '：'
            | '；'
            | '？'
            | '！'
            | '）'
            | '」'
            | '』'
            | '】'
            | '〕'
            | '〉'
            | '》'
            | '｝'
            | '］'
            | '〟'
            | '’'
            | '”'
            | 'ー'
            | '…'
            | '‥'
            | '・'
            | '々'
            | 'ゝ'
            | 'ゞ'
            | 'ヽ'
            | 'ヾ'
            | 'ぁ'
            | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ァ'
            | 'ィ'
            | 'ゥ'
            | 'ェ'
            | 'ォ'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | ','
            | '.'
            | '!'
            | '?'
            | ';'
            | ':'
            | ')'
            | ']'
            | '}'
    )
}

/// Greedy word wrapper producing lines no wider than `width` cells, including prefixes.
///
/// Break opportunities are whitespace and the boundaries of CJK clusters. Words longer than a
/// line are hard-split at grapheme boundaries. Whitespace at a break is dropped; leading
/// whitespace of the first line is kept when `keep_indent` is set.
pub(crate) struct Wrapper<'p, 's> {
    width: usize,
    first: &'p [Span<'static>],
    first_w: usize,
    cont: &'p [Span<'static>],
    cont_w: usize,
    keep_indent: bool,
    lines: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    cur_w: usize,
    line_no: usize,
    word: Vec<(Style, &'s str)>,
    word_w: usize,
    word_cjk: bool,
    ws: Vec<(Style, &'s str)>,
    ws_w: usize,
}

impl<'p, 's> Wrapper<'p, 's> {
    pub(crate) fn new(width: usize, first: &'p [Span<'static>], cont: &'p [Span<'static>]) -> Self {
        let mut first_w = spans_width(first);
        let mut cont_w = spans_width(cont);
        let (first, cont) = if first_w.max(cont_w) >= width {
            // Prefixes do not fit: drop them rather than overflow.
            first_w = 0;
            cont_w = 0;
            (&[][..], &[][..])
        } else {
            (first, cont)
        };
        Self {
            width: width.max(1),
            first,
            first_w,
            cont,
            cont_w,
            keep_indent: false,
            lines: Vec::new(),
            cur: Vec::new(),
            cur_w: 0,
            line_no: 0,
            word: Vec::new(),
            word_w: 0,
            word_cjk: false,
            ws: Vec::new(),
            ws_w: 0,
        }
    }

    pub(crate) fn keep_indent(mut self, keep: bool) -> Self {
        self.keep_indent = keep;
        self
    }

    fn avail(&self) -> usize {
        let p = if self.line_no == 0 { self.first_w } else { self.cont_w };
        self.width.saturating_sub(p).max(1)
    }

    /// Feeds one styled run. `text` must already be sanitized and contain no newlines.
    pub(crate) fn push(&mut self, style: Style, text: &'s str) {
        if text.is_empty() {
            return;
        }
        if text.is_ascii() {
            self.push_ascii(style, text);
            return;
        }
        // General path: walk grapheme clusters, batching runs of ordinary clusters into slices.
        let mut piece: Option<usize> = None;
        let mut piece_w = 0;
        for (idx, g) in text.grapheme_indices(true) {
            let c = g.chars().next().unwrap_or(' ');
            if c == ' ' || g.chars().all(char::is_whitespace) {
                if let Some(s) = piece.take() {
                    self.add_piece(style, &text[s..idx], piece_w);
                    piece_w = 0;
                }
                self.commit_word();
                let gw = g.cell_width() as usize;
                if gw > 0 && !g.contains(char::is_control) {
                    self.ws.push((style, g));
                    self.ws_w += gw;
                }
                continue;
            }
            let gw = if g.contains(char::is_control) { 0 } else { g.cell_width() as usize };
            if gw == 0 {
                // Buffer::set_stringn drops zero-width clusters; skip them too.
                if let Some(s) = piece.take() {
                    self.add_piece(style, &text[s..idx], piece_w);
                    piece_w = 0;
                }
                continue;
            }
            if is_cjk(c) {
                if let Some(s) = piece.take() {
                    self.add_piece(style, &text[s..idx], piece_w);
                    piece_w = 0;
                }
                if !no_break_before(c) {
                    self.commit_word();
                }
                self.add_piece(style, g, gw);
                self.word_cjk = true;
                continue;
            }
            if self.word_cjk {
                if no_break_before(c) {
                    self.add_piece(style, g, gw);
                    continue;
                }
                self.commit_word();
            }
            if piece.is_none() {
                piece = Some(idx);
            }
            piece_w += gw;
        }
        if let Some(s) = piece {
            self.add_piece(style, &text[s..], piece_w);
        }
    }

    fn push_ascii(&mut self, style: Style, text: &'s str) {
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            if bytes[i] == b' ' {
                while i < bytes.len() && bytes[i] == b' ' {
                    i += 1;
                }
                self.commit_word();
                self.ws.push((style, &text[start..i]));
                self.ws_w += i - start;
            } else {
                while i < bytes.len() && bytes[i] != b' ' {
                    i += 1;
                }
                if self.word_cjk && !no_break_before(bytes[start] as char) {
                    self.commit_word();
                }
                self.add_piece(style, &text[start..i], i - start);
                self.word_cjk = false;
            }
        }
    }

    fn add_piece(&mut self, style: Style, piece: &'s str, w: usize) {
        if !piece.is_empty() {
            self.word.push((style, piece));
            self.word_w += w;
        }
    }

    fn commit_word(&mut self) {
        self.word_cjk = false;
        if self.word.is_empty() {
            return;
        }
        let avail = self.avail();
        if self.cur_w == 0 && self.line_no == 0 && self.keep_indent && self.ws_w > 0 {
            // Leading indentation of the paragraph (clamped so the word keeps one cell).
            let mut budget = avail.saturating_sub(1);
            for (st, t) in std::mem::take(&mut self.ws) {
                for g in t.graphemes(true) {
                    let gw = g.cell_width() as usize;
                    if gw > budget {
                        break;
                    }
                    push_span(&mut self.cur, g, st);
                    self.cur_w += gw;
                    budget -= gw;
                }
            }
            self.ws_w = 0;
        } else if self.cur_w > 0 && self.cur_w + self.ws_w + self.word_w > avail {
            self.flush_line();
            self.ws.clear();
            self.ws_w = 0;
        } else if self.cur_w > 0 {
            for (st, t) in std::mem::take(&mut self.ws) {
                push_span(&mut self.cur, t, st);
            }
            self.cur_w += self.ws_w;
            self.ws_w = 0;
        } else {
            self.ws.clear();
            self.ws_w = 0;
        }
        let word = std::mem::take(&mut self.word);
        if self.cur_w + self.word_w <= self.avail() {
            for (st, t) in &word {
                push_span(&mut self.cur, t, *st);
            }
            self.cur_w += self.word_w;
        } else {
            for (st, t) in &word {
                for g in t.graphemes(true) {
                    if g.contains(char::is_control) {
                        continue;
                    }
                    let gw = g.cell_width() as usize;
                    if gw == 0 {
                        continue;
                    }
                    if self.cur_w + gw > self.avail() && self.cur_w > 0 {
                        self.flush_line();
                    }
                    if gw > self.avail() {
                        continue;
                    }
                    push_span(&mut self.cur, g, *st);
                    self.cur_w += gw;
                }
            }
        }
        self.word = word;
        self.word.clear();
        self.word_w = 0;
    }

    fn flush_line(&mut self) {
        let prefix = if self.line_no == 0 { self.first } else { self.cont };
        let mut spans = Vec::with_capacity(prefix.len() + self.cur.len());
        spans.extend(prefix.iter().cloned());
        spans.append(&mut self.cur);
        self.lines.push(Line::from(spans));
        self.cur_w = 0;
        self.line_no += 1;
    }

    /// Finishes the paragraph. Always yields at least one line (the prefix alone when empty).
    pub(crate) fn finish(mut self) -> Vec<Line<'static>> {
        self.commit_word();
        if self.cur_w > 0 || self.line_no == 0 {
            self.flush_line();
        }
        self.lines
    }

    /// Finishes into an existing vector.
    pub(crate) fn finish_into(self, out: &mut Vec<Line<'static>>) {
        let mut lines = self.finish();
        out.append(&mut lines);
    }
}

/// Wraps plain (non-markdown) text: one paragraph per logical line, indentation preserved,
/// empty lines kept (as the continuation prefix with trailing spaces trimmed).
pub(crate) fn wrap_plain(
    text: &str,
    width: usize,
    style: Style,
    first: &[Span<'static>],
    cont: &[Span<'static>],
    out: &mut Vec<Line<'static>>,
) {
    for (i, raw) in logical_lines(text).enumerate() {
        let clean = sanitize(raw);
        let prefix = if i == 0 { first } else { cont };
        if clean.trim().is_empty() {
            out.push(blank_with_prefix(prefix, width));
            continue;
        }
        let mut w = Wrapper::new(width, prefix, cont).keep_indent(true);
        w.push(style, &clean);
        w.finish_into(out);
    }
}

/// A line holding only `prefix` with trailing whitespace removed (a "blank" line inside a
/// container such as a quote or the user bar).
pub(crate) fn blank_with_prefix(prefix: &[Span<'static>], width: usize) -> Line<'static> {
    if spans_width(prefix) >= width {
        return Line::default();
    }
    let mut spans: Vec<Span<'static>> = prefix.to_vec();
    while let Some(last) = spans.last_mut() {
        let trimmed = last.content.trim_end();
        if trimmed.is_empty() {
            spans.pop();
            continue;
        }
        if trimmed.len() != last.content.len() {
            let t = trimmed.to_owned();
            last.content = Cow::Owned(t);
        }
        break;
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(text: &str, width: usize) -> Vec<String> {
        let mut w = Wrapper::new(width, &[], &[]);
        w.push(Style::default(), text);
        w.finish().iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn wraps_words() {
        assert_eq!(wrap("the quick brown fox jumps", 10), ["the quick", "brown fox", "jumps"]);
        assert_eq!(wrap("", 10), [""]);
        assert_eq!(wrap("   ", 10), [""]);
    }

    #[test]
    fn hard_splits_long_words() {
        assert_eq!(wrap("abcdefghijkl xy", 5), ["abcde", "fghij", "kl xy"]);
    }

    #[test]
    fn wide_chars_never_overflow() {
        for width in 1..12 {
            for line in wrap("日本語のテキストと English words 👍🏽 emoji 🇧🇷 mixed", width) {
                assert!(str_width(&line) <= width, "{line:?} wider than {width}");
            }
        }
    }

    #[test]
    fn cjk_breaks_between_ideographs_and_keeps_punctuation() {
        let lines = wrap("这是一个很长的中文句子。没有空格", 8);
        assert!(lines.iter().all(|l| str_width(l) <= 8));
        assert!(lines.iter().all(|l| !l.starts_with('。')), "{lines:?}");
        assert_eq!(lines.concat(), "这是一个很长的中文句子。没有空格");
    }

    #[test]
    fn sanitize_strips_controls_and_escapes() {
        assert_eq!(sanitize("a\tb"), "a    b");
        assert_eq!(sanitize("\u{1b}[31mred\u{1b}[0m"), "red");
        assert_eq!(sanitize("x\u{1b}]0;title\u{7}y"), "xy");
        assert_eq!(sanitize("bell\u{7}\u{0}"), "bell");
        assert!(matches!(sanitize("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn bidi_controls_are_shown_not_applied() {
        // Overrides, isolates, embeddings, directional marks and the Arabic letter mark.
        for c in ['\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{200E}', '\u{200F}', '\u{061C}'] {
            let text = format!("rm{c}gnp.exe");
            let shown = sanitize(&text);
            assert!(!shown.contains(c), "U+{:04X} survived: {shown:?}", u32::from(c));
            assert!(shown.contains(&format!("\\u{{{:x}}}", u32::from(c))), "{shown:?}");
            let local = sanitize_local(&text);
            assert_eq!(shown, local, "the two sanitizers agree");
        }
        // Idempotent, and plain right-to-left text without controls is left alone.
        let once = sanitize("a\u{202e}b").into_owned();
        assert_eq!(sanitize(&once), once);
        assert!(matches!(sanitize("שלום עולם مرحبا"), Cow::Borrowed(_)));
        // Splitting a string does not change the result (highlighted code spans).
        let (a, b) = ("echo \u{202e}", "txt.exe\u{2066}");
        assert_eq!(format!("{}{}", sanitize_local(a), sanitize_local(b)), sanitize_local(&format!("{a}{b}")));
    }

    #[test]
    fn display_safe_makes_everything_deceptive_visible() {
        let text = "ls\u{1b}[2K\r\u{7}\u{202e}x\u{200b}y\u{feff}\u{2028}";
        let shown = display_safe(text);
        assert!(!shown.chars().any(|c| c.is_control() || is_bidi_control(c) || is_invisible(c)), "{shown:?}");
        for expected in ["\\x1b[2K", "\\x0d", "\\x07", "\\u{202e}", "\\u{200b}", "\\u{feff}", "\\u{2028}"] {
            assert!(shown.contains(expected), "{expected} missing from {shown:?}");
        }
        // Idempotent; newline and tab keep the shape of a multi-line command or a diff.
        assert_eq!(display_safe(&shown), shown);
        assert!(matches!(display_safe("a\n\tb: ça va 日本語 ✓"), Cow::Borrowed(_)));
    }

    #[test]
    fn logical_lines_handle_crlf_and_cr() {
        let v: Vec<_> = logical_lines("a\r\nb\rc\nprogress 10%\rprogress 100%").collect();
        assert_eq!(v, ["a", "c", "progress 100%"]);
    }

    #[test]
    fn truncation_is_width_aware() {
        assert_eq!(truncate("hello world", 8), "hello w…");
        assert_eq!(truncate("日本語テキスト", 5), "日本…");
        assert_eq!(truncate_start("C:\\very\\long\\path.rs", 10), "…g\\path.rs");
        assert_eq!(truncate("ok", 5), "ok");
    }

    #[test]
    fn keeps_indentation_when_asked() {
        let mut w = Wrapper::new(20, &[], &[]).keep_indent(true);
        w.push(Style::default(), "    indented code");
        let l = w.finish();
        assert_eq!(l[0].spans.iter().map(|s| s.content.as_ref()).collect::<String>(), "    indented code");
    }

    #[test]
    fn zero_width_clusters_are_dropped_consistently() {
        let text = "a\u{200d}b c\u{301}d";
        for line in wrap(text, 3) {
            assert!(str_width(&line) <= 3);
        }
    }
}
