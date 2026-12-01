//! Text detection for attachments. Text attachments are stored as UTF-8, so the daemon (which
//! inlines them for the model), the TUI and the HTTP API can all read them the same way.
//!
//! Files that already are valid UTF-8 are kept byte for byte. The encodings Windows tools
//! commonly write are transcoded at ingest:
//! - UTF-16 with a BOM (Windows PowerShell 5.1 `>` redirection, Notepad "Unicode"), and
//!   BOM-less UTF-16 of mostly Latin text;
//! - legacy 8-bit text such as Notepad "ANSI" files or Excel CSV exports, read as
//!   Windows-1252 (with any valid UTF-8 sequences in between decoded as UTF-8). This also
//!   covers a file whose first 8 KiB are ASCII and whose accented characters come later.

use std::borrow::Cow;

/// How much of a file decides text vs binary for UTF-8 and UTF-16. The legacy 8-bit check
/// reads the whole file, because it needs stronger evidence.
pub(crate) const TEXT_SNIFF_LEN: usize = 8 * 1024;

/// Windows-1252 fallback characters may make up at most this share (in percent) of a legacy
/// text file. More means the bytes are not Western text.
const MAX_LEGACY_PERCENT: usize = 30;

/// The bytes to store for a text attachment, always valid UTF-8, or `None` when `bytes` are not
/// text. Valid UTF-8 comes back borrowed and unchanged; UTF-16 and legacy Windows-1252 text
/// come back transcoded.
pub(crate) fn text_as_utf8(bytes: &[u8]) -> Option<Cow<'_, [u8]>> {
    if let Some(big_endian) = utf16_bom(bytes)
        && let Some(text) = utf16_text(&bytes[2..], big_endian)
    {
        return Some(Cow::Owned(text.into_bytes()));
    }
    if looks_like_utf8(bytes) {
        if std::str::from_utf8(bytes).is_ok() {
            return Some(Cow::Borrowed(bytes));
        }
        // The sniff window says UTF-8 text, but later bytes are not UTF-8: typically a
        // Windows-1252 file whose first 8 KiB happen to be ASCII. Decode those bytes too, so
        // what is stored is valid UTF-8.
        let (text, _) = decode_mixed(bytes, false)?;
        return Some(Cow::Owned(text.into_bytes()));
    }
    if let Some(big_endian) = utf16_without_bom(bytes)
        && let Some(text) = utf16_text(bytes, big_endian)
    {
        return Some(Cow::Owned(text.into_bytes()));
    }
    windows_1252_text(bytes).map(|text| Cow::Owned(text.into_bytes()))
}

/// Valid UTF-8 without NUL in the first 8 KiB. A multi-byte character cut by the 8 KiB window
/// does not count against the file.
fn looks_like_utf8(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(TEXT_SNIFF_LEN)];
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none() && head.len() < bytes.len(),
    }
}

/// Characters that do not occur in text files: NUL and the other C0 controls (except tab, line
/// breaks, form feed and ESC, which colored logs use), DEL, the C1 controls, and U+FFFE (a
/// byte-swapped BOM, i.e. the wrong byte order).
fn is_binary_char(c: char) -> bool {
    matches!(
        c,
        '\0'..='\x08' | '\x0B' | '\x0E'..='\x1A' | '\x1C'..='\x1F' | '\x7F'..='\u{9F}' | '\u{FFFE}'
    )
}

/// The byte order announced by a UTF-16 BOM: `Some(true)` for big-endian.
fn utf16_bom(bytes: &[u8]) -> Option<bool> {
    match bytes {
        [0xFF, 0xFE, ..] => Some(false),
        [0xFE, 0xFF, ..] => Some(true),
        _ => None,
    }
}

/// BOM-less UTF-16 of mostly Latin text: nearly every code unit has a zero high byte and almost
/// none a zero low byte. Returns whether it is big-endian.
fn utf16_without_bom(bytes: &[u8]) -> Option<bool> {
    let (pairs, _) = bytes[..bytes.len().min(TEXT_SNIFF_LEN)].as_chunks::<2>();
    let n = pairs.len();
    if n < 2 {
        return None;
    }
    let mut zero_first = 0usize;
    let mut zero_second = 0usize;
    for pair in pairs {
        zero_first += usize::from(pair[0] == 0);
        zero_second += usize::from(pair[1] == 0);
    }
    if zero_second * 2 >= n && zero_first * 10 <= n {
        Some(false)
    } else if zero_first * 2 >= n && zero_second * 10 <= n {
        Some(true)
    } else {
        None
    }
}

/// Decodes UTF-16 (without its BOM). Like UTF-8, the sniff window must be clean text (a
/// surrogate pair cut by the window's end is fine); invalid units beyond it become U+FFFD.
fn utf16_text(body: &[u8], big_endian: bool) -> Option<String> {
    let (pairs, odd_byte) = body.as_chunks::<2>();
    let unit = move |pair: &[u8; 2]| {
        if big_endian { u16::from_be_bytes(*pair) } else { u16::from_le_bytes(*pair) }
    };
    let mut window = pairs.len().min(TEXT_SNIFF_LEN / 2);
    if window > 0 && window < pairs.len() && (0xD800..0xDC00).contains(&unit(&pairs[window - 1])) {
        window -= 1;
    }
    for c in char::decode_utf16(pairs[..window].iter().map(unit)) {
        match c {
            Ok(c) if !is_binary_char(c) => {}
            _ => return None,
        }
    }
    let mut text: String = char::decode_utf16(pairs.iter().map(unit))
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if !odd_byte.is_empty() {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    Some(text)
}

/// Legacy 8-bit text, such as Notepad "ANSI" files or Excel CSV exports on Western-locale
/// Windows. The whole file is checked: one control byte anywhere means binary data, and
/// Windows-1252 fallback characters must stay a minority.
fn windows_1252_text(bytes: &[u8]) -> Option<String> {
    let (text, fallback) = decode_mixed(bytes, true)?;
    (fallback * 100 <= text.chars().count() * MAX_LEGACY_PERCENT).then_some(text)
}

/// Decodes bytes that form valid UTF-8 as UTF-8 and every other byte as Windows-1252, so files
/// that mix the two come out right as well. Returns the text and the number of bytes decoded
/// as Windows-1252. `strict` (used to decide whether the bytes are text at all) gives up on the
/// first binary character or undefined Windows-1252 byte; otherwise undefined bytes become
/// U+FFFD.
fn decode_mixed(bytes: &[u8], strict: bool) -> Option<(String, usize)> {
    let mut text = String::with_capacity(bytes.len() + bytes.len() / 4);
    let mut fallback = 0usize;
    let mut rest = bytes;
    while !rest.is_empty() {
        let (valid, invalid) = match std::str::from_utf8(rest) {
            Ok(s) => (s, 0),
            Err(e) => {
                let valid = std::str::from_utf8(&rest[..e.valid_up_to()]).ok()?;
                // `error_len` is `None` only for a sequence cut off by the end of the file.
                (valid, e.error_len().unwrap_or(rest.len() - e.valid_up_to()))
            }
        };
        if strict && valid.chars().any(is_binary_char) {
            return None;
        }
        text.push_str(valid);
        // Bytes that are not UTF-8 are always >= 0x80, which Windows-1252 maps to printable
        // characters (or nothing).
        let (bad, after) = rest[valid.len()..].split_at(invalid);
        for &b in bad {
            match windows_1252(b) {
                Some(c) => text.push(c),
                None if strict => return None,
                None => text.push(char::REPLACEMENT_CHARACTER),
            }
        }
        fallback += invalid;
        rest = after;
    }
    Some((text, fallback))
}

/// Windows-1252 decoding of one byte, or `None` for the five bytes the code page leaves
/// undefined.
fn windows_1252(b: u8) -> Option<char> {
    // 0x80..=0x9F, with 0 marking an undefined byte. 0xA0..=0xFF match Latin-1.
    const C1: [u16; 32] = [
        0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
        0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC,
        0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
    ];
    match b {
        0x80..=0x9F => match C1[usize::from(b - 0x80)] {
            0 => None,
            u => char::from_u32(u32::from(u)),
        },
        _ => Some(char::from(b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str, big_endian: bool, bom: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if bom {
            out.extend_from_slice(if big_endian { &[0xFE, 0xFF] } else { &[0xFF, 0xFE] });
        }
        for unit in text.encode_utf16() {
            out.extend_from_slice(&if big_endian { unit.to_be_bytes() } else { unit.to_le_bytes() });
        }
        out
    }

    fn stored(bytes: &[u8]) -> Option<String> {
        text_as_utf8(bytes).map(|b| String::from_utf8(b.into_owned()).expect("stored text is UTF-8"))
    }

    #[test]
    fn utf8_detection_edges() {
        assert!(looks_like_utf8(b""));
        assert!(looks_like_utf8("plain\r\nCRLF text ünïcødé 漢字 🎉".as_bytes()));
        assert!(!looks_like_utf8(b"abc\0def"));
        assert!(!looks_like_utf8(&[0xC3, 0x28]));
        // Truncated multi-byte char at the very end of a short file is invalid.
        assert!(!looks_like_utf8(&[b'a', 0xE6, 0xBC]));

        // A 3-byte char straddling the 8 KiB window is fine...
        let mut straddle = vec![b'a'; TEXT_SNIFF_LEN - 1];
        straddle.extend_from_slice("漢".as_bytes());
        assert!(looks_like_utf8(&straddle));
        // ...and only the window is inspected.
        let mut late_nul = vec![b'a'; TEXT_SNIFF_LEN];
        late_nul.push(0);
        assert!(looks_like_utf8(&late_nul));
        let mut early_nul = vec![b'a'; TEXT_SNIFF_LEN - 1];
        early_nul.push(0);
        assert!(!looks_like_utf8(&early_nul));
    }

    #[test]
    fn utf8_is_kept_byte_for_byte() {
        let src = "plain\r\nCRLF ünïcødé 漢字 🎉".as_bytes();
        assert!(matches!(text_as_utf8(src), Some(Cow::Borrowed(b)) if b == src));
        // A UTF-8 BOM is valid UTF-8, so it is kept too.
        assert!(matches!(text_as_utf8(b"\xEF\xBB\xBFhi"), Some(Cow::Borrowed(_))));
        assert!(matches!(text_as_utf8(b""), Some(Cow::Borrowed(_))));
    }

    #[test]
    fn utf16_is_transcoded() {
        let text = "running 3 tests\r\ntest relatório::ação ... ok 🎉\r\n";
        for big_endian in [false, true] {
            assert_eq!(stored(&utf16(text, big_endian, true)).as_deref(), Some(text), "BOM, be={big_endian}");
            assert_eq!(stored(&utf16(text, big_endian, false)).as_deref(), Some(text), "no BOM, be={big_endian}");
        }
        assert_eq!(stored(&[0xFF, 0xFE]).as_deref(), Some(""));
        // An odd trailing byte is a cut-off unit.
        let mut odd = utf16("ok", false, true);
        odd.push(b'!');
        assert_eq!(stored(&odd).as_deref(), Some("ok\u{FFFD}"));
    }

    #[test]
    fn utf16_sniff_window_edges() {
        // A surrogate pair cut by the end of the window does not make the file binary.
        let text = format!("{}🎉 tail", "a".repeat(TEXT_SNIFF_LEN / 2 - 1));
        assert_eq!(stored(&utf16(&text, false, true)).as_deref(), Some(text.as_str()));
        assert_eq!(stored(&utf16(&text, true, false)).as_deref(), Some(text.as_str()));

        // Beyond the window, invalid units are replaced instead of rejecting the file.
        let mut big = utf16(&"x".repeat(TEXT_SNIFF_LEN), false, true);
        big.extend_from_slice(&[0x00, 0xD8]);
        big.extend_from_slice(&utf16("end", false, false));
        assert!(stored(&big).unwrap().ends_with("x\u{FFFD}end"));

        // Inside the window, an unpaired surrogate means it is not UTF-16 text.
        let mut bad = utf16("abc", false, true);
        bad.extend_from_slice(&[0x00, 0xD8]);
        bad.extend_from_slice(&utf16("def", false, false));
        assert_eq!(stored(&bad), None);
    }

    #[test]
    fn windows_1252_is_transcoded() {
        assert_eq!(
            stored(b"Relat\xf3rio de execu\xe7\xe3o\r\nnome;valor\r\nJo\xe3o;10\r\n").as_deref(),
            Some("Relatório de execução\r\nnome;valor\r\nJoão;10\r\n")
        );
        assert_eq!(
            stored(b"Pre\xe7o: \x80 5,00 \x96 \x93promo\x94\r\n").as_deref(),
            Some("Pre\u{e7}o: \u{20ac} 5,00 \u{2013} \u{201c}promo\u{201d}\r\n")
        );
        // UTF-8 and Windows-1252 mixed in one file both come out right.
        let mut mixed = "Relatório ✓\r\n".as_bytes().to_vec();
        mixed.extend_from_slice(b"Jo\xe3o\r\n");
        assert_eq!(stored(&mixed).as_deref(), Some("Relatório ✓\r\nJoão\r\n"));
    }

    #[test]
    fn non_utf8_bytes_after_the_sniff_window_are_decoded() {
        let mut late = vec![b'a'; TEXT_SNIFF_LEN + 10];
        late.extend_from_slice(b";S\xe3o Paulo\x81\r\n");
        let utf8 = text_as_utf8(&late).unwrap();
        assert!(matches!(utf8, Cow::Owned(_)));
        let text = String::from_utf8(utf8.into_owned()).unwrap();
        assert!(text.ends_with("a;São Paulo\u{FFFD}\r\n"));
        assert_eq!(text.len(), TEXT_SNIFF_LEN + 10 + ";São Paulo\u{FFFD}\r\n".len());
        // A NUL after the window is valid UTF-8 and stays as is.
        let mut late_nul = vec![b'a'; TEXT_SNIFF_LEN];
        late_nul.push(0);
        assert!(matches!(text_as_utf8(&late_nul), Some(Cow::Borrowed(_))));
    }

    #[test]
    fn binary_stays_binary() {
        let cases: &[&[u8]] = &[
            b"\x89PNG\r\n\x1a\n",
            b"\x1f\x8b\x08\x00\x00\x00\x00\x00",
            b"PK\x03\x04\x14\x00",
            &[0xC8, 0x01, 0x9D, 0xFE, 0x13],
            // Undefined in Windows-1252.
            &[0x81, 0x8D, 0x8F],
            // Nothing but fallback characters.
            &[0xFF, 0xD8, 0xFF, 0xE0],
            // UTF-32 LE with a BOM.
            &[0xFF, 0xFE, 0x00, 0x00, 0x41, 0x00, 0x00, 0x00],
            &[0, 0, 0, 0],
            &[0xC3, 0x28],
            &[b'a', 0xE6, 0xBC],
        ];
        for bytes in cases {
            assert!(text_as_utf8(bytes).is_none(), "{bytes:?} classified as text");
        }
    }

    #[test]
    fn windows_1252_table() {
        assert_eq!(windows_1252(0x80), Some('€'));
        assert_eq!(windows_1252(0x9F), Some('Ÿ'));
        assert_eq!(windows_1252(0xE7), Some('ç'));
        assert_eq!(windows_1252(0xA0), Some('\u{A0}'));
        for undefined in [0x81, 0x8D, 0x8F, 0x90, 0x9D] {
            assert_eq!(windows_1252(undefined), None);
        }
    }
}
