//! `read` tool: numbered lines streamed from disk, images as attachments.

use crate::access::network_path_error;
use crate::args::{normalize_args, parse_args};
use crate::ctx::{ContentHasher, Stamp};
use crate::fsutil::{TextEncoding, Utf8Census, Utf8Verdict, detect_bom, human_size, not_found_message};
use crate::text::cut_line;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tokio_util::sync::CancellationToken;

pub struct ReadTool;

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

const ALIASES: &[(&str, &str)] = &[
    ("file_path", "path"),
    ("file", "path"),
    ("filename", "path"),
    ("start_line", "offset"),
    ("line", "offset"),
    ("from", "offset"),
    ("lines", "limit"),
    ("max_lines", "limit"),
    ("count", "limit"),
];

/// Bytes sniffed for BOMs, image magic and NULs.
const SNIFF_BYTES: usize = 8192;
/// After the last shown line, at most this much more of the file is scanned to count lines.
const COUNT_SCAN_LIMIT: u64 = 256 * 1024 * 1024;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File to read: absolute, or relative to the working directory"},
            "offset": {"type": "integer", "minimum": 1, "description": "1-based line number to start from (default 1)"},
            "limit": {"type": "integer", "minimum": 1, "description": "Maximum number of lines to return (default 2000)"}
        },
        "required": ["path"],
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".to_owned(),
            description: "Read a file from the local filesystem. Text comes back with 1-based line numbers \
                in `cat -n` style: the number right-aligned in 6 columns, then a tab, then the line. The \
                number and tab are NOT part of the file; leave them out of edit's old_string. Returns up \
                to 2000 lines per call starting at `offset` (default 1); lines longer than 2000 characters \
                are cut. When more lines remain the output ends with a note giving the next offset. For \
                large files, grep for the region you need first, then read it with offset/limit; prefer \
                one larger read over many small ones. Images (PNG, JPEG, GIF, WebP, BMP) are shown to you \
                directly when the model supports vision. Binary files are refused; list directories with \
                the list tool."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        path_arg(input)
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let raw = path_arg(input).unwrap_or_default();
        let abs = ctx.resolve(&raw);
        PermissionInfo {
            title: format!("Read {raw}"),
            detail: abs.display().to_string(),
            pattern: Some(abs.display().to_string()),
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<ReadArgs>("read", input, &schema(), ALIASES)
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(vec![ctx.resolve(&path_arg(input)?)])
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: ReadArgs = match parse_args("read", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        if args.path.trim().is_empty() {
            return ToolOutput::error("Error: `path` is empty. Pass the file to read.");
        }
        let path = ctx.resolve(&args.path);
        if crate::is_network_path(&path) {
            return ToolOutput::error(network_path_error(&path));
        }
        let offset = args.offset.unwrap_or(1).max(1) as usize;
        let default_limit = ctx.limits.read_default_lines.max(1);
        let limit = match args.limit {
            Some(l) if l >= 1 => (l as usize).min(default_limit.max(10_000)),
            _ => default_limit,
        };
        let opts = TextOpts {
            offset,
            limit,
            max_line_chars: ctx.limits.read_max_line_chars.max(80),
            max_total_chars: ctx.limits.tool_output_chars.saturating_mul(3).max(20_000),
        };
        let cancel = ctx.cancel.clone();
        let p = path.clone();
        let max_image = ctx.limits.max_attachment_bytes;
        let outcome = match tokio::task::spawn_blocking(move || read_blocking(&p, &opts, max_image, &cancel)).await {
            Ok(r) => r,
            Err(e) => Err(format!("Error: reading {} failed unexpectedly: {e}", path.display())),
        };
        match outcome {
            Err(msg) => ToolOutput::error(msg),
            Ok((Outcome::Text(t), stamp)) => {
                // The stamp describes exactly the bytes shown, so a change made while they were
                // being read is reported as a modification later, never taken as seen.
                ctx.files.record_stamp(&path, Some(stamp));
                let mut out = ToolOutput::ok(t.content).with_metadata(json!({
                    "path": path.display().to_string(),
                    "start_line": t.first,
                    "end_line": t.last,
                    "total_lines": t.total,
                    "encoding": t.encoding_label,
                }));
                out.truncated = t.more;
                out
            }
            Ok((Outcome::Image(img), stamp)) => read_image(&ctx, &path, img, stamp).await,
        }
    }
}

/// The file the call names, read the way `run` reads it (aliases and key spellings included).
fn path_arg(input: &Value) -> Option<String> {
    parse_args::<ReadArgs>("read", input.clone(), &schema(), ALIASES).ok().map(|a| a.path)
}

async fn read_image(ctx: &ToolCtx, path: &Path, img: ImageData, stamp: Stamp) -> ToolOutput {
    let size = human_size(img.bytes.len() as u64);
    let dims = match imagesize::blob_size(&img.bytes) {
        Ok(d) => format!("{}x{}", d.width, d.height),
        Err(_) => "unknown size".to_owned(),
    };
    // Without vision the model never sees the pixels: no attachment is stored (it would only pile
    // up blobs, and the image would be sent to a model that rejects it) and no read stamp is
    // recorded, so `write` cannot overwrite an image the model never looked at.
    if !ctx.supports_images {
        return ToolOutput::error(format!(
            "Error: {} is an image ({}, {dims}, {size}), but the current model cannot view images. \
             If its content matters, tell the user you cannot see it.",
            path.display(),
            img.label
        ));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "image".to_owned());
    let source = path.display().to_string();
    match ctx.blobs.create_attachment(Some(&ctx.session_id), &name, img.mime, &img.bytes, Some(&source)).await {
        Ok(meta) => {
            ctx.files.record_stamp(path, Some(stamp));
            let mut out = ToolOutput::ok(format!(
                "Image {} ({}, {dims}, {size}) is attached below.",
                path.display(),
                img.label
            ))
            .with_metadata(json!({
                "path": source,
                "image": true,
                "mime": img.mime,
                "attachment_id": meta.id,
            }));
            out.attachments.push(meta);
            out
        }
        Err(e) => ToolOutput::error(format!("Error: could not attach image {}: {e}", path.display())),
    }
}

struct TextOpts {
    offset: usize,
    limit: usize,
    max_line_chars: usize,
    max_total_chars: usize,
}

/// One line selected for output, kept as bytes until the file's encoding is known.
struct ShownLine {
    no: usize,
    raw: Vec<u8>,
    /// Bytes cut off beyond the per-line cap, and how many UTF-8 characters they hold.
    dropped_bytes: usize,
    dropped_chars: usize,
}

/// The lines a read selected, not decoded yet.
struct RawRead {
    lines: Vec<ShownLine>,
    first: usize,
    last: usize,
    total: Option<usize>,
    more: bool,
    size_limit: bool,
    /// The whole input was consumed: the encoding census and the content hash are complete.
    complete: bool,
}

struct TextRead {
    content: String,
    first: usize,
    last: usize,
    total: Option<usize>,
    more: bool,
    encoding_label: String,
}

/// How shown lines are turned into text; the same rules `edit`/`write` decode whole files with
/// (`fsutil::decode_text`), so what the model sees is what they match against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineDecoding {
    Utf8,
    /// Mostly UTF-8: invalid bytes shown as their Windows-1252 characters.
    Lenient,
    Windows1252,
}

/// Counts and hashes every byte read from the file.
struct Tap<R> {
    inner: R,
    state: Rc<RefCell<TapState>>,
}

struct TapState {
    bytes: u64,
    hasher: Option<ContentHasher>,
}

impl TapState {
    fn stamp(&self, meta: &std::fs::Metadata, complete: bool) -> Stamp {
        Stamp::for_read(meta, complete.then(|| (self.bytes, self.hasher.as_ref().map(ContentHasher::finish))))
    }
}

impl<R: Read> Read for Tap<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let mut st = self.state.borrow_mut();
        st.bytes += n as u64;
        if let Some(h) = &mut st.hasher {
            h.update(&buf[..n]);
        }
        Ok(n)
    }
}

/// Feeds every byte read through it to a [`Utf8Census`].
struct CensusReader<R> {
    inner: R,
    census: Rc<RefCell<Utf8Census>>,
}

impl<R: Read> Read for CensusReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.census.borrow_mut().feed(&buf[..n]);
        Ok(n)
    }
}

struct ImageData {
    bytes: Vec<u8>,
    mime: &'static str,
    label: &'static str,
}

enum Outcome {
    Text(TextRead),
    Image(ImageData),
}

fn io_error(path: &Path, e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => not_found_message(path),
        io::ErrorKind::PermissionDenied => {
            format!("Error: permission denied reading {} (the file may be locked by another program).", path.display())
        }
        _ => format!("Error: cannot read {}: {e}", path.display()),
    }
}

fn read_blocking(
    path: &Path,
    opts: &TextOpts,
    max_image: u64,
    cancel: &CancellationToken,
) -> Result<(Outcome, Stamp), String> {
    let meta = std::fs::metadata(path).map_err(|e| io_error(path, &e))?;
    if meta.is_dir() {
        return Err(format!(
            "Error: {} is a directory, not a file. Use the list tool to see its contents (or glob to find files).",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "Error: {} is not a regular file (device, pipe or socket); read only handles files.",
            path.display()
        ));
    }
    let file = File::open(path).map_err(|e| io_error(path, &e))?;
    // Metadata of the file actually opened, taken before reading it. The stamp pairs it with a
    // hash of the bytes read, so a change made while reading never passes for something seen.
    let meta = file.metadata().map_err(|e| io_error(path, &e))?;
    let tap = Rc::new(RefCell::new(TapState {
        bytes: 0,
        hasher: (meta.len() <= crate::ctx::HASH_LIMIT).then(ContentHasher::new),
    }));
    let mut source = Tap { inner: file, state: tap.clone() };
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    (&mut source).take(SNIFF_BYTES as u64).read_to_end(&mut head).map_err(|e| io_error(path, &e))?;

    if let Some((mime, label)) = sniff_image(&head) {
        if meta.len() > max_image {
            return Err(format!(
                "Error: {} is a {label} image of {}, larger than the {} attachment limit.",
                path.display(),
                human_size(meta.len()),
                human_size(max_image)
            ));
        }
        let mut bytes = head;
        source.read_to_end(&mut bytes).map_err(|e| io_error(path, &e))?;
        let stamp = tap.borrow().stamp(&meta, true);
        return Ok((Outcome::Image(ImageData { bytes, mime, label }), stamp));
    }

    let bom = detect_bom(&head);
    if bom.is_none() {
        if head.starts_with(b"%PDF-") {
            return Err(format!(
                "Error: {} is a PDF; read only handles text and images. Convert it first (for example \
                 `pdftotext file.pdf -` via the shell tool, if installed).",
                path.display()
            ));
        }
        if head.contains(&0) {
            return Err(format!(
                "Error: {} looks like a binary file ({}, contains NUL bytes); read only shows text. \
                 Use the shell tool with a suitable program (e.g. `xxd | head`, `file`) if you need to inspect it.",
                path.display(),
                human_size(meta.len())
            ));
        }
    }
    let source = io::Cursor::new(head).chain(source);
    let census = Rc::new(RefCell::new(Utf8Census::default()));
    let counted = CensusReader { inner: source, census: census.clone() };
    let (encoding, result) = match bom {
        Some(TextEncoding::Utf8Bom) => {
            let mut r = BufReader::with_capacity(64 * 1024, counted);
            r.consume_exact(3);
            (TextEncoding::Utf8Bom, read_text(r, opts, cancel))
        }
        Some(enc @ (TextEncoding::Utf16Le | TextEncoding::Utf16Be)) => {
            let mut raw = BufReader::new(counted.inner);
            raw.consume_exact(2);
            let r = BufReader::with_capacity(64 * 1024, Utf16Reader::new(raw, enc == TextEncoding::Utf16Le));
            (enc, read_text(r, opts, cancel))
        }
        _ => (TextEncoding::Utf8, read_text(BufReader::with_capacity(64 * 1024, counted), opts, cancel)),
    };
    let raw = result.map_err(|e| io_error(path, &e))?;
    let stamp = tap.borrow().stamp(&meta, raw.complete);
    let (decoding, encoding_label, note) = match encoding {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => {
            let mut census = census.borrow_mut();
            if raw.complete {
                census.finish();
            }
            match census.verdict(encoding == TextEncoding::Utf8Bom) {
                Utf8Verdict::Valid => (LineDecoding::Utf8, encoding.label().to_owned(), None),
                Utf8Verdict::Mixed => (
                    LineDecoding::Lenient,
                    format!("{} with invalid bytes", encoding.label()),
                    Some(format!(
                        "[note: this file is UTF-8 but contains {} byte(s) that are not valid UTF-8, shown here \
                         as Windows-1252 characters. edit and write keep the original bytes of everything you do \
                         not change; text you write is saved as UTF-8.]",
                        census.invalid_bytes()
                    )),
                ),
                Utf8Verdict::Windows1252 => (
                    LineDecoding::Windows1252,
                    TextEncoding::Windows1252.label().to_owned(),
                    Some(
                        "[note: this file is not valid UTF-8, so it was decoded as Windows-1252 (Latin-1). edit and \
                         write keep that encoding, and bytes you do not change stay exactly as they are.]"
                            .to_owned(),
                    ),
                ),
            }
        }
        _ => (LineDecoding::Utf8, encoding.label().to_owned(), None),
    };
    let text = |content: String| TextRead {
        content,
        first: raw.first,
        last: raw.last,
        total: raw.total,
        more: raw.more,
        encoding_label: encoding_label.clone(),
    };
    if raw.total == Some(0) {
        return Ok((Outcome::Text(text(format!("[{} is empty]", path.display()))), stamp));
    }
    if raw.first == 0 {
        let total = raw.total.map_or_else(|| "fewer".to_owned(), |t| t.to_string());
        return Err(format!(
            "Error: offset {} is past the end of {} ({total} lines). Use a smaller offset.",
            opts.offset,
            path.display()
        ));
    }
    let mut content = render(&raw, decoding, opts.max_line_chars);
    if let Some(note) = note {
        content.push_str(&note);
        content.push('\n');
    }
    Ok((Outcome::Text(text(content)), stamp))
}

trait ConsumeExact {
    fn consume_exact(&mut self, n: usize);
}

impl<R: BufRead> ConsumeExact for R {
    fn consume_exact(&mut self, n: usize) {
        let mut left = n;
        while left > 0 {
            let avail = match self.fill_buf() {
                Ok(b) if !b.is_empty() => b.len(),
                _ => return,
            };
            let take = avail.min(left);
            self.consume(take);
            left -= take;
        }
    }
}

fn sniff_image(head: &[u8]) -> Option<(&'static str, &'static str)> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(("image/png", "PNG"))
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", "JPEG"))
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some(("image/gif", "GIF"))
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some(("image/webp", "WebP"))
    } else if head.len() >= 26 && head.starts_with(b"BM") {
        let dib = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
        matches!(dib, 12 | 40 | 52 | 56 | 64 | 108 | 124).then_some(("image/bmp", "BMP"))
    } else {
        None
    }
}

/// Reads one line (without its terminator) into `buf`, keeping at most `cap` bytes. Returns
/// `None` at end of input, else the bytes dropped beyond the cap and the UTF-8 characters they hold.
fn read_line_capped<R: BufRead>(r: &mut R, cap: usize, buf: &mut Vec<u8>) -> io::Result<Option<(usize, usize)>> {
    buf.clear();
    let mut dropped_bytes = 0usize;
    let mut dropped_chars = 0usize;
    let mut any = false;
    loop {
        let avail = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if avail.is_empty() {
            break;
        }
        any = true;
        let (segment, consumed, done) = match memchr::memchr(b'\n', avail) {
            Some(i) => (&avail[..i], i + 1, true),
            None => (avail, avail.len(), false),
        };
        let room = cap.saturating_sub(buf.len());
        if segment.len() <= room {
            buf.extend_from_slice(segment);
        } else {
            buf.extend_from_slice(&segment[..room]);
            dropped_bytes += segment.len() - room;
            dropped_chars += segment[room..].iter().filter(|&&b| (b & 0xC0) != 0x80).count();
        }
        r.consume(consumed);
        if done {
            break;
        }
    }
    if !any {
        return Ok(None);
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some((dropped_bytes, dropped_chars)))
}

fn skip_line<R: BufRead>(r: &mut R) -> io::Result<bool> {
    let mut any = false;
    loop {
        let avail = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if avail.is_empty() {
            return Ok(any);
        }
        any = true;
        match memchr::memchr(b'\n', avail) {
            Some(i) => {
                r.consume(i + 1);
                return Ok(true);
            }
            None => {
                let n = avail.len();
                r.consume(n);
            }
        }
    }
}

/// Counts the lines left in `r`. `None` when the scan limit was hit first.
fn count_remaining<R: BufRead>(r: &mut R, limit: u64, cancel: &CancellationToken) -> io::Result<Option<usize>> {
    let mut lines = 0usize;
    let mut scanned = 0u64;
    let mut last_byte: Option<u8> = None;
    loop {
        if cancel.is_cancelled() || scanned > limit {
            return Ok(None);
        }
        let avail = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if avail.is_empty() {
            break;
        }
        lines += memchr::memchr_iter(b'\n', avail).count();
        last_byte = avail.last().copied();
        let n = avail.len();
        scanned += n as u64;
        r.consume(n);
    }
    if last_byte.is_some_and(|b| b != b'\n') {
        lines += 1;
    }
    Ok(Some(lines))
}

/// Selects the lines to show and consumes the rest of the input (to count lines, and so the
/// encoding census and content hash see every byte), up to [`COUNT_SCAN_LIMIT`].
fn read_text<R: BufRead>(mut r: R, opts: &TextOpts, cancel: &CancellationToken) -> io::Result<RawRead> {
    let cancelled = || io::Error::other("cancelled");
    let mut line_no = 0usize;
    while line_no + 1 < opts.offset {
        if line_no.is_multiple_of(4096) && cancel.is_cancelled() {
            return Err(cancelled());
        }
        if !skip_line(&mut r)? {
            return Ok(RawRead {
                lines: Vec::new(),
                first: 0,
                last: 0,
                total: Some(line_no),
                more: false,
                size_limit: false,
                complete: true,
            });
        }
        line_no += 1;
    }
    let cap_bytes = opts.max_line_chars.saturating_mul(4);
    let mut lines = Vec::new();
    let mut used = 0usize;
    let mut buf = Vec::new();
    let mut first = 0usize;
    let mut last = 0usize;
    let mut at_eof = false;
    while last.saturating_sub(first) + usize::from(first > 0) < opts.limit {
        if line_no.is_multiple_of(4096) && cancel.is_cancelled() {
            return Err(cancelled());
        }
        let Some((dropped_bytes, dropped_chars)) = read_line_capped(&mut r, cap_bytes, &mut buf)? else {
            at_eof = true;
            break;
        };
        line_no += 1;
        // Output size as UTF-8 would render it; close enough for the other decodings.
        let formatted_len = render_line(&buf, dropped_bytes, dropped_chars, LineDecoding::Utf8, opts.max_line_chars).len() + 8;
        if first > 0 && used + formatted_len > opts.max_total_chars {
            line_no -= 1;
            // The line was consumed; count it as remaining.
            let rest = count_remaining(&mut r, COUNT_SCAN_LIMIT, cancel)?;
            return Ok(RawRead {
                lines,
                first,
                last,
                total: rest.map(|n| line_no + 1 + n),
                more: true,
                size_limit: true,
                complete: rest.is_some(),
            });
        }
        used += formatted_len;
        lines.push(ShownLine { no: line_no, raw: std::mem::take(&mut buf), dropped_bytes, dropped_chars });
        if first == 0 {
            first = line_no;
        }
        last = line_no;
    }
    let (total, complete) = if at_eof {
        (Some(line_no), true)
    } else {
        let rest = count_remaining(&mut r, COUNT_SCAN_LIMIT, cancel)?;
        (rest.map(|n| line_no + n), rest.is_some())
    };
    let more = !at_eof && total.is_none_or(|t| t > last);
    Ok(RawRead { lines, first, last, total, more, size_limit: false, complete })
}

/// One shown line as text, cut to `max_chars` characters.
fn render_line(raw: &[u8], dropped_bytes: usize, dropped_chars: usize, decoding: LineDecoding, max_chars: usize) -> String {
    let decoded: Cow<'_, str> = match decoding {
        LineDecoding::Utf8 => String::from_utf8_lossy(raw),
        LineDecoding::Lenient => Cow::Owned(crate::text::decode_utf8_lenient(raw, |_, _| {})),
        LineDecoding::Windows1252 => Cow::Owned(raw.iter().copied().map(crate::text::cp1252_char).collect()),
    };
    let dropped = if decoding == LineDecoding::Windows1252 { dropped_bytes } else { dropped_chars };
    if dropped > 0 {
        let shown = &decoded[..crate::text::char_boundary(&decoded, max_chars)];
        format!("{shown}... [line truncated, {} chars total]", decoded.chars().count() + dropped)
    } else {
        cut_line(&decoded, max_chars).into_owned()
    }
}

/// The numbered lines plus the paging footer.
fn render(raw: &RawRead, decoding: LineDecoding, max_line_chars: usize) -> String {
    let mut content = String::new();
    for l in &raw.lines {
        let line = render_line(&l.raw, l.dropped_bytes, l.dropped_chars, decoding, max_line_chars);
        let _ = writeln!(content, "{:>6}\t{line}", l.no);
    }
    if raw.more && raw.first > 0 {
        let of = match raw.total {
            Some(t) => format!("of {t}"),
            None => "of more (file too large to count)".to_owned(),
        };
        let why = if raw.size_limit { " (output size limit reached)" } else { "" };
        let _ = write!(
            content,
            "\n[showing lines {}-{} {of}{why}; use offset={} to continue]\n",
            raw.first,
            raw.last,
            raw.last + 1
        );
    }
    content
}

/// Transcodes a UTF-16 byte stream into UTF-8 on the fly.
struct Utf16Reader<R> {
    inner: R,
    le: bool,
    out: Vec<u8>,
    pos: usize,
    odd: Option<u8>,
    high: Option<u16>,
    eof: bool,
}

impl<R: Read> Utf16Reader<R> {
    fn new(inner: R, le: bool) -> Self {
        Self { inner, le, out: Vec::new(), pos: 0, odd: None, high: None, eof: false }
    }

    fn push_char(&mut self, c: char) {
        let mut tmp = [0u8; 4];
        self.out.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
    }

    fn push_unit(&mut self, unit: u16) {
        if let Some(hi) = self.high.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                let c = 0x10000 + (((hi as u32) - 0xD800) << 10) + ((unit as u32) - 0xDC00);
                self.push_char(char::from_u32(c).unwrap_or(char::REPLACEMENT_CHARACTER));
                return;
            }
            self.push_char(char::REPLACEMENT_CHARACTER);
        }
        match unit {
            0xD800..=0xDBFF => self.high = Some(unit),
            0xDC00..=0xDFFF => self.push_char(char::REPLACEMENT_CHARACTER),
            _ => self.push_char(char::from_u32(unit as u32).unwrap_or(char::REPLACEMENT_CHARACTER)),
        }
    }

    fn refill(&mut self) -> io::Result<()> {
        self.out.clear();
        self.pos = 0;
        let mut raw = [0u8; 16 * 1024];
        while self.out.is_empty() && !self.eof {
            let n = match self.inner.read(&mut raw) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if n == 0 {
                self.eof = true;
                if self.odd.take().is_some() || self.high.take().is_some() {
                    self.push_char(char::REPLACEMENT_CHARACTER);
                }
                break;
            }
            let mut data = &raw[..n];
            if let Some(b) = self.odd.take() {
                let unit = if self.le { u16::from_le_bytes([b, data[0]]) } else { u16::from_be_bytes([b, data[0]]) };
                self.push_unit(unit);
                data = &data[1..];
            }
            let (pairs, rest) = data.as_chunks::<2>();
            for &pair in pairs {
                let unit = if self.le { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) };
                self.push_unit(unit);
            }
            if let [b] = rest {
                self.odd = Some(*b);
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for Utf16Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.out.len() {
            self.refill()?;
            if self.out.is_empty() {
                return Ok(0);
            }
        }
        let n = buf.len().min(self.out.len() - self.pos);
        buf[..n].copy_from_slice(&self.out[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(offset: usize, limit: usize) -> TextOpts {
        TextOpts { offset, limit, max_line_chars: 2000, max_total_chars: 1_000_000 }
    }

    fn run(text: &[u8], o: &TextOpts) -> TextRead {
        let raw = read_text(BufReader::new(text), o, &CancellationToken::new()).unwrap();
        TextRead {
            content: render(&raw, LineDecoding::Utf8, o.max_line_chars),
            first: raw.first,
            last: raw.last,
            total: raw.total,
            more: raw.more,
            encoding_label: "UTF-8".to_owned(),
        }
    }

    #[test]
    fn legacy_lines_render_like_edit_decodes_them() {
        let raw = b"nome = 'Jo\xe3o'";
        assert_eq!(render_line(raw, 0, 0, LineDecoding::Windows1252, 100), "nome = 'João'");
        assert_eq!(render_line(raw, 0, 0, LineDecoding::Lenient, 100), "nome = 'João'");
        assert_eq!(render_line(raw, 0, 0, LineDecoding::Utf8, 100), "nome = 'Jo\u{FFFD}o'");
        let mut bytes = "ção ".as_bytes().to_vec();
        bytes.push(0xE9);
        assert_eq!(render_line(&bytes, 0, 0, LineDecoding::Lenient, 100), "ção é");
        // Truncation counts bytes as characters in Windows-1252.
        let cut = render_line(&[0xE9u8; 10], 40, 0, LineDecoding::Windows1252, 5);
        assert_eq!(cut, "ééééé... [line truncated, 50 chars total]");
    }

    #[test]
    fn numbering_and_footer() {
        let t = run(b"a\nb\nc\nd\n", &opts(2, 2));
        assert_eq!(t.content, "     2\tb\n     3\tc\n\n[showing lines 2-3 of 4; use offset=4 to continue]\n");
        assert_eq!((t.first, t.last, t.total, t.more), (2, 3, Some(4), true));
        let t = run(b"a\nb", &opts(1, 10));
        assert_eq!(t.content, "     1\ta\n     2\tb\n");
        assert!(!t.more);
        let t = run(b"a\r\nb\r\n", &opts(1, 2));
        assert_eq!(t.content, "     1\ta\n     2\tb\n");
        assert!(!t.more, "exactly-filled limit at EOF has no footer");
    }

    #[test]
    fn offset_past_end_and_empty() {
        let t = run(b"a\nb\n", &opts(5, 10));
        assert_eq!((t.first, t.total), (0, Some(2)));
        let t = run(b"", &opts(1, 10));
        assert_eq!(t.total, Some(0));
    }

    #[test]
    fn long_lines_are_cut() {
        let line = "x".repeat(5000);
        let o = TextOpts { offset: 1, limit: 10, max_line_chars: 100, max_total_chars: 1_000_000 };
        let t = run(format!("{line}\nshort\n").as_bytes(), &o);
        assert!(t.content.contains("[line truncated, 5000 chars total]"));
        assert!(t.content.contains("     2\tshort"));
    }

    #[test]
    fn size_limit_stops_early() {
        let text: String = (0..1000).map(|i| format!("line {i} {}\n", "y".repeat(50))).collect();
        let o = TextOpts { offset: 1, limit: 2000, max_line_chars: 2000, max_total_chars: 5000 };
        let t = run(text.as_bytes(), &o);
        assert!(t.content.len() < 5200);
        assert!(t.content.contains("(output size limit reached); use offset="));
        assert_eq!(t.total, Some(1000));
    }

    #[test]
    fn utf16_reader_decodes() {
        let text = "héllo 日本 🎉\r\nline2\n";
        for le in [true, false] {
            let bytes: Vec<u8> = text
                .encode_utf16()
                .flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() })
                .collect();
            let mut r = Utf16Reader::new(&bytes[..], le);
            let mut s = String::new();
            r.read_to_string(&mut s).unwrap();
            assert_eq!(s, text);
        }
    }

    #[test]
    fn image_sniffing() {
        assert_eq!(sniff_image(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]).unwrap().0, "image/png");
        assert_eq!(sniff_image(b"GIF89a....").unwrap().0, "image/gif");
        assert!(sniff_image(b"BMW notes are here and long enough").is_none());
        let mut bmp = vec![0u8; 30];
        bmp[0] = b'B';
        bmp[1] = b'M';
        bmp[14] = 40;
        assert_eq!(sniff_image(&bmp).unwrap().0, "image/bmp");
    }
}
