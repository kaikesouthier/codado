//! Language-server diagnostics after edits, the daemon's side (docs/LSP_PLAN.md): after a
//! successful `edit` or `write` the file's server checks it and its verdict joins the tool output
//! (`metadata.diagnostics` for the clients); a read in a session that can edit warms the server up.
//! Trust: every workspace in `auto` mode, otherwise the folders in `[lsp] trusted_dirs`.

use codado_core::{PermissionMode, ToolOutput};
use codado_tools::lsp::{CheckRequest, LspManager};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

/// The file a completed call changed or read, from its metadata.
fn path_of(output: &ToolOutput) -> Option<PathBuf> {
    output.metadata.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// After a successful `edit` or `write`: appends the server's verdict on the file. Returns at
/// once when `stop` fires (the turn was stopped or steered).
pub(crate) async fn after_edit(lsp: &LspManager, output: &mut ToolOutput, cwd: &Path, mode: PermissionMode, stop: &CancellationToken) {
    let Some(path) = path_of(output) else { return };
    let meta = &output.metadata;
    let created = meta.get("created").and_then(Value::as_bool) == Some(true);
    let count = |k: &str| meta.get(k).and_then(Value::as_u64).unwrap_or(0);
    if !created && count("added") == 0 && count("removed") == 0 {
        // `write` of the content the file already had.
        return;
    }
    let req = CheckRequest { path: &path, cwd, trust_all: mode == PermissionMode::Auto, created, cancel: stop.child_token() };
    let Some(report) = lsp.check(req).await else { return };
    if let Some(text) = report.model_text(cwd, lsp.config().warnings) {
        output.content.push_str("\n\n");
        output.content.push_str(&text);
    }
    if output.metadata.is_object() {
        output.metadata["diagnostics"] = report.metadata(cwd);
    }
}

/// After a successful `read` in a session that can edit: the file's server starts (if need be)
/// and opens the file, in the background.
pub(crate) fn after_read(lsp: &LspManager, output: &ToolOutput, cwd: &Path, mode: PermissionMode) {
    if mode == PermissionMode::ReadOnly {
        return;
    }
    if let Some(path) = path_of(output) {
        lsp.warm(&path, cwd, mode == PermissionMode::Auto);
    }
}
