//! Incremental Server-Sent-Events parser. Feed arbitrary byte chunks; get complete events out.
//!
//! Lines are split on raw bytes (`\n`, `\r\n`, `\r`), which are ASCII and can never occur inside a
//! multi-byte UTF-8 sequence, so chunks may split lines or code points anywhere. Only complete
//! lines are decoded. The hot path ([`SseParser::feed`]) reuses its buffers and hands out borrowed
//! events, so steady-state parsing does not allocate.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    /// `event:` field, if any.
    pub event: Option<String>,
    /// Joined `data:` lines (joined with '\n').
    pub data: String,
}

/// Borrowed view of a completed event; only valid inside the [`SseParser::feed`] callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SseEventRef<'a> {
    pub event: Option<&'a str>,
    pub data: &'a str,
}

impl SseEventRef<'_> {
    pub fn to_event(&self) -> SseEvent {
        SseEvent { event: self.event.map(str::to_owned), data: self.data.to_owned() }
    }
}

#[derive(Default)]
pub struct SseParser {
    /// Bytes of a line that is not terminated yet.
    line: Vec<u8>,
    data: String,
    has_data: bool,
    event: String,
    has_event: bool,
    /// The previous chunk ended in `\r`; a `\n` at the start of the next one belongs to it.
    skip_lf: bool,
    /// At least one line was processed (a BOM is only stripped from the very first line).
    started: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes a chunk and returns every event it completed. Comment lines (`:` prefix, used for
    /// keep-alives) are dropped. Handles `\n`, `\r\n` and `\r` line endings and chunks that split
    /// lines or UTF-8 sequences anywhere.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let mut out = Vec::new();
        self.feed(chunk, |ev| out.push(ev.to_event()));
        out
    }

    /// Flushes a trailing event when the stream ends without a blank line.
    pub fn finish(&mut self) -> Option<SseEvent> {
        let mut out = None;
        self.finish_with(|ev| out = Some(ev.to_event()));
        out
    }

    /// Allocation-free variant of [`push`](Self::push): calls `on_event` for every completed event
    /// with data borrowed from the parser's internal buffers.
    pub fn feed<F: FnMut(SseEventRef<'_>)>(&mut self, mut chunk: &[u8], mut on_event: F) {
        if self.skip_lf {
            let Some(&first) = chunk.first() else { return };
            self.skip_lf = false;
            if first == b'\n' {
                chunk = &chunk[1..];
            }
        }
        while let Some(pos) = memchr::memchr2(b'\n', b'\r', chunk) {
            let line_part = &chunk[..pos];
            let terminator = chunk[pos];
            let mut rest = &chunk[pos + 1..];
            if terminator == b'\r' {
                match rest.first() {
                    Some(b'\n') => rest = &rest[1..],
                    Some(_) => {}
                    None => self.skip_lf = true,
                }
            }
            if self.line.is_empty() {
                self.process_line(line_part, &mut on_event);
            } else {
                self.line.extend_from_slice(line_part);
                let line = std::mem::take(&mut self.line);
                self.process_line(&line, &mut on_event);
                self.line = line;
                self.line.clear();
            }
            chunk = rest;
        }
        self.line.extend_from_slice(chunk);
    }

    /// Allocation-free variant of [`finish`](Self::finish). Resets the parser for reuse.
    pub fn finish_with<F: FnMut(SseEventRef<'_>)>(&mut self, mut on_event: F) {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.process_line(&line, &mut on_event);
            self.line = line;
            self.line.clear();
        }
        self.dispatch(&mut on_event);
        self.skip_lf = false;
        self.started = false;
    }

    /// Bytes currently buffered (unterminated line + pending event data). Callers use this to
    /// bound memory against a server that never terminates a line or an event.
    pub fn buffered_bytes(&self) -> usize {
        self.line.len() + self.data.len()
    }

    fn process_line<F: FnMut(SseEventRef<'_>)>(&mut self, mut line: &[u8], on_event: &mut F) {
        if !self.started {
            self.started = true;
            if let Some(stripped) = line.strip_prefix(b"\xEF\xBB\xBF") {
                line = stripped;
            }
        }
        if line.is_empty() {
            self.dispatch(on_event);
            return;
        }
        if line[0] == b':' {
            return;
        }
        let (field, value) = match memchr::memchr(b':', line) {
            Some(i) => {
                let v = &line[i + 1..];
                (&line[..i], v.strip_prefix(b" ").unwrap_or(v))
            }
            None => (line, &b""[..]),
        };
        match field {
            b"data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.has_data = true;
                push_utf8(&mut self.data, value);
            }
            b"event" => {
                self.event.clear();
                push_utf8(&mut self.event, value);
                self.has_event = true;
            }
            // `id`, `retry` and unknown fields carry nothing an LLM stream needs.
            _ => {}
        }
    }

    fn dispatch<F: FnMut(SseEventRef<'_>)>(&mut self, on_event: &mut F) {
        if self.has_data {
            let event = (self.has_event && !self.event.is_empty()).then_some(self.event.as_str());
            on_event(SseEventRef { event, data: &self.data });
        }
        self.data.clear();
        self.has_data = false;
        self.event.clear();
        self.has_event = false;
    }
}

fn push_utf8(buf: &mut String, bytes: &[u8]) {
    match std::str::from_utf8(bytes) {
        Ok(s) => buf.push_str(s),
        Err(_) => buf.push_str(&String::from_utf8_lossy(bytes)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/deepseek_flash_tool_call.sse");

    fn parse_all(chunks: &[&[u8]]) -> Vec<SseEvent> {
        let mut p = SseParser::new();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(p.push(c));
        }
        out.extend(p.finish());
        out
    }

    fn ev(data: &str) -> SseEvent {
        SseEvent { event: None, data: data.to_owned() }
    }

    /// Small deterministic PRNG so the "random chunking" test needs no extra dependency.
    struct XorShift(u64);
    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    #[test]
    fn basic_events() {
        let got = parse_all(&[b"data: a\n\ndata: b\n\n"]);
        assert_eq!(got, vec![ev("a"), ev("b")]);
    }

    #[test]
    fn fixture_parses_into_expected_events() {
        let got = parse_all(&[FIXTURE.as_bytes()]);
        assert_eq!(got.len(), 14);
        assert!(got[0].data.starts_with("{\"id\":\"efb3d827"));
        assert_eq!(got.last().unwrap().data, "[DONE]");
        assert!(got.iter().all(|e| e.event.is_none()));
    }

    #[test]
    fn fixture_split_at_every_byte_boundary_is_identical() {
        let bytes = FIXTURE.as_bytes();
        let whole = parse_all(&[bytes]);
        for i in 0..=bytes.len() {
            let (a, b) = bytes.split_at(i);
            assert_eq!(parse_all(&[a, b]), whole, "split at {i}");
        }
    }

    #[test]
    fn fixture_byte_by_byte_is_identical() {
        let bytes = FIXTURE.as_bytes();
        let whole = parse_all(&[bytes]);
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(parse_all(&singles), whole);
    }

    #[test]
    fn fixture_random_chunkings_are_identical() {
        let bytes = FIXTURE.as_bytes();
        let whole = parse_all(&[bytes]);
        let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
        for _ in 0..500 {
            let mut chunks = Vec::new();
            let mut i = 0;
            while i < bytes.len() {
                let n = 1 + (rng.next() % 97) as usize;
                let end = (i + n).min(bytes.len());
                chunks.push(&bytes[i..end]);
                i = end;
            }
            assert_eq!(parse_all(&chunks), whole);
        }
    }

    #[test]
    fn crlf_and_cr_line_endings_are_equivalent() {
        let lf = FIXTURE.to_owned();
        let crlf = lf.replace('\n', "\r\n");
        let cr = lf.replace('\n', "\r");
        let want = parse_all(&[lf.as_bytes()]);
        assert_eq!(parse_all(&[crlf.as_bytes()]), want);
        assert_eq!(parse_all(&[cr.as_bytes()]), want);
        // Every split point of the CRLF version, including between '\r' and '\n'.
        let b = crlf.as_bytes();
        for i in 0..=b.len() {
            let (x, y) = b.split_at(i);
            assert_eq!(parse_all(&[x, y]), want, "crlf split at {i}");
        }
        let b = cr.as_bytes();
        for i in (0..=b.len()).step_by(7) {
            let (x, y) = b.split_at(i);
            assert_eq!(parse_all(&[x, y]), want, "cr split at {i}");
        }
    }

    #[test]
    fn mixed_line_endings() {
        let got = parse_all(&[b"data: a\r\n\r\ndata: b\r\rdata: c\n\r\ndata: d\n\n"]);
        assert_eq!(got, vec![ev("a"), ev("b"), ev("c"), ev("d")]);
    }

    #[test]
    fn comments_and_keepalives_are_ignored() {
        let got = parse_all(&[b": keep-alive\n\n: OPENROUTER PROCESSING\n\ndata: x\n: mid-event comment\n\n"]);
        assert_eq!(got, vec![ev("x")]);
    }

    #[test]
    fn multi_line_data_is_joined_with_newline() {
        let got = parse_all(&[b"data: line1\ndata: line2\ndata:\ndata:  indented\n\n"]);
        assert_eq!(got, vec![ev("line1\nline2\n\n indented")]);
    }

    #[test]
    fn data_without_space_and_field_without_colon() {
        let got = parse_all(&[b"data:nospace\n\ndata\n\n"]);
        assert_eq!(got, vec![ev("nospace"), ev("")]);
    }

    #[test]
    fn event_and_unknown_fields() {
        let got = parse_all(&[b"event: message_start\nid: 7\nretry: 100\nfoo: bar\ndata: {}\n\ndata: plain\n\n"]);
        assert_eq!(got, vec![SseEvent { event: Some("message_start".into()), data: "{}".into() }, ev("plain")]);
    }

    #[test]
    fn event_without_data_is_not_dispatched() {
        let got = parse_all(&[b"event: ping\n\n\n\ndata: real\n\n"]);
        assert_eq!(got, vec![ev("real")]);
    }

    #[test]
    fn utf8_split_across_chunks() {
        let text = "data: {\"content\":\"Hi 👋 你好 é\"}\n\n";
        let bytes = text.as_bytes();
        for i in 0..=bytes.len() {
            let (a, b) = bytes.split_at(i);
            let got = parse_all(&[a, b]);
            assert_eq!(got, vec![ev("{\"content\":\"Hi 👋 你好 é\"}")], "split at {i}");
        }
    }

    #[test]
    fn invalid_utf8_is_replaced_not_fatal() {
        let got = parse_all(&[b"data: a\xFFb\n\n"]);
        assert_eq!(got, vec![ev("a\u{FFFD}b")]);
    }

    #[test]
    fn trailing_event_without_blank_line() {
        let got = parse_all(&[b"data: a\n\ndata: tail"]);
        assert_eq!(got, vec![ev("a"), ev("tail")]);
        let got = parse_all(&[b"data: a\n\ndata: tail\n"]);
        assert_eq!(got, vec![ev("a"), ev("tail")]);
        let got = parse_all(&[b"data: tail\r"]);
        assert_eq!(got, vec![ev("tail")]);
    }

    #[test]
    fn bom_is_stripped_only_at_start() {
        let got = parse_all(&[b"\xEF\xBB\xBFdata: a\n\n"]);
        assert_eq!(got, vec![ev("a")]);
        let got = parse_all(&[b"\xEF\xBB", b"\xBFdata: a\n\n"]);
        assert_eq!(got, vec![ev("a")]);
        let got = parse_all(&[b"data: a\n\n\xEF\xBB\xBFdata: b\n\n"]);
        assert_eq!(got, vec![ev("a")], "a BOM mid-stream makes the field name unknown");
    }

    #[test]
    fn empty_input() {
        assert!(parse_all(&[]).is_empty());
        assert!(parse_all(&[b"", b""]).is_empty());
        assert!(parse_all(&[b"\n\n\n"]).is_empty());
    }

    #[test]
    fn feed_borrows_without_allocating_events() {
        let mut p = SseParser::new();
        let mut seen = Vec::new();
        p.feed(b"data: one\n\ndata: two\n\nda", |e| seen.push(e.data.to_owned()));
        p.feed(b"ta: three\n\n", |e| seen.push(e.data.to_owned()));
        assert_eq!(seen, ["one", "two", "three"]);
        assert_eq!(p.buffered_bytes(), 0);
    }

    #[test]
    fn buffered_bytes_tracks_partial_line() {
        let mut p = SseParser::new();
        p.feed(b"data: 0123456789", |_| {});
        assert_eq!(p.buffered_bytes(), 16);
        p.feed(b"\n", |_| {});
        assert_eq!(p.buffered_bytes(), 10);
    }

    #[test]
    fn parser_is_reusable_after_finish() {
        let mut p = SseParser::new();
        p.feed(b"data: x", |_| {});
        assert_eq!(p.finish(), Some(ev("x")));
        assert_eq!(p.finish(), None);
        assert_eq!(p.push(b"\xEF\xBB\xBFdata: y\n\n"), vec![ev("y")]);
    }

    #[test]
    fn huge_single_event() {
        let payload = "x".repeat(5 * 1024 * 1024);
        let text = format!("data: {payload}\n\n");
        let got = parse_all(&text.as_bytes().chunks(8191).collect::<Vec<_>>());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].data.len(), payload.len());
    }
}
