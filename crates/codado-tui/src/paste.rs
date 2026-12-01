//! Paste handling: a burst detector for terminals that deliver pastes as rapid key events
//! (Windows consoles never report bracketed paste through crossterm), and classification of
//! pasted text as dropped file paths vs plain text.

use std::time::{Duration, Instant};

/// Two plain chars closer than this belong to the same burst candidate.
pub const CHAR_GAP: Duration = Duration::from_millis(8);
/// Chars in a fast run before it is treated as a paste.
pub const BURST_MIN_CHARS: usize = 3;
/// A burst ends after this much silence.
pub const IDLE_FLUSH: Duration = Duration::from_millis(if cfg!(windows) { 60 } else { 20 });
/// After a burst, Enter inserts a newline instead of sending for this long.
pub const ENTER_GRACE: Duration = Duration::from_millis(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharAction {
    /// Not a paste (yet): insert into the editor normally.
    Insert,
    /// Swallowed into the active burst.
    Buffered,
    /// A burst just began: retract the last `retract` chars from the editor and call
    /// [`PasteBurst::start`] with them followed by the current char.
    Begin { retract: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterAction {
    Submit,
    /// Insert a newline into the editor (just after a burst).
    Newline,
    Buffered,
    Begin { retract: usize },
}

#[derive(Debug, Default)]
pub struct PasteBurst {
    buf: String,
    active: bool,
    last: Option<Instant>,
    /// Chars inserted into the editor during the current fast run.
    run: usize,
    grace_until: Option<Instant>,
}

impl PasteBurst {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn buffered_chars(&self) -> usize {
        self.buf.chars().count()
    }

    fn is_fast(&self, now: Instant) -> bool {
        // A clock that went backwards (mixed time sources) never counts as fast.
        self.last.and_then(|t| now.checked_duration_since(t)).is_some_and(|d| d <= CHAR_GAP)
    }

    pub fn on_char(&mut self, c: char, now: Instant) -> CharAction {
        let fast = self.is_fast(now);
        self.last = Some(now);
        if self.active {
            self.buf.push(c);
            return CharAction::Buffered;
        }
        self.run = if fast { self.run + 1 } else { 1 };
        if self.run >= BURST_MIN_CHARS {
            return CharAction::Begin { retract: self.run - 1 };
        }
        CharAction::Insert
    }

    /// Tabs only matter inside a burst (a pasted tab); otherwise the key keeps its meaning.
    pub fn on_tab(&mut self, now: Instant) -> bool {
        if self.active {
            self.buf.push('\t');
            self.last = Some(now);
            true
        } else {
            false
        }
    }

    pub fn on_enter(&mut self, now: Instant) -> EnterAction {
        let fast = self.is_fast(now);
        self.last = Some(now);
        if self.active {
            self.buf.push('\n');
            return EnterAction::Buffered;
        }
        if fast && self.run >= 1 {
            return EnterAction::Begin { retract: self.run };
        }
        if self.grace_until.is_some_and(|t| now < t) {
            return EnterAction::Newline;
        }
        EnterAction::Submit
    }

    pub fn start(&mut self, text: String) {
        self.active = true;
        self.buf = text;
        self.run = 0;
    }

    /// Any other key breaks a fast run (and flushes an active burst, returned).
    pub fn on_other_key(&mut self, now: Instant) -> Option<String> {
        self.run = 0;
        self.last = None;
        self.take(now)
    }

    fn take(&mut self, now: Instant) -> Option<String> {
        if !self.active {
            return None;
        }
        self.active = false;
        self.run = 0;
        self.grace_until = Some(now + ENTER_GRACE);
        Some(std::mem::take(&mut self.buf))
    }

    /// Flushes an active burst after `IDLE_FLUSH` of silence.
    pub fn tick(&mut self, now: Instant) -> Option<String> {
        match self.last {
            Some(t) if self.active && now.saturating_duration_since(t) > IDLE_FLUSH => self.take(now),
            _ => None,
        }
    }

    /// True while a timer is pending (the runtime keeps ticking).
    pub fn wants_tick(&self, now: Instant) -> bool {
        self.active || self.grace_until.is_some_and(|t| now < t)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteKind {
    /// One or more absolute file paths (drag-and-drop, "Copy as path").
    Paths(Vec<String>),
    Text,
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `file:///C:/x%20y.png` → `C:/x y.png`, `file:///home/u/a` → `/home/u/a`.
fn from_file_url(s: &str) -> Option<String> {
    let rest = s.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    let b = decoded.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        Some(decoded[1..].to_owned())
    } else {
        Some(decoded)
    }
}

/// True for strings shaped like an absolute path (no I/O).
pub fn looks_like_abs_path(s: &str) -> bool {
    if s.is_empty() || s.len() > 4096 || s.contains(['<', '>', '|', '"', '*', '?', '\n', '\r', '\0']) {
        return false;
    }
    let b = s.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    let unc = s.starts_with("\\\\") && s.len() > 2 && !s[2..].starts_with('\\');
    let unix = s.starts_with('/') && s.len() > 1 && s[1..].contains('/') && !s.starts_with("//");
    let home = s.starts_with("~/") || s.starts_with("~\\");
    drive || unc || unix || home
}

fn normalize_candidate(tok: &str) -> Option<String> {
    let tok = tok.trim();
    if tok.starts_with("file://") {
        let p = from_file_url(tok)?;
        return looks_like_abs_path(&p).then_some(p);
    }
    looks_like_abs_path(tok).then(|| tok.to_owned())
}

/// Splits on whitespace, honoring `"…"` and `'…'` quoting (Windows Terminal quotes dropped
/// paths only when they contain spaces).
fn tokenize(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = line.chars().peekable();
    while let Some(&c) = it.peek() {
        if c.is_whitespace() {
            it.next();
            continue;
        }
        let mut tok = String::new();
        if c == '"' || c == '\'' {
            it.next();
            for ch in it.by_ref() {
                if ch == c {
                    break;
                }
                tok.push(ch);
            }
        } else {
            while let Some(&ch) = it.peek() {
                if ch.is_whitespace() {
                    break;
                }
                tok.push(ch);
                it.next();
            }
        }
        out.push(tok);
    }
    out
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    for q in ['"', '\''] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return &s[1..s.len() - 1];
        }
    }
    s
}

/// Decides whether pasted text is a set of dropped file paths. Pure: existence is checked by
/// the runtime, which falls back to inserting the text.
pub fn classify_paste(text: &str) -> PasteKind {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if text.is_empty() || text.len() > 16 * 1024 {
        return PasteKind::Text;
    }
    let mut paths = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let toks = tokenize(line);
        let all: Option<Vec<String>> = toks.iter().map(|t| normalize_candidate(t)).collect();
        match all {
            Some(v) if !v.is_empty() && v.len() > 1 => paths.extend(v),
            _ => match normalize_candidate(unquote(line)) {
                Some(p) => paths.push(p),
                None => return PasteKind::Text,
            },
        }
    }
    if paths.is_empty() { PasteKind::Text } else { PasteKind::Paths(paths) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn slow_typing_is_not_a_burst() {
        let t0 = Instant::now();
        let mut b = PasteBurst::default();
        for (i, c) in "hello".chars().enumerate() {
            assert_eq!(b.on_char(c, t0 + ms(60 * i as u64)), CharAction::Insert);
        }
        assert_eq!(b.on_enter(t0 + ms(400)), EnterAction::Submit);
    }

    #[test]
    fn fast_run_begins_burst_and_flushes_on_idle() {
        let t0 = Instant::now();
        let mut b = PasteBurst::default();
        assert_eq!(b.on_char('a', t0), CharAction::Insert);
        assert_eq!(b.on_char('b', t0 + ms(1)), CharAction::Insert);
        assert_eq!(b.on_char('c', t0 + ms(2)), CharAction::Begin { retract: 2 });
        b.start("abc".into());
        assert_eq!(b.on_enter(t0 + ms(3)), EnterAction::Buffered);
        assert_eq!(b.on_char('d', t0 + ms(4)), CharAction::Buffered);
        assert!(b.tick(t0 + ms(10)).is_none());
        let flushed = b.tick(t0 + ms(4) + IDLE_FLUSH + ms(1)).unwrap();
        assert_eq!(flushed, "abc\nd");
        assert!(!b.is_active());
        // Right after the burst, Enter is a newline; later it submits again.
        let after = t0 + ms(4) + IDLE_FLUSH + ms(2);
        assert_eq!(b.on_enter(after), EnterAction::Newline);
        assert_eq!(b.on_enter(after + ENTER_GRACE + ms(1)), EnterAction::Submit);
    }

    #[test]
    fn enter_right_after_fast_chars_begins_burst() {
        let t0 = Instant::now();
        let mut b = PasteBurst::default();
        b.on_char('x', t0);
        assert_eq!(b.on_enter(t0 + ms(1)), EnterAction::Begin { retract: 1 });
    }

    #[test]
    fn other_keys_flush() {
        let t0 = Instant::now();
        let mut b = PasteBurst::default();
        b.start("abc".into());
        assert_eq!(b.on_other_key(t0).as_deref(), Some("abc"));
        assert!(b.on_other_key(t0).is_none());
    }

    #[test]
    fn tabs_only_buffer_inside_bursts() {
        let t0 = Instant::now();
        let mut b = PasteBurst::default();
        assert!(!b.on_tab(t0));
        b.start("a".into());
        assert!(b.on_tab(t0));
        assert_eq!(b.on_other_key(t0).unwrap(), "a\t");
    }

    #[test]
    fn classify_windows_paths() {
        assert_eq!(classify_paste(r"C:\Users\me\shot.png"), PasteKind::Paths(vec![r"C:\Users\me\shot.png".into()]));
        assert_eq!(
            classify_paste(r#""C:\My Pictures\a b.png""#),
            PasteKind::Paths(vec![r"C:\My Pictures\a b.png".into()])
        );
        // Explorer Ctrl+C then paste in WT: unquoted, spaces included.
        assert_eq!(
            classify_paste(r"C:\My Projects\notes file.txt"),
            PasteKind::Paths(vec![r"C:\My Projects\notes file.txt".into()])
        );
        assert_eq!(
            classify_paste(r#"C:\a.png "C:\my pics\b.png""#),
            PasteKind::Paths(vec![r"C:\a.png".into(), r"C:\my pics\b.png".into()])
        );
        assert_eq!(classify_paste(r"\\server\share\x.log"), PasteKind::Paths(vec![r"\\server\share\x.log".into()]));
    }

    #[test]
    fn classify_unix_and_urls() {
        assert_eq!(classify_paste("/home/u/a.png\n"), PasteKind::Paths(vec!["/home/u/a.png".into()]));
        assert_eq!(classify_paste("file:///C:/x%20y.png"), PasteKind::Paths(vec!["C:/x y.png".into()]));
        assert_eq!(classify_paste("file:///tmp/a%2Bb/c.txt"), PasteKind::Paths(vec!["/tmp/a+b/c.txt".into()]));
        assert_eq!(classify_paste("~/notes/todo.md"), PasteKind::Paths(vec!["~/notes/todo.md".into()]));
    }

    #[test]
    fn classify_plain_text() {
        assert_eq!(classify_paste("hello world"), PasteKind::Text);
        assert_eq!(classify_paste("/help"), PasteKind::Text);
        assert_eq!(classify_paste("fix C:\\a.png please"), PasteKind::Text);
        assert_eq!(classify_paste("src/main.rs"), PasteKind::Text);
        assert_eq!(classify_paste("C:\\a.png\nnot a path"), PasteKind::Text);
        assert_eq!(classify_paste(""), PasteKind::Text);
        assert_eq!(classify_paste("C:\\x<y>.txt"), PasteKind::Text);
    }

    #[test]
    fn classify_copy_as_path_multi_line() {
        let t = "\"C:\\a.txt\"\r\n\"C:\\b c.txt\"\r\n";
        assert_eq!(classify_paste(t), PasteKind::Paths(vec!["C:\\a.txt".into(), "C:\\b c.txt".into()]));
    }

    #[test]
    fn percent_decoding_edges() {
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%C3%A9"), "é");
    }
}
