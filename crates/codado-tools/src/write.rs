//! `write` tool: create or replace a whole file, keeping the existing encoding and line endings.

use crate::access::network_path_error;
use crate::args::{normalize_args, parse_args};
use crate::ctx::{FileEdit, Stamp};
use crate::fsutil::{
    DiffSummary, LineEnding, TextEncoding, count_lines, decode_text, detect_line_ending, display_relative,
    encode_rewrite, human_size, lock_path, to_lf, unified_diff, with_line_ending,
};
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct WriteTool;

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}

const ALIASES: &[(&str, &str)] = &[
    ("file_path", "path"),
    ("file", "path"),
    ("filename", "path"),
    ("text", "content"),
    ("contents", "content"),
    ("data", "content"),
    ("body", "content"),
];

/// Diff lines kept in tool metadata.
pub(crate) const META_DIFF_LINES: usize = 400;
/// Diff lines shown in a permission prompt.
pub(crate) const PROMPT_DIFF_LINES: usize = 80;
/// Files larger than this get no diff preview in permission prompts.
pub(crate) const PREVIEW_MAX_BYTES: u64 = 2 * 1024 * 1024;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File to create or overwrite: absolute, or relative to the working directory"},
            "content": {"type": "string", "description": "The complete new content of the file"}
        },
        "required": ["path", "content"],
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write".to_owned(),
            description: "Create a file, or replace the entire content of an existing one. Missing parent \
                directories are created. Overwriting an existing file requires that you read it earlier in \
                this session and that it has not changed since. To change part of a file, use edit instead \
                (cheaper and safer). An existing file keeps its line endings (LF or CRLF) and encoding \
                (BOM, UTF-16, or Windows-1252 for files that are not UTF-8); write plain \\n newlines in content."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        path_of(input)
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        // The same reading of the arguments `run` applies: aliases, key spellings, coercions.
        let Some(args) = parsed(input) else { return unreadable("Write", input) };
        let abs = ctx.resolve(&args.path);
        let label = display_relative(&abs, &ctx.cwd);
        let content = &args.content;
        let detail = match preview_existing(&abs) {
            Preview::Missing => format!(
                "Create {} ({} lines, {})",
                abs.display(),
                count_lines(content),
                human_size(content.len() as u64)
            ),
            Preview::Text(old) => {
                let d = unified_diff(&to_lf(&old), &to_lf(content), &label, PROMPT_DIFF_LINES);
                format!("Overwrite {}: +{} -{} lines\n{}", abs.display(), d.added, d.removed, d.unified)
            }
            Preview::Unavailable(why) => format!("Overwrite {} ({why})", abs.display()),
        };
        PermissionInfo { title: format!("Write {}", args.path), detail, pattern: Some(abs.display().to_string()) }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<WriteArgs>("write", input, &schema(), ALIASES)
    }

    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(vec![ctx.resolve(&parsed(input)?.path)])
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: WriteArgs = match parse_args("write", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        if args.path.trim().is_empty() {
            return ToolOutput::error("Error: `path` is empty. Pass the file to write.");
        }
        let path = ctx.resolve(&args.path);
        if crate::is_network_path(&path) {
            return ToolOutput::error(network_path_error(&path));
        }
        if path.is_dir() {
            return ToolOutput::error(format!("Error: {} is a directory; pass a file path.", path.display()));
        }
        let _guard = lock_path(&path).await;
        if let Err(msg) = ctx.files.check_writable(&path) {
            return ToolOutput::error(msg);
        }
        let label = display_relative(&path, &ctx.cwd);
        let p = path.clone();
        let result = tokio::task::spawn_blocking(move || write_blocking(&p, &args.content, &label)).await;
        let res = match result {
            Ok(Ok(r)) => r,
            Ok(Err(msg)) => return ToolOutput::error(msg),
            Err(e) => return ToolOutput::error(format!("Error: writing {} failed unexpectedly: {e}", path.display())),
        };
        ctx.files.record_stamp(&path, res.stamp);
        let mut res = res;
        if let (Some(history), Some(edit)) = (&ctx.history, res.edit.take()) {
            history.record(edit).await;
        }
        let mut out = res.into_output(&path);
        out.content.push_str(crate::canvas::reminder(&ctx.session_id, &path));
        out
    }
}

/// The file a possibly incomplete call names, read with the same aliases as `run`.
fn path_of(input: &Value) -> Option<String> {
    crate::args::repaired(input, &schema(), ALIASES).get("path").and_then(Value::as_str).map(str::to_owned)
}

/// The call's arguments as `run` reads them, or `None` when they are not valid.
fn parsed(input: &Value) -> Option<WriteArgs> {
    parse_args::<WriteArgs>("write", input.clone(), &schema(), ALIASES).ok()
}

/// The prompt for a call whose arguments cannot be read (the daemon never gets this far: it
/// rejects such calls first): the raw arguments, so nothing is hidden.
pub(crate) fn unreadable(verb: &str, input: &Value) -> PermissionInfo {
    let raw = serde_json::to_string_pretty(input).unwrap_or_default();
    PermissionInfo { title: format!("{verb} (unreadable arguments)"), detail: raw, pattern: None }
}

pub(crate) enum Preview {
    Missing,
    Text(String),
    Unavailable(String),
}

/// Current content of `path` for a permission-prompt preview (small text files only).
pub(crate) fn preview_existing(path: &Path) -> Preview {
    if crate::is_network_path(path) || crate::is_network_path(&crate::real_path(path)) {
        // Looking at it (or at a link's network target) would contact the remote machine, before
        // anyone approved anything.
        return Preview::Unavailable("network path".to_owned());
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return Preview::Missing;
    };
    if meta.len() > PREVIEW_MAX_BYTES {
        return Preview::Unavailable(format!("{}, too large to preview", human_size(meta.len())));
    }
    match std::fs::read(path) {
        Ok(bytes) => {
            if crate::fsutil::detect_bom(&bytes).is_none() && bytes.contains(&0) {
                return Preview::Unavailable("binary file".to_owned());
            }
            Preview::Text(decode_text(&bytes).text)
        }
        Err(e) => Preview::Unavailable(e.to_string()),
    }
}

pub(crate) struct FileChange {
    pub created: bool,
    pub unchanged: bool,
    pub lines: usize,
    pub bytes: usize,
    pub diff: DiffSummary,
    pub notes: Vec<String>,
    /// Stamp of the bytes now on disk, as written (see [`Stamp::for_written`]).
    pub stamp: Option<Stamp>,
    /// The change for the session's file history; `None` when nothing was written.
    pub edit: Option<FileEdit>,
}

impl FileChange {
    pub(crate) fn metadata(&self, path: &Path) -> Value {
        json!({
            "path": path.display().to_string(),
            "diff": self.diff.unified,
            "added": self.diff.added,
            "removed": self.diff.removed,
            "created": self.created,
        })
    }

    fn into_output(self, path: &Path) -> ToolOutput {
        let mut msg = if self.unchanged {
            format!("{} already had exactly this content; nothing changed.", path.display())
        } else if self.created {
            format!("Created {} ({} lines, {}).", path.display(), self.lines, human_size(self.bytes as u64))
        } else {
            format!(
                "Wrote {} ({} lines): +{} -{} lines.",
                path.display(),
                self.lines,
                self.diff.added,
                self.diff.removed
            )
        };
        for note in &self.notes {
            msg.push(' ');
            msg.push_str(note);
        }
        ToolOutput::ok(msg).with_metadata(self.metadata(path))
    }
}

pub(crate) fn io_write_error(path: &Path, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => format!(
            "Error: permission denied writing {} (read-only, or locked by another program such as an editor).",
            path.display()
        ),
        _ => format!("Error: cannot write {}: {e}", path.display()),
    }
}

pub(crate) fn ensure_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Error: cannot create directory {}: {e}", parent.display()))?;
    }
    Ok(())
}

fn write_blocking(path: &Path, content: &str, label: &str) -> Result<FileChange, String> {
    let existing = match std::fs::read(path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("Error: cannot read existing {}: {e}", path.display())),
    };
    let mut notes = Vec::new();
    let (old_lf, final_text, bytes) = match &existing {
        None => (String::new(), content.to_owned(), content.as_bytes().to_vec()),
        Some(bytes) => {
            let binary = crate::fsutil::detect_bom(bytes).is_none() && bytes.contains(&0);
            if binary {
                notes.push("(replaced a binary file)".to_owned());
                (String::new(), content.to_owned(), content.as_bytes().to_vec())
            } else {
                let decoded = decode_text(bytes);
                let text = if decoded.text.contains('\n') {
                    let ending = detect_line_ending(&decoded.text);
                    let converted = with_line_ending(content, ending);
                    if converted != content && ending == LineEnding::Crlf {
                        notes.push("(kept the file's CRLF line endings)".to_owned());
                    } else if converted != content {
                        notes.push("(kept the file's LF line endings)".to_owned());
                    }
                    converted
                } else {
                    content.to_owned()
                };
                // In the file's own encoding; never U+FFFD over bytes that could not be decoded.
                let out = encode_rewrite(&decoded, &text).map_err(|e| e.message(path, "nothing was written"))?;
                if decoded.mixed.is_some() {
                    notes.push(
                        "(the file is not entirely valid UTF-8: lines you did not change kept their original \
                         bytes, changed lines were saved as UTF-8)"
                            .to_owned(),
                    );
                } else if decoded.encoding != TextEncoding::Utf8 {
                    notes.push(format!("(kept {} encoding)", decoded.encoding.label()));
                }
                (to_lf(&decoded.text), text, out)
            }
        }
    };
    let unchanged = existing.as_deref() == Some(bytes.as_slice());
    if !unchanged {
        ensure_parent(path)?;
        std::fs::write(path, &bytes).map_err(|e| io_write_error(path, &e))?;
    }
    let stamp = Stamp::for_written(path, &bytes);
    let new_lf = to_lf(&final_text);
    let diff = unified_diff(&old_lf, &new_lf, label, META_DIFF_LINES);
    let created = existing.is_none();
    let len = bytes.len();
    let edit = (!unchanged).then(|| FileEdit { path: path.to_path_buf(), before: existing, after: bytes });
    Ok(FileChange { created, unchanged, lines: count_lines(&final_text), bytes: len, diff, notes, stamp, edit })
}
