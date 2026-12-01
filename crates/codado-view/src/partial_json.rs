//! Tolerant extraction of top-level string fields from a JSON object that may be truncated
//! (tool-call arguments while the model is still streaming them).

/// A top-level `"key": "value"` pair. `complete` is false when the value was cut off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Field {
    pub key: String,
    pub value: String,
    pub complete: bool,
}

/// Returns every top-level string-valued field seen so far, in order. Non-string values are
/// skipped. Never fails: parsing stops at the first point where the input ends or breaks.
pub(crate) fn string_fields(input: &str) -> Vec<Field> {
    let mut p = Parser { s: input.as_bytes(), src: input, i: 0 };
    let mut out = Vec::new();
    p.ws();
    if !p.eat(b'{') {
        return out;
    }
    loop {
        p.ws();
        while p.eat(b',') {
            p.ws();
        }
        if p.peek() != Some(b'"') {
            return out;
        }
        let Some((key, true)) = p.string() else { return out };
        p.ws();
        if !p.eat(b':') {
            return out;
        }
        p.ws();
        match p.peek() {
            Some(b'"') => {
                let Some((value, complete)) = p.string() else { return out };
                out.push(Field { key, value, complete });
                if !complete {
                    return out;
                }
            }
            Some(_) => {
                if !p.skip_value() {
                    return out;
                }
            }
            None => return out,
        }
    }
}

/// The value of `key` (possibly partial), if present.
pub(crate) fn field<'a>(fields: &'a [Field], key: &str) -> Option<&'a Field> {
    fields.iter().find(|f| f.key == key)
}

struct Parser<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.i += 1;
        }
    }

    /// Parses a string starting at `"`. Returns the decoded text and whether it was closed.
    fn string(&mut self) -> Option<(String, bool)> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = String::new();
        loop {
            let start = self.i;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' {
                    break;
                }
                self.i += 1;
            }
            out.push_str(&self.src[start..self.i]);
            match self.peek() {
                None => return Some((out, false)),
                Some(b'"') => {
                    self.i += 1;
                    return Some((out, true));
                }
                Some(_) => {
                    self.i += 1;
                    let Some(e) = self.peek() else { return Some((out, false)) };
                    self.i += 1;
                    match e {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'/' => out.push('/'),
                        b'\\' => out.push('\\'),
                        b'"' => out.push('"'),
                        b'u' => match self.unicode_escape() {
                            Some(Some(c)) => out.push(c),
                            Some(None) => out.push('\u{fffd}'),
                            None => return Some((out, false)),
                        },
                        _ => out.push('\u{fffd}'),
                    }
                }
            }
        }
    }

    /// After `\u`: `None` = input ended, `Some(None)` = invalid escape.
    fn unicode_escape(&mut self) -> Option<Option<char>> {
        let hi = self.hex4()?;
        if !(0xD800..0xDC00).contains(&hi) {
            return Some(char::from_u32(hi));
        }
        if self.s.len() < self.i + 2 {
            return None;
        }
        if &self.s[self.i..self.i + 2] != b"\\u" {
            return Some(None);
        }
        self.i += 2;
        let lo = self.hex4()?;
        if !(0xDC00..0xE000).contains(&lo) {
            return Some(None);
        }
        Some(char::from_u32(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)))
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.s.get(self.i..self.i + 4)?;
        let text = std::str::from_utf8(digits).ok()?;
        let v = u32::from_str_radix(text, 16).ok();
        self.i += 4;
        Some(v.unwrap_or(0xFFFD))
    }

    /// Skips a non-string value. Returns false when the input ends inside it.
    fn skip_value(&mut self) -> bool {
        let mut depth = 0usize;
        while let Some(b) = self.peek() {
            match b {
                b'"' => match self.string() {
                    Some((_, true)) => continue,
                    _ => return false,
                },
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    if depth == 0 {
                        return true;
                    }
                    depth -= 1;
                }
                b',' if depth == 0 => return true,
                _ => {}
            }
            self.i += 1;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(input: &str) -> Vec<(String, String, bool)> {
        string_fields(input).into_iter().map(|f| (f.key, f.value, f.complete)).collect()
    }

    #[test]
    fn complete_object() {
        let v = kv(r#"{"path":"src/main.rs","limit":20,"opts":{"a":[1,"x"]},"content":"a\nb \"q\" é"}"#);
        assert_eq!(v, [("path".into(), "src/main.rs".into(), true), ("content".into(), "a\nb \"q\" é".into(), true),]);
    }

    #[test]
    fn truncated_everywhere() {
        let full = r#"{"command": "cargo test -- --nocapture", "content": "line1\nline2 😀 end"}"#;
        for end in 0..=full.len() {
            if !full.is_char_boundary(end) {
                continue;
            }
            let fields = string_fields(&full[..end]);
            for f in &fields {
                assert!(full.contains(&f.key));
            }
        }
        let v = kv(r#"{"command": "cargo te"#);
        assert_eq!(v, [("command".into(), "cargo te".into(), false)]);
        let v = kv(r#"{"content": "x\u00"#);
        assert_eq!(v, [("content".into(), "x".into(), false)]);
        assert_eq!(kv(r#"{"content": "😀 😀"}"#)[0].1, "😀 😀");
    }

    #[test]
    fn garbage_is_empty() {
        assert!(kv("").is_empty());
        assert!(kv("not json").is_empty());
        assert!(kv("[1,2]").is_empty());
        assert!(kv("{ 12: 3 }").is_empty());
    }
}
