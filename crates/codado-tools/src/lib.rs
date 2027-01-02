//! Built-in tools. PUBLIC API CONTRACT — the daemon compiles against these signatures.
//! Implementers may add items and private modules but must not change existing signatures.

pub mod access;
pub mod childenv;
pub mod ctx;
pub mod gitcmd;
pub mod privdir;
pub mod registry;
pub mod safety;
pub mod testing;
pub mod walk;

mod agents;
mod args;
mod ask_user;
pub mod browser;
pub mod desktop;
mod edit;
mod file_outline;
mod find_symbol;
mod fsutil;
mod git;
mod glob;
mod grep;
pub mod hints;
mod jobs;
pub mod jobjournal;
mod list;
mod heavy;
pub mod memguard;
pub mod lsp;
mod netguard;
mod perm;
mod process;
mod read;
mod shell;
pub mod ssh_front;
pub mod task;
pub mod canvas;
pub mod memory;
pub mod terminal;
mod text;
mod todo;
mod web_search;
mod webfetch;
mod write;

pub use access::{GitSettings, ToolPolicy, WalkFilter, comparable, is_network_path, is_secret_file, is_within, real_path};
pub use agents::{
    AGENT_TOOL_NAMES, AgentBoardTool, AgentDeleteTool, AgentManageTool, AgentMergeTool, AgentReadTool, AgentSendTool, AgentStopTool, AgentWaitTool,
};
pub use args::parse_tool_arguments;
pub use ask_user::AskUserTool;
pub use browser::{BrowserSettings, BrowserTool};
pub use desktop::{DesktopSettings, DesktopTool};
pub use ctx::{
    AGENTS_UNAVAILABLE, AgentBoardRequest, AgentManageAction, AgentManageRequest, AgentMergeRequest, AgentTargets, AgentReadRequest, AgentSendRequest, AgentWaitRequest, FileStatus, FileTimes, ImageTally, OutputSink, SubagentKind, FileEdit, FileHistory,
    SubagentRequest, SubagentRunner, ToolCtx, WaitUntil, resolve_path_as,
};
pub use edit::EditTool;
pub use file_outline::FileOutlineTool;
pub use find_symbol::FindSymbolTool;
pub use fsutil::lock_path;
pub use git::GitTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use jobs::{JobEvent, JobExit, JobInfo, JobKillTool, JobOutputTool, JobRegistry};
pub use list::ListTool;
pub use perm::{shell_pattern, shell_pattern_matches, shell_rule_covers};
pub use process::{ProcessTree, spawn_tree};
pub use read::ReadTool;
pub use registry::ToolRegistry;
pub use shell::ShellTool;
pub use task::TaskTool;
pub use canvas::CanvasTool;
pub use memory::{MemoryStore, MemoryTool};
pub use terminal::TerminalTool;
pub use text::truncate_middle;
pub use todo::TodoTool;
pub use web_search::{Engine as SearchEngine, SearchEndpoints, SearchKey, SearchRuntime, WebSearchTool, test_engine as test_search_engine};
pub use webfetch::WebFetchTool;
pub use write::WriteTool;

/// Unified diff of two LF texts as `write` and `edit` show it (at most `max_lines` lines), with
/// the number of lines added and removed.
pub fn text_diff(old: &str, new: &str, label: &str, max_lines: usize) -> (String, usize, usize) {
    let d = fsutil::unified_diff(old, new, label, max_lines);
    (d.unified, d.added, d.removed)
}

use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use codado_core::ToolOutput;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    /// Safe to auto-run and to run concurrently with other read-only tools.
    ReadOnly,
    /// Changes files or runs programs: permission-gated, run sequentially.
    Mutating,
}

/// What the permission prompt shows, and what `allow_always` remembers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionInfo {
    pub title: String,
    pub detail: String,
    /// Path for write/edit, command prefix for shell; `None` = cannot be remembered.
    pub pattern: Option<String>,
}

/// What a call sends over the network, for the permission layer (see [`Tool::network_target`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkTarget {
    /// The full normalized URL, shown to the user as is.
    pub url: String,
    /// What "allow always" remembers: `host`, or `host:port` for a non-default port. A call that may
    /// contact several hosts (`web_search`) lists them separated by spaces, which no host contains;
    /// it is approved when every one of them is.
    pub host: String,
    /// Why this call must be asked about every time, whatever was approved before: the URL
    /// carries a query string, fragment or credentials, or the host name is unusually long (all
    /// of which can smuggle data out).
    pub always_ask: Option<String>,
    /// Set when the destination policy will refuse the request (a private or local address): the
    /// prompt says so.
    pub blocked: Option<String>,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;

    fn kind(&self) -> ToolKind;

    /// The kind of this call, for the permission layer: [`Tool::kind`] unless the arguments make
    /// a read-only tool change something (`task` with a git worktree). `input` is normalized.
    fn kind_for(&self, input: &Value) -> ToolKind {
        let _ = input;
        self.kind()
    }

    /// Short UI label for a call, e.g. the path or the command. `input` may be invalid.
    fn title(&self, input: &Value) -> Option<String>;

    /// What the prompt shows for a call. Built from the same reading of the arguments as
    /// [`Tool::run`] (aliases, case variants and coercions applied), so the text always
    /// describes what will actually happen; the daemon passes the value [`Tool::normalize`]
    /// returned.
    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo;

    /// The call's arguments exactly as [`Tool::run`] will read them: canonical parameter names and
    /// coerced values. The daemon calls this once, before anything else looks at a call, and uses
    /// the result for the title, the permission decision, the prompt and `run`. `Err` (an
    /// actionable message for the model) when the arguments are invalid or ambiguous (two
    /// spellings of one parameter with different values); such a call is never approved or run.
    /// The default returns the input unchanged.
    fn normalize(&self, input: Value) -> Result<Value, String> {
        Ok(input)
    }

    /// Every file-system location this call names or acts on, resolved with [`ToolCtx::resolve`]
    /// (the same resolver `run` uses) but not yet through symlinks. `Some(empty)` when the tool
    /// does not touch files; `None` when the locations cannot be determined reliably, which makes
    /// the daemon ask (fail closed). The default recognizes the usual path parameter names.
    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        access::generic_target_paths(input, ctx)
    }

    /// The network destination of this call, for tools that send data to other machines. The
    /// daemon asks once per host (and always for URLs that can carry data) outside `auto` mode.
    /// `None` for tools that stay on this machine (the default).
    fn network_target(&self, input: &Value, ctx: &ToolCtx) -> Option<NetworkTarget> {
        let _ = (input, ctx);
        None
    }

    /// Never panics; failures are `ToolOutput { is_error: true }` with an actionable message.
    /// Must return promptly after `ctx.cancel` fires (killing any child processes).
    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput;
}
