//! Text plumbing for process output: an incremental ANSI-escape stripper, an incremental UTF-8
//! decoder, terminal-like carriage-return handling, Windows-1252 conversion, and head/tail
//! truncation helpers.

/// Windows-1252 code points for bytes 0x80..=0x9F (the rest of 0x80..=0xFF matches Latin-1). The
/// five bytes Windows-1252 leaves undefined map to the C1 control of the same value, as Windows
/// itself does, so every byte has exactly one character and the mapping can be reversed.
const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D,
    0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A,
    0x0153, 0x9D, 0x017E, 0x0178,
];

/// The Windows-1252 character of byte `b`.
pub(crate) fn cp1252_char(b: u8) -> char {
    match b {
        0x80..=0x9F => char::from_u32(u32::from(CP1252_HIGH[usize::from(b - 0x80)])).unwrap_or(char::REPLACEMENT_CHARACTER),
        _ => char::from(b),
    }
}

/// The Windows-1252 byte of `c`, if that encoding has it. Exact inverse of [`cp1252_char`].
pub(crate) fn cp1252_byte(c: char) -> Option<u8> {
    let cp = u32::from(c);
    if cp < 0x80 || (0xA0..=0xFF).contains(&cp) {
        return u8::try_from(cp).ok();
    }
    CP1252_HIGH.iter().position(|&h| u32::from(h) == cp).and_then(|i| u8::try_from(0x80 + i).ok())
}

/// Decodes UTF-8 where it is valid; every other byte becomes its Windows-1252 character, so no byte
/// is lost and none turns into U+FFFD. `on_invalid(offset, len)` is called for each such character
/// with its byte offset and UTF-8 length in the returned string.
pub(crate) fn decode_utf8_lenient(bytes: &[u8], mut on_invalid: impl FnMut(usize, usize)) -> String {
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 16);
    let mut data = bytes;
    loop {
        match std::str::from_utf8(data) {
            Ok(s) => {
                out.push_str(s);
                return out;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                out.push_str(std::str::from_utf8(&data[..valid]).unwrap_or_default());
                let bad = e.error_len().unwrap_or(data.len() - valid);
                for &b in &data[valid..valid + bad] {
                    let c = cp1252_char(b);
                    on_invalid(out.len(), c.len_utf8());
                    out.push(c);
                }
                data = &data[valid + bad..];
            }
        }
    }
}

/// Streaming ANSI/VT escape remover. Keeps `\n`, `\r`, `\t` and backspace; drops other C0
/// controls, CSI/OSC/DCS/SOS/PM/APC sequences and two/three-byte escapes. State survives chunk
/// boundaries.
///
/// A string sequence (OSC/DCS/...) that reaches a line break before its terminator was not a real
/// sequence (a stray escape byte from `cat` of a file, a truncated log): what it swallowed is given
/// back, so output is never silently lost.
#[derive(Default)]
pub(crate) struct AnsiStripper {
    state: AnsiState,
    seq_len: usize,
    /// Bytes of the current string sequence (introducer included), given back if it turns out not
    /// to be one.
    payload: Vec<u8>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum AnsiState {
    #[default]
    Ground,
    Esc,
    EscIntermediate,
    Csi,
    /// OSC / DCS / SOS / PM / APC payload, terminated by BEL (OSC only) or ST (`ESC \`).
    Str,
    StrEsc,
}

const MAX_CSI: usize = 64;
const MAX_STR: usize = 16 * 1024;

/// Whether `b` is a control character the stripper passes through.
fn is_kept_control(b: u8) -> bool {
    matches!(b, b'\n' | b'\r' | b'\t' | 0x08)
}

impl AnsiStripper {
    pub(crate) fn push(&mut self, input: &[u8], out: &mut Vec<u8>) {
        out.reserve(input.len());
        for &b in input {
            self.step(b, out);
        }
    }

    fn step(&mut self, b: u8, out: &mut Vec<u8>) {
        match self.state {
            AnsiState::Ground => match b {
                0x1B => {
                    self.state = AnsiState::Esc;
                    self.seq_len = 0;
                }
                _ if is_kept_control(b) => out.push(b),
                0x00..=0x1F | 0x7F => {}
                _ => out.push(b),
            },
            AnsiState::Esc => match b {
                b'[' => self.state = AnsiState::Csi,
                b']' | b'P' | b'X' | b'^' | b'_' => {
                    self.state = AnsiState::Str;
                    self.payload.clear();
                    self.payload.push(b);
                }
                0x20..=0x2F => self.state = AnsiState::EscIntermediate,
                0x1B => {}
                // A line break or tab aborts the escape and is still printed, as a terminal does.
                _ if is_kept_control(b) => {
                    self.state = AnsiState::Ground;
                    out.push(b);
                }
                _ => self.state = AnsiState::Ground,
            },
            AnsiState::EscIntermediate => match b {
                0x20..=0x2F => {}
                _ if is_kept_control(b) => {
                    self.state = AnsiState::Ground;
                    out.push(b);
                }
                _ => self.state = AnsiState::Ground,
            },
            AnsiState::Csi => {
                self.seq_len += 1;
                match b {
                    0x40..=0x7E => self.state = AnsiState::Ground,
                    0x1B => {
                        self.state = AnsiState::Esc;
                        self.seq_len = 0;
                    }
                    0x20..=0x3F if self.seq_len < MAX_CSI => {}
                    _ if is_kept_control(b) => {
                        self.state = AnsiState::Ground;
                        out.push(b);
                    }
                    _ => self.state = AnsiState::Ground,
                }
            }
            AnsiState::Str => {
                self.seq_len += 1;
                match b {
                    0x07 => self.end_string(),
                    0x1B => self.state = AnsiState::StrEsc,
                    // CAN / SUB cancel the sequence.
                    0x18 | 0x1A => self.end_string(),
                    // Real string payloads never span lines: this was a stray introducer, so give
                    // back what it swallowed and print the line break.
                    b'\n' | b'\r' => {
                        out.extend(self.payload.iter().copied().filter(|&c| (c >= 0x20 && c != 0x7F) || is_kept_control(c)));
                        self.end_string();
                        out.push(b);
                    }
                    _ if self.seq_len > MAX_STR => self.end_string(),
                    _ => self.payload.push(b),
                }
            }
            AnsiState::StrEsc => {
                if b == b'\\' {
                    self.end_string();
                } else {
                    // ESC ends the string and starts a new escape sequence, as in a terminal.
                    self.end_string();
                    self.state = AnsiState::Esc;
                    self.seq_len = 0;
                    self.step(b, out);
                }
            }
        }
    }

    fn end_string(&mut self) {
        self.state = AnsiState::Ground;
        self.payload.clear();
    }
}

/// Incremental UTF-8 decoder: carries incomplete sequences across chunks. Bytes that are not
/// valid UTF-8 (output of native programs writing in the ANSI code page, for example) become their
/// Windows-1252 characters instead of U+FFFD, so the text stays readable.
#[derive(Default)]
pub(crate) struct Utf8Decoder {
    carry: Vec<u8>,
}

impl Utf8Decoder {
    pub(crate) fn push(&mut self, input: &[u8], out: &mut String) {
        let owned;
        let mut data: &[u8] = if self.carry.is_empty() {
            input
        } else {
            self.carry.extend_from_slice(input);
            owned = std::mem::take(&mut self.carry);
            &owned
        };
        loop {
            match std::str::from_utf8(data) {
                Ok(s) => {
                    out.push_str(s);
                    return;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    // from_utf8 guarantees data[..valid] is valid UTF-8.
                    out.push_str(std::str::from_utf8(&data[..valid]).unwrap_or_default());
                    match e.error_len() {
                        None => {
                            self.carry = data[valid..].to_vec();
                            return;
                        }
                        Some(len) => {
                            out.extend(data[valid..valid + len].iter().copied().map(cp1252_char));
                            data = &data[valid + len..];
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn finish(&mut self, out: &mut String) {
        if !self.carry.is_empty() {
            out.extend(self.carry.iter().copied().map(cp1252_char));
            self.carry.clear();
        }
    }
}

/// Text produced from one chunk of process output.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanChunk {
    /// Low-latency text for the live UI view (CR/CRLF become `\n`).
    pub ui: String,
    /// Completed lines for the model, with terminal carriage-return semantics applied
    /// (a progress bar redrawn with `\r` keeps only its final state).
    pub model: String,
}

impl CleanChunk {
    pub(crate) fn is_empty(&self) -> bool {
        self.ui.is_empty() && self.model.is_empty()
    }
}

/// A partial line longer than this is committed without waiting for its newline.
const MAX_PENDING_LINE: usize = 256 * 1024;

/// Per-stream cleaner: raw bytes → ANSI-stripped, UTF-8 decoded, CR-normalized text.
#[derive(Default)]
pub(crate) struct StreamCleaner {
    ansi: AnsiStripper,
    utf8: Utf8Decoder,
    stripped: Vec<u8>,
    decoded: String,
    ui_pending_cr: bool,
    line: String,
    pending_cr: bool,
}

impl StreamCleaner {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> CleanChunk {
        self.stripped.clear();
        self.ansi.push(bytes, &mut self.stripped);
        self.decoded.clear();
        let stripped = std::mem::take(&mut self.stripped);
        self.utf8.push(&stripped, &mut self.decoded);
        self.stripped = stripped;
        let decoded = std::mem::take(&mut self.decoded);
        let chunk = self.process(&decoded);
        self.decoded = decoded;
        chunk
    }

    pub(crate) fn finish(&mut self) -> CleanChunk {
        let mut rest = String::new();
        self.utf8.finish(&mut rest);
        let mut chunk = self.process(&rest);
        if self.ui_pending_cr {
            self.ui_pending_cr = false;
        }
        // A trailing `\r` leaves the line visible on a terminal, so keep it.
        self.pending_cr = false;
        if !self.line.is_empty() {
            chunk.model.push_str(&self.line);
            self.line.clear();
        }
        chunk
    }

    /// A run of carriage returns counts as one: `\r\r\n` (Python printing CRLF text on Windows,
    /// C programs writing "\r\n" in text mode) is a plain line break, as on a terminal.
    fn process(&mut self, text: &str) -> CleanChunk {
        let mut ui = String::with_capacity(text.len());
        let mut model = String::new();
        for c in text.chars() {
            if self.ui_pending_cr {
                if c != '\r' {
                    self.ui_pending_cr = false;
                    ui.push('\n');
                    if c != '\n' && c != '\u{8}' {
                        ui.push(c);
                    }
                }
            } else {
                match c {
                    '\r' => self.ui_pending_cr = true,
                    '\u{8}' => {}
                    _ => ui.push(c),
                }
            }

            if self.pending_cr {
                match c {
                    '\r' => continue,
                    '\n' => {
                        self.pending_cr = false;
                        model.push_str(&self.line);
                        model.push('\n');
                        self.line.clear();
                        continue;
                    }
                    _ => {
                        // Text after a bare CR overwrites the line, like a redrawn progress bar.
                        self.pending_cr = false;
                        self.line.clear();
                    }
                }
            }
            match c {
                '\r' => self.pending_cr = true,
                '\n' => {
                    model.push_str(&self.line);
                    model.push('\n');
                    self.line.clear();
                }
                '\u{8}' => {
                    self.line.pop();
                }
                _ => {
                    self.line.push(c);
                    if self.line.len() >= MAX_PENDING_LINE {
                        model.push_str(&self.line);
                        self.line.clear();
                    }
                }
            }
        }
        CleanChunk { ui, model }
    }
}

/// Byte index of the char boundary after the first `n` chars of `s` (or `s.len()`).
pub(crate) fn char_boundary(s: &str, n: usize) -> usize {
    s.char_indices().nth(n).map_or(s.len(), |(i, _)| i)
}

/// First `max_chars` chars of `s`, cut back to the last newline when one is reasonably close.
pub(crate) fn head_chars(s: &str, max_chars: usize) -> &str {
    let end = char_boundary(s, max_chars);
    if end >= s.len() {
        return s;
    }
    let cut = &s[..end];
    match cut.rfind('\n') {
        Some(i) if i + 1 >= cut.len() * 3 / 4 => &cut[..i + 1],
        _ => cut,
    }
}

/// Last `max_chars` chars of `s`, starting after a newline when one is reasonably close.
pub(crate) fn tail_chars(s: &str, max_chars: usize) -> &str {
    let total = s.chars().count();
    if total <= max_chars {
        return s;
    }
    let start = char_boundary(s, total - max_chars);
    let cut = &s[start..];
    match cut.find('\n') {
        Some(i) if i < cut.len() / 4 => &cut[i + 1..],
        _ => cut,
    }
}

/// Fits `text` into `max_chars` by keeping its head and tail around an omission marker.
/// Returns the text unchanged when it fits.
pub(crate) fn truncate_middle(text: &str, max_chars: usize, note: &str) -> (String, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text.to_owned(), false);
    }
    let budget = max_chars.saturating_sub(marker_reserve(note)).max(max_chars / 2);
    let head_budget = budget / 5;
    let head = head_chars(text, head_budget);
    let tail = tail_chars(text, budget - head.chars().count().min(budget));
    let omitted_chars = total - head.chars().count() - tail.chars().count();
    let omitted_lines = count_newlines(&text[head.len()..text.len() - tail.len()]);
    let mut out = String::with_capacity(head.len() + tail.len() + 160);
    out.push_str(head);
    if !out.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!(
        "[... {omitted_chars} chars ({omitted_lines} lines) omitted{}{note} ...]\n",
        if note.is_empty() { "" } else { "; " }
    ));
    out.push_str(tail);
    (out, true)
}

/// Characters to set aside for an omission marker carrying `note`.
pub(crate) fn marker_reserve(note: &str) -> usize {
    80 + note.chars().count()
}

pub(crate) fn count_newlines(s: &str) -> usize {
    memchr::memchr_iter(b'\n', s.as_bytes()).count()
}

/// Cuts a single line to `max_chars` chars with a marker naming the full length.
pub(crate) fn cut_line(line: &str, max_chars: usize) -> std::borrow::Cow<'_, str> {
    let end = char_boundary(line, max_chars);
    if end >= line.len() {
        return std::borrow::Cow::Borrowed(line);
    }
    let total = line.chars().count();
    std::borrow::Cow::Owned(format!("{}... [line truncated, {total} chars total]", &line[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip_all(input: &[u8]) -> String {
        let mut s = AnsiStripper::default();
        let mut out = Vec::new();
        s.push(input, &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn strips_common_sequences() {
        assert_eq!(strip_all(b"\x1b[32mgreen\x1b[0m plain"), "green plain");
        assert_eq!(strip_all(b"\x1b]0;title\x07after"), "after");
        assert_eq!(strip_all(b"\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\"), "link");
        assert_eq!(strip_all(b"\x1b(Bx\x1b=y\x1b>z"), "xyz");
        assert_eq!(strip_all(b"a\tb\r\nc\x07\x00d"), "a\tb\r\ncd");
        assert_eq!(strip_all("ção 日本\x1b[1m語\x1b[m 🎉".as_bytes()), "ção 日本語 🎉");
        assert_eq!(strip_all(b"\x1b[?25l\x1b[2K\x1b[1G50%"), "50%");
    }

    #[test]
    fn stripper_survives_chunk_splits() {
        let input = "\x1b[38;5;196mred\x1b[0m ção\x1b]0;t\x07!".as_bytes();
        for split in 0..input.len() {
            let mut s = AnsiStripper::default();
            let mut out = Vec::new();
            s.push(&input[..split], &mut out);
            s.push(&input[split..], &mut out);
            assert_eq!(String::from_utf8(out).unwrap(), "red ção!", "split at {split}");
        }
    }

    #[test]
    fn utf8_decoder_carries_partial_sequences() {
        let text = "aç日🎉z";
        let bytes = text.as_bytes();
        for split in 0..bytes.len() {
            let mut d = Utf8Decoder::default();
            let mut out = String::new();
            d.push(&bytes[..split], &mut out);
            d.push(&bytes[split..], &mut out);
            d.finish(&mut out);
            assert_eq!(out, text);
        }
        // Invalid bytes keep their Windows-1252 meaning instead of becoming U+FFFD.
        let mut d = Utf8Decoder::default();
        let mut out = String::new();
        d.push(&[b'a', 0xFF, b'b', 0xE6], &mut out);
        d.finish(&mut out);
        assert_eq!(out, "a\u{FF}b\u{E6}");
        let mut d = Utf8Decoder::default();
        let mut out = String::new();
        d.push(b"a\xe7\xe3o \x93q\x94", &mut out);
        d.finish(&mut out);
        assert_eq!(out, "ação \u{201C}q\u{201D}");
    }

    #[test]
    fn cp1252_is_a_bijection() {
        for b in 0..=255u8 {
            let c = cp1252_char(b);
            assert_ne!(c, char::REPLACEMENT_CHARACTER, "byte {b:#x}");
            assert_eq!(cp1252_byte(c), Some(b), "byte {b:#x} -> {c:?}");
        }
        assert_eq!(cp1252_char(0x80), '€');
        assert_eq!(cp1252_byte('日'), None);
        assert_eq!(cp1252_byte('\u{80}'), None, "U+0080 is not a Windows-1252 character");
    }

    #[test]
    fn lenient_utf8_keeps_every_byte() {
        let mut marks = Vec::new();
        let s = decode_utf8_lenient(b"\xc3\xa7a\xe9\xe3", |at, len| marks.push((at, len)));
        assert_eq!(s, "çaéã");
        assert_eq!(marks, vec![(3, 2), (5, 2)]);
        assert_eq!(decode_utf8_lenient(b"plain", |_, _| panic!()), "plain");
    }

    #[test]
    fn cr_runs_before_lf_are_one_line_break() {
        let mut c = StreamCleaner::default();
        let a = c.push(b"first line\r\r\nsecond\r\r\r\nthird\r");
        let b = c.push(b"\r\nend\r\r");
        let end = c.finish();
        assert_eq!(format!("{}{}{}", a.model, b.model, end.model), "first line\nsecond\nthird\nend");
        assert_eq!(format!("{}{}{}", a.ui, b.ui, end.ui), "first line\nsecond\nthird\nend");
        // A bare CR followed by text still overwrites, even after a run of CRs.
        let mut c = StreamCleaner::default();
        let a = c.push(b"10%\r\r20%\n");
        assert_eq!(a.model, "20%\n");
    }

    #[test]
    fn stray_string_introducer_gives_back_its_line() {
        assert_eq!(
            strip_all(b"before\n\x1b]not a real sequence\nline two\nline three\n"),
            "before\n]not a real sequence\nline two\nline three\n"
        );
        assert_eq!(strip_all(b"a\x1bPdcs junk\r\nb"), "aPdcs junk\r\nb");
        // ESC inside a string ends it and starts a new sequence (here a color).
        assert_eq!(strip_all(b"\x1b]0;title\x1b[31mred\x1b[0m"), "red");
        // CAN cancels a string; the rest of the line is printed again.
        assert_eq!(strip_all(b"\x1b]0;t\x18after\n"), "after\n");
        // Line breaks that abort other sequences are still printed.
        assert_eq!(strip_all(b"x\x1b\ny\x1b[\nz"), "x\ny\nz");
        // Real terminated sequences are still removed whole, even across chunks.
        let input = b"\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\\n";
        for split in 0..input.len() {
            let mut s = AnsiStripper::default();
            let mut out = Vec::new();
            s.push(&input[..split], &mut out);
            s.push(&input[split..], &mut out);
            assert_eq!(out, b"link\n", "split at {split}");
        }
    }

    #[test]
    fn carriage_returns_collapse_progress() {
        let mut c = StreamCleaner::default();
        let a = c.push(b"10%\r20%\r");
        let b = c.push(b"100%\r\ndone\r\nlast");
        let end = c.finish();
        let model = format!("{}{}{}", a.model, b.model, end.model);
        assert_eq!(model, "100%\ndone\nlast");
        let ui = format!("{}{}{}", a.ui, b.ui, end.ui);
        assert_eq!(ui, "10%\n20%\n100%\ndone\nlast");
    }

    #[test]
    fn crlf_split_across_chunks() {
        let mut c = StreamCleaner::default();
        let a = c.push(b"line1\r");
        let b = c.push(b"\nline2\n");
        assert_eq!(format!("{}{}", a.model, b.model), "line1\nline2\n");
        assert_eq!(format!("{}{}", a.ui, b.ui), "line1\nline2\n");
    }

    #[test]
    fn backspace_and_trailing_cr() {
        let mut c = StreamCleaner::default();
        let a = c.push(b"abc\x08d\n");
        assert_eq!(a.model, "abd\n");
        let b = c.push(b"keep\r");
        let end = c.finish();
        assert_eq!(format!("{}{}", b.model, end.model), "keep");
    }

    #[test]
    fn middle_truncation_keeps_head_and_tail() {
        let text: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        let (out, truncated) = truncate_middle(&text, 2000, "full output: x.log");
        assert!(truncated);
        assert!(out.chars().count() <= 2000, "{}", out.chars().count());
        assert!(out.starts_with("line 0\n"));
        assert!(out.ends_with("line 4999\n"));
        assert!(out.contains("lines) omitted; full output: x.log ...]"));
        let (same, t) = truncate_middle("short", 100, "");
        assert_eq!((same.as_str(), t), ("short", false));
    }

    #[test]
    fn line_cut_counts_chars() {
        assert_eq!(cut_line("short", 10), "short");
        let long = "é".repeat(30);
        let cut = cut_line(&long, 10);
        assert!(cut.starts_with(&"é".repeat(10)));
        assert!(cut.ends_with("[line truncated, 30 chars total]"));
    }
}
