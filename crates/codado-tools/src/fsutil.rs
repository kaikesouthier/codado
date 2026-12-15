//! File-system helpers shared by the file tools: path normalization, text encodings, line
//! endings, "did you mean" suggestions, per-path locks and unified diffs.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

/// Lexically resolves `.` and `..` without touching the file system.
pub(crate) fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut normal_depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                out.push(comp.as_os_str());
                normal_depth = 0;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(name) => {
                out.push(name);
                normal_depth += 1;
            }
        }
    }
    out
}

/// A stable identity for a path: canonical when it exists (or its parent does), lower-cased on
/// Windows where the file system is case-insensitive.
pub(crate) fn path_key(path: &Path) -> PathBuf {
    let base = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(_) => match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => match std::fs::canonicalize(parent) {
                Ok(p) => p.join(name),
                Err(_) => normalize_lexically(path),
            },
            _ => normalize_lexically(path),
        },
    };
    if cfg!(windows) {
        PathBuf::from(base.to_string_lossy().to_lowercase())
    } else {
        base
    }
}

type LockMap = HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>;
static PATH_LOCKS: LazyLock<Mutex<LockMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Serializes read-modify-write cycles on one file across every session in the process (`write`,
/// `edit`, and the daemon's rewind of files).
pub async fn lock_path(path: &Path) -> tokio::sync::OwnedMutexGuard<()> {
    let key = path_key(path);
    let lock = {
        let mut map = PATH_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 256 {
            map.retain(|_, w| w.strong_count() > 0);
        }
        match map.get(&key).and_then(Weak::upgrade) {
            Some(l) => l,
            None => {
                let l = Arc::new(tokio::sync::Mutex::new(()));
                map.insert(key, Arc::downgrade(&l));
                l
            }
        }
    };
    lock.lock_owned().await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// A file that is not valid UTF-8 and has no BOM, decoded byte for byte as Windows-1252
    /// (a superset of Latin-1). Every byte maps to exactly one character and back, so text the
    /// model does not change is written back byte-identical, whatever legacy code page it uses.
    Windows1252,
}

impl TextEncoding {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 with BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Windows1252 => "Windows-1252",
        }
    }
}

pub(crate) struct DecodedText {
    pub text: String,
    pub encoding: TextEncoding,
    /// UTF-16 only: unpaired surrogates or an odd byte count were replaced with U+FFFD.
    pub lossy: bool,
    /// Set for UTF-8 (with or without BOM) that also contains bytes that are not valid UTF-8.
    /// Those bytes appear in `text` as their Windows-1252 characters; writing the file back must
    /// reuse the original bytes of everything that was not changed.
    pub mixed: Option<MixedUtf8>,
}

/// The original bytes of a mostly-UTF-8 file with some invalid bytes, plus a map from offsets in
/// its decoded text back to offsets in those bytes.
pub(crate) struct MixedUtf8 {
    /// The file's bytes after any BOM.
    raw: Vec<u8>,
    /// For each invalid byte in order: its offset in the decoded text and the running total of
    /// extra text bytes (its character's UTF-8 length minus one) up to and including it.
    marks: Vec<(usize, usize)>,
}

impl MixedUtf8 {
    fn new(raw: &[u8]) -> (String, Self) {
        let mut marks = Vec::new();
        let mut extra = 0;
        let text = crate::text::decode_utf8_lenient(raw, |at, len| {
            extra += len - 1;
            marks.push((at, extra));
        });
        (text, Self { raw: raw.to_vec(), marks })
    }

    /// Offset in the original bytes of a char-boundary offset in the decoded text.
    pub(crate) fn raw_offset(&self, text_offset: usize) -> usize {
        let k = self.marks.partition_point(|&(at, _)| at < text_offset);
        text_offset - if k == 0 { 0 } else { self.marks[k - 1].1 }
    }

    /// The original bytes with `ranges` (ascending, non-overlapping, in decoded-text offsets)
    /// replaced by `replacement` encoded as UTF-8. Everything else stays byte-identical.
    pub(crate) fn splice(&self, ranges: &[(usize, usize)], replacement: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.raw.len() + ranges.len() * replacement.len());
        let mut last = 0;
        for &(s, e) in ranges {
            out.extend_from_slice(&self.raw[last..self.raw_offset(s)]);
            out.extend_from_slice(replacement.as_bytes());
            last = self.raw_offset(e);
        }
        out.extend_from_slice(&self.raw[last..]);
        out
    }

    /// Bytes for `new_text`, a rewrite of `old_text` (the decoded form of these bytes): every line
    /// the rewrite keeps unchanged reuses its original bytes, changed lines are UTF-8.
    pub(crate) fn rewrite(&self, old_text: &str, new_text: &str) -> Vec<u8> {
        let diff = similar::TextDiffConfig::new().timeout(Duration::from_secs(2)).diff_lines(old_text, new_text);
        let mut old_starts = Vec::with_capacity(diff.old_len() + 1);
        let mut acc = 0;
        for line in diff.iter_old_slices() {
            old_starts.push(acc);
            acc += line.len();
        }
        old_starts.push(acc);
        let mut out = Vec::with_capacity(new_text.len());
        for op in diff.ops() {
            let (tag, old, new) = op.as_tag_tuple();
            match tag {
                similar::DiffTag::Equal => {
                    let from = self.raw_offset(old_starts[old.start]);
                    let to = self.raw_offset(old_starts[old.end]);
                    out.extend_from_slice(&self.raw[from..to]);
                }
                similar::DiffTag::Delete => {}
                similar::DiffTag::Insert | similar::DiffTag::Replace => {
                    for i in new {
                        out.extend_from_slice(diff.new_slice(i).unwrap_or_default().as_bytes());
                    }
                }
            }
        }
        out
    }
}

/// Counts what a byte stream holds as UTF-8: valid multi-byte characters and invalid bytes. Fed
/// in chunks (sequences split across chunks are carried over), it gives the same answer as one
/// pass over the whole input, so `read` (streaming) and `edit`/`write` (whole file) agree.
#[derive(Default)]
pub(crate) struct Utf8Census {
    multibyte: usize,
    invalid: usize,
    carry: Vec<u8>,
}

/// How a byte stream without a UTF-16 BOM should be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Utf8Verdict {
    Valid,
    /// Mostly UTF-8 with some invalid bytes (or a UTF-8 BOM): see [`MixedUtf8`].
    Mixed,
    /// Invalid UTF-8 that looks like a single-byte legacy encoding.
    Windows1252,
}

impl Utf8Census {
    pub(crate) fn feed(&mut self, input: &[u8]) {
        let owned;
        let mut data: &[u8] = if self.carry.is_empty() {
            input
        } else {
            self.carry.extend_from_slice(input);
            owned = std::mem::take(&mut self.carry);
            &owned
        };
        let leads = |s: &[u8]| s.iter().filter(|&&b| b >= 0xC0).count();
        loop {
            match std::str::from_utf8(data) {
                Ok(_) => {
                    self.multibyte += leads(data);
                    return;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    self.multibyte += leads(&data[..valid]);
                    match e.error_len() {
                        None => {
                            self.carry = data[valid..].to_vec();
                            return;
                        }
                        Some(n) => {
                            self.invalid += n;
                            data = &data[valid + n..];
                        }
                    }
                }
            }
        }
    }

    /// Call at end of input: an incomplete trailing sequence counts as invalid.
    pub(crate) fn finish(&mut self) {
        self.invalid += self.carry.len();
        self.carry.clear();
    }

    pub(crate) fn invalid_bytes(&self) -> usize {
        self.invalid
    }

    /// `bom`: the stream started with a UTF-8 BOM, which settles that it is meant to be UTF-8.
    pub(crate) fn verdict(&self, bom: bool) -> Utf8Verdict {
        if self.invalid == 0 {
            Utf8Verdict::Valid
        } else if bom || self.multibyte > self.invalid {
            Utf8Verdict::Mixed
        } else {
            Utf8Verdict::Windows1252
        }
    }
}

/// A character the target encoding cannot store.
pub(crate) struct Unencodable {
    pub ch: char,
    /// 1-based line of `ch` in the text.
    pub line: usize,
}

impl Unencodable {
    /// Error for the model; `action` is what did not happen ("nothing was written").
    pub(crate) fn message(&self, path: &Path, action: &str) -> String {
        format!(
            "Error: {} is stored in the Windows-1252 (Latin-1) encoding because it is not valid UTF-8, and \
             that encoding cannot store `{}` (U+{:04X}, line {}); {action}. Use characters that encoding has \
             (plain ASCII always works), or convert the file to UTF-8 first (for example with \
             `iconv -f WINDOWS-1252 -t UTF-8` in the shell) and read it again.",
            path.display(),
            self.ch,
            u32::from(self.ch),
            self.line
        )
    }
}

fn encode_1252(text: &str) -> Result<Vec<u8>, Unencodable> {
    let mut out = Vec::with_capacity(text.len());
    let mut line = 1;
    for c in text.chars() {
        match crate::text::cp1252_byte(c) {
            Some(b) => out.push(b),
            None => return Err(Unencodable { ch: c, line }),
        }
        if c == '\n' {
            line += 1;
        }
    }
    Ok(out)
}

pub(crate) fn detect_bom(bytes: &[u8]) -> Option<TextEncoding> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        Some(TextEncoding::Utf8Bom)
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        Some(TextEncoding::Utf16Le)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        Some(TextEncoding::Utf16Be)
    } else {
        None
    }
}

pub(crate) fn decode_text(bytes: &[u8]) -> DecodedText {
    match detect_bom(bytes) {
        Some(TextEncoding::Utf8Bom) => decode_utf8_body(&bytes[3..], true),
        Some(enc @ (TextEncoding::Utf16Le | TextEncoding::Utf16Be)) => {
            let body = &bytes[2..];
            let units = body.as_chunks::<2>().0.iter().map(|&pair| {
                if enc == TextEncoding::Utf16Le { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) }
            });
            let mut lossy = !body.len().is_multiple_of(2);
            let text: String = char::decode_utf16(units)
                .map(|r| {
                    r.unwrap_or_else(|_| {
                        lossy = true;
                        char::REPLACEMENT_CHARACTER
                    })
                })
                .collect();
            DecodedText { text, encoding: enc, lossy, mixed: None }
        }
        _ => decode_utf8_body(bytes, false),
    }
}

/// Decodes text that has no UTF-16 BOM. Valid UTF-8 is the normal case; anything else is decoded
/// without losing a byte (see [`Utf8Verdict`]), so it can be written back faithfully.
fn decode_utf8_body(body: &[u8], bom: bool) -> DecodedText {
    let encoding = if bom { TextEncoding::Utf8Bom } else { TextEncoding::Utf8 };
    if let Ok(s) = std::str::from_utf8(body) {
        return DecodedText { text: s.to_owned(), encoding, lossy: false, mixed: None };
    }
    let mut census = Utf8Census::default();
    census.feed(body);
    census.finish();
    match census.verdict(bom) {
        Utf8Verdict::Windows1252 => DecodedText {
            text: body.iter().copied().map(crate::text::cp1252_char).collect(),
            encoding: TextEncoding::Windows1252,
            lossy: false,
            mixed: None,
        },
        Utf8Verdict::Mixed | Utf8Verdict::Valid => {
            let (text, mixed) = MixedUtf8::new(body);
            DecodedText { text, encoding, lossy: false, mixed: Some(mixed) }
        }
    }
}

/// Encodes `text` in `encoding`. Only Windows-1252 can fail (characters it does not have).
pub(crate) fn encode_text(text: &str, encoding: TextEncoding) -> Result<Vec<u8>, Unencodable> {
    Ok(match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut v = Vec::with_capacity(text.len() + 3);
            v.extend_from_slice(&UTF8_BOM);
            v.extend_from_slice(text.as_bytes());
            v
        }
        TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
            let mut v = Vec::with_capacity(text.len() * 2 + 2);
            let le = encoding == TextEncoding::Utf16Le;
            v.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            for unit in text.encode_utf16() {
                v.extend_from_slice(&if le { unit.to_le_bytes() } else { unit.to_be_bytes() });
            }
            v
        }
        TextEncoding::Windows1252 => encode_1252(text)?,
    })
}

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Why a rewrite of an existing file was refused.
pub(crate) enum RewriteError {
    Unencodable(Unencodable),
    /// The file is UTF-16 with unpaired surrogates and the new text still has U+FFFD where they were.
    LostBytes,
}

impl RewriteError {
    pub(crate) fn message(&self, path: &Path, action: &str) -> String {
        match self {
            RewriteError::Unencodable(u) => u.message(path, action),
            RewriteError::LostBytes => format!(
                "Error: {} is UTF-16 text with invalid code units (shown as U+FFFD), and the new content \
                 still contains U+FFFD; {action}, because that would destroy the original units. Leave \
                 those characters out of the text you change, or repair the file with the shell tool.",
                path.display()
            ),
        }
    }
}

/// Bytes for a whole-file rewrite of `old` (an existing file) to `new_text`, in the file's own
/// encoding: unchanged lines of a mixed UTF-8 file keep their original bytes, Windows-1252 files
/// stay Windows-1252, and nothing is silently replaced by U+FFFD.
pub(crate) fn encode_rewrite(old: &DecodedText, new_text: &str) -> Result<Vec<u8>, RewriteError> {
    if let Some(mixed) = &old.mixed {
        return Ok(with_bom_of(old.encoding, mixed.rewrite(&old.text, new_text)));
    }
    if old.lossy && new_text.contains(char::REPLACEMENT_CHARACTER) {
        return Err(RewriteError::LostBytes);
    }
    encode_text(new_text, old.encoding).map_err(RewriteError::Unencodable)
}

/// Bytes for an edit of `old` that replaced `ranges` (ascending offsets in `old.text`) with
/// `replacement`, giving `new_text`. In the file's own encoding, with every byte outside the
/// ranges unchanged.
pub(crate) fn encode_edit(
    old: &DecodedText,
    ranges: &[(usize, usize)],
    replacement: &str,
    new_text: &str,
) -> Result<Vec<u8>, RewriteError> {
    if let Some(mixed) = &old.mixed {
        return Ok(with_bom_of(old.encoding, mixed.splice(ranges, replacement)));
    }
    if old.lossy {
        return Err(RewriteError::LostBytes);
    }
    encode_text(new_text, old.encoding).map_err(RewriteError::Unencodable)
}

/// `body` with a UTF-8 BOM in front when `encoding` has one.
fn with_bom_of(encoding: TextEncoding, body: Vec<u8>) -> Vec<u8> {
    if encoding == TextEncoding::Utf8Bom { [UTF8_BOM.as_slice(), &body].concat() } else { body }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineEnding {
    Lf,
    Crlf,
}

/// The dominant line ending of `text` (LF when there are no line breaks).
pub(crate) fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut lf = 0usize;
    for i in memchr::memchr_iter(b'\n', bytes) {
        if i > 0 && bytes[i - 1] == b'\r' {
            crlf += 1;
        } else {
            lf += 1;
        }
    }
    if crlf > lf { LineEnding::Crlf } else { LineEnding::Lf }
}

/// `\r\n` → `\n` (lone `\r` is kept).
pub(crate) fn to_lf(text: &str) -> String {
    if text.contains("\r\n") { text.replace("\r\n", "\n") } else { text.to_owned() }
}

/// Converts every line break in `text` to `ending`.
pub(crate) fn with_line_ending(text: &str, ending: LineEnding) -> String {
    let lf = to_lf(text);
    match ending {
        LineEnding::Lf => lf,
        LineEnding::Crlf => lf.replace('\n', "\r\n"),
    }
}

/// Up to three names in the parent directory that look like `missing`'s file name.
pub(crate) fn similar_names(missing: &Path) -> Vec<String> {
    let (Some(parent), Some(name)) = (missing.parent(), missing.file_name()) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let target = name.to_string_lossy().to_lowercase();
    let target_stem = target.split('.').next().unwrap_or(&target).to_owned();
    let mut scored: Vec<(usize, String)> = entries
        .filter_map(Result::ok)
        .take(5000)
        .filter_map(|e| {
            let cand = e.file_name().to_string_lossy().into_owned();
            let lower = cand.to_lowercase();
            let stem = lower.split('.').next().unwrap_or(&lower);
            let dist = if lower == target {
                0
            } else if !target_stem.is_empty() && stem == target_stem {
                1
            } else {
                let d = levenshtein(&lower, &target);
                let max = (target.chars().count() / 3).max(2);
                if d <= max {
                    d + 1
                } else if target.len() >= 4 && (lower.contains(&target) || target.contains(&lower)) {
                    max + 2
                } else {
                    return None;
                }
            };
            Some((dist, parent.join(&cand).display().to_string()))
        })
        .collect();
    scored.sort();
    scored.into_iter().take(3).map(|(_, p)| p).collect()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 8 || a.len() > 256 || b.len() > 256 {
        return usize::MAX / 2;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// "Error: file not found" with suggestions, shared by read/edit/list.
pub(crate) fn not_found_message(path: &Path) -> String {
    let mut msg = format!("Error: {} does not exist.", path.display());
    let suggestions = similar_names(path);
    if !suggestions.is_empty() {
        msg.push_str(" Did you mean: ");
        msg.push_str(&suggestions.join(", "));
        msg.push('?');
    } else if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        msg.push_str(&format!(" (its directory {} does not exist either)", parent.display()));
    }
    msg
}

pub(crate) struct DiffSummary {
    pub unified: String,
    pub added: usize,
    pub removed: usize,
}

/// Unified diff of two LF texts, capped at `max_lines` lines of diff output.
pub(crate) fn unified_diff(old: &str, new: &str, label: &str, max_lines: usize) -> DiffSummary {
    let diff = similar::TextDiffConfig::new().timeout(Duration::from_secs(2)).diff_lines(old, new);
    let mut added = 0;
    let mut removed = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    let a = format!("a/{label}");
    let b = format!("b/{label}");
    let full = diff.unified_diff().context_radius(3).header(&a, &b).to_string();
    let mut unified = String::new();
    let mut lines = 0usize;
    let mut total = 0usize;
    for line in full.split_inclusive('\n') {
        total += 1;
        if lines < max_lines {
            unified.push_str(line);
            lines += 1;
        }
    }
    if total > max_lines {
        if !unified.ends_with('\n') {
            unified.push('\n');
        }
        unified.push_str(&format!("... ({} more diff lines)\n", total - max_lines));
    }
    DiffSummary { unified, added, removed }
}

/// Number of lines as an editor counts them (a trailing newline does not start a new line).
pub(crate) fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        memchr::memchr_iter(b'\n', text.as_bytes()).count() + usize::from(!text.ends_with('\n'))
    }
}

/// Path shown to the model: relative to `base` with `/` separators when inside it.
pub(crate) fn display_relative(path: &Path, base: &Path) -> String {
    match path.strip_prefix(base) {
        Ok(rel) if !rel.as_os_str().is_empty() => {
            let parts: Vec<String> =
                rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            parts.join("/")
        }
        Ok(_) => ".".to_owned(),
        Err(_) => path.display().to_string(),
    }
}

pub(crate) fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / KB / KB)
    } else {
        format!("{:.2} GB", b / KB / KB / KB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_normalization() {
        let p = normalize_lexically(Path::new("a/./b/../c"));
        assert_eq!(p, Path::new("a").join("c"));
        let p = normalize_lexically(Path::new("../x"));
        assert_eq!(p, Path::new("..").join("x"));
        #[cfg(windows)]
        {
            let p = normalize_lexically(Path::new(r"C:\a\..\..\b/c"));
            assert_eq!(p, PathBuf::from(r"C:\b\c"));
        }
        #[cfg(unix)]
        {
            let p = normalize_lexically(Path::new("/a/../../b"));
            assert_eq!(p, PathBuf::from("/b"));
        }
    }

    #[test]
    fn encodings_roundtrip() {
        for enc in [TextEncoding::Utf8, TextEncoding::Utf8Bom, TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let text = "ção 日本語 🎉\r\nline2";
            let bytes = encode_text(text, enc).ok().unwrap();
            let d = decode_text(&bytes);
            let expect = if enc == TextEncoding::Utf8 { TextEncoding::Utf8 } else { enc };
            assert_eq!(d.encoding, expect);
            assert_eq!(d.text, text);
            assert!(!d.lossy && d.mixed.is_none());
        }
    }

    #[test]
    fn legacy_single_byte_files_roundtrip_exactly() {
        let bytes = b"nome = 'Jo\xe3o'\r\na\xe7\xe3o \x80 \x81\x8d\x8f\x90\x9d \xff\n";
        let d = decode_text(bytes);
        assert_eq!(d.encoding, TextEncoding::Windows1252);
        assert!(d.mixed.is_none() && !d.lossy);
        assert!(d.text.starts_with("nome = 'João'\r\nação €"), "{:?}", d.text);
        assert_eq!(encode_text(&d.text, d.encoding).ok().unwrap(), bytes);
        // Every possible byte (except NUL, which makes a file binary) survives the round trip.
        let all: Vec<u8> = (1..=255u8).collect();
        let d = decode_text(&all);
        assert_eq!(d.encoding, TextEncoding::Windows1252);
        assert_eq!(encode_text(&d.text, d.encoding).ok().unwrap(), all);
        // Characters the encoding lacks are refused, naming the line.
        let err = encode_text("ok\nnão → sim\n", TextEncoding::Windows1252).err().unwrap();
        assert_eq!((err.ch, err.line), ('→', 2));
        assert!(err.message(Path::new("f.txt"), "nothing was written").contains("U+2192"));
    }

    #[test]
    fn mostly_utf8_files_keep_their_invalid_bytes() {
        // Valid UTF-8 ("ção", "日本") with two stray Latin-1 bytes.
        let mut bytes = "ção = 1\nnome = 'Jo".as_bytes().to_vec();
        bytes.push(0xE3);
        bytes.extend_from_slice("o'\n日本 = 2\nfim ".as_bytes());
        bytes.extend_from_slice(b"\xe9\n");
        let d = decode_text(&bytes);
        assert_eq!(d.encoding, TextEncoding::Utf8);
        let mixed = d.mixed.as_ref().expect("mixed");
        assert_eq!(mixed.marks.len(), 2, "one mark per invalid byte");
        assert_eq!(d.text, "ção = 1\nnome = 'João'\n日本 = 2\nfim é\n");
        // Offsets map back exactly.
        let at = d.text.find("João").unwrap();
        assert_eq!(mixed.raw_offset(at), bytes.windows(2).position(|w| w == b"Jo").unwrap());
        assert_eq!(mixed.raw_offset(d.text.len()), bytes.len());
        // Splicing replaces only the given range; the other invalid byte is untouched.
        let s = d.text.find("1").unwrap();
        let out = mixed.splice(&[(s, s + 1)], "42");
        let mut expect = bytes.clone();
        let raw_s = mixed.raw_offset(s);
        expect.splice(raw_s..raw_s + 1, *b"42");
        assert_eq!(out, expect);
        // A whole-file rewrite keeps unchanged lines byte for byte and writes changed lines as UTF-8.
        let new_text = d.text.replace("日本 = 2", "日本 = 3").replace("fim é", "fim é!");
        let out = encode_rewrite(&d, &new_text).ok().unwrap();
        assert!(out.windows(6).any(|w| w == b"Jo\xe3o'\n"), "{:?}", String::from_utf8_lossy(&out));
        assert!(out.ends_with("fim é!\n".as_bytes()));
        assert_eq!(decode_text(&out).text, new_text);
        // The same file with a BOM keeps it.
        let mut bom = UTF8_BOM.to_vec();
        bom.extend_from_slice(b"x \xe9\n");
        let d = decode_text(&bom);
        assert_eq!(d.encoding, TextEncoding::Utf8Bom);
        assert!(d.mixed.is_some(), "a BOM settles that the file is UTF-8");
        assert_eq!(encode_rewrite(&d, &d.text.clone()).ok().unwrap(), bom);
    }

    #[test]
    fn census_is_chunking_independent() {
        let mut data = "ação 日本 🎉 ".repeat(50).into_bytes();
        data.extend_from_slice(b"\xe3 \xc3");
        let mut whole = Utf8Census::default();
        whole.feed(&data);
        whole.finish();
        for chunk in [1, 2, 3, 7, 64] {
            let mut c = Utf8Census::default();
            for part in data.chunks(chunk) {
                c.feed(part);
            }
            c.finish();
            assert_eq!((c.multibyte, c.invalid), (whole.multibyte, whole.invalid), "chunk {chunk}");
        }
        assert_eq!(whole.invalid_bytes(), 2);
        assert_eq!(whole.verdict(false), Utf8Verdict::Mixed);
        let mut latin = Utf8Census::default();
        latin.feed(b"caf\xe9 na\xefve \xc9\x94");
        latin.finish();
        assert_eq!(latin.verdict(false), Utf8Verdict::Windows1252, "an accidental valid pair does not make it UTF-8");
    }

    #[test]
    fn lossy_utf16_rewrites_refuse_to_keep_fffd() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend_from_slice(&[b'a', 0, 0x00, 0xD8, b'\n', 0]); // "a", lone high surrogate, "\n"
        let d = decode_text(&bytes);
        assert!(d.lossy);
        assert!(matches!(encode_rewrite(&d, &d.text.clone()), Err(RewriteError::LostBytes)));
        assert!(encode_rewrite(&d, "a?\n").is_ok());
    }

    #[test]
    fn line_endings() {
        assert_eq!(detect_line_ending("a\r\nb\r\nc\n"), LineEnding::Crlf);
        assert_eq!(detect_line_ending("a\nb\r\n"), LineEnding::Lf);
        assert_eq!(detect_line_ending("abc"), LineEnding::Lf);
        assert_eq!(with_line_ending("a\nb\r\nc", LineEnding::Crlf), "a\r\nb\r\nc");
        assert_eq!(with_line_ending("a\r\nb", LineEnding::Lf), "a\nb");
    }

    #[test]
    fn diff_counts_and_caps() {
        let d = unified_diff("a\nb\nc\n", "a\nB\nc\nd\n", "f.txt", 400);
        assert_eq!((d.added, d.removed), (2, 1));
        assert!(d.unified.contains("--- a/f.txt"));
        assert!(d.unified.contains("+B"));
        let old: String = (0..1000).map(|i| format!("{i}\n")).collect();
        let d = unified_diff("", &old, "big", 50);
        assert_eq!(d.added, 1000);
        assert!(d.unified.lines().count() <= 51);
        assert!(d.unified.contains("more diff lines"));
    }

    #[test]
    fn line_counting() {
        assert_eq!(count_lines(""), 0);
        assert_eq!(count_lines("a"), 1);
        assert_eq!(count_lines("a\n"), 1);
        assert_eq!(count_lines("a\nb"), 2);
        assert_eq!(count_lines("\n"), 1);
    }

    #[test]
    fn suggestions_find_close_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "").unwrap();
        std::fs::write(dir.path().join("main.rs"), "").unwrap();
        let s = similar_names(&dir.path().join("confg.toml"));
        assert_eq!(s.len(), 1);
        assert!(s[0].ends_with("config.toml"));
        let s = similar_names(&dir.path().join("main.py"));
        assert!(s[0].ends_with("main.rs"));
        assert!(similar_names(&dir.path().join("zzzzzzzz.bin")).is_empty());
    }

    #[test]
    fn relative_display() {
        let base = Path::new("root");
        assert_eq!(display_relative(&base.join("a").join("b.rs"), base), "a/b.rs");
        assert_eq!(display_relative(base, base), ".");
    }

    #[tokio::test]
    async fn path_lock_serializes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.txt");
        let g = lock_path(&p).await;
        let p2 = p.clone();
        let h = tokio::spawn(async move {
            let _g = lock_path(&p2).await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!h.is_finished());
        drop(g);
        h.await.unwrap();
    }
}
