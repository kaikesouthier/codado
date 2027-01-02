use crate::access::ToolPolicy;
use crate::fsutil::{normalize_lexically, path_key};
use crate::jobs::JobRegistry;
use async_trait::async_trait;
use codado_core::blob::BlobStore;
use codado_core::config::{Limits, ShellConfig};
use codado_core::{SessionId, ToolOutput};
use std::collections::HashMap;
use std::fs::Metadata;
use std::hash::Hasher;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// What an agent may do (`task` tool): `explore` has read-only tools only (`read`, `grep`,
/// `glob`, `list`, `webfetch`...), `general` every tool.
pub use codado_core::protocol::AgentKind as SubagentKind;

/// Normalized request passed from the `task` tool to the daemon's agent runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentRequest {
    /// The plain kind; what `type_name` names may be another.
    pub kind: SubagentKind,
    /// `kind` as the call has it when it is not plainly `explore` or `general`: an agent type, or
    /// another word for one of the two (the runner knows the types).
    pub type_name: Option<String>,
    pub description: String,
    pub prompt: String,
    /// An agent of this session to continue instead of starting one (the old `session_id`
    /// argument): `prompt` is sent to it like `agent_send` does.
    pub session_id: Option<String>,
    /// Wait for the agent's report (interruptible by the user) instead of returning at once.
    pub wait: bool,
    /// `provider/model` for the agent instead of the session's own model.
    pub model: Option<String>,
    /// `context: "summary"`: the agent starts with a summary of this session's conversation ahead
    /// of the prompt instead of a blank context. Ignored when continuing an agent.
    pub share_context: bool,
    /// `worktree`: the agent works in a git worktree of its own (`None`: the session's default,
    /// `set_agent_options`). Ignored for `explore` agents and when continuing an agent.
    pub worktree: Option<bool>,
    /// `carry_changes`: the lead's uncommitted changes are copied into the worktree.
    pub carry_changes: bool,
}

/// `agent_merge`: what to do with the git worktrees of some of the session's agents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentMergeRequest {
    pub targets: AgentTargets,
    pub action: codado_core::protocol::WorktreeAction,
}

/// `agent_board`: read the group's board, or post on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentBoardRequest {
    /// Posts after `since` (a seq), at most `limit`.
    Read { since: Option<u64>, limit: usize },
    Post { text: String },
}

/// `agent_read`: one agent's progress, or (without `agent_id`) every agent of the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentReadRequest {
    pub agent_id: Option<String>,
    /// Only messages after this cursor (the `next` of an earlier read).
    pub since: Option<u64>,
    /// At most this many messages.
    pub limit: usize,
}

/// `agent_send`: a message for one agent of the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSendRequest {
    pub agent_id: String,
    pub message: String,
    /// Steered into its running turn (`true`) or queued for after it; an idle agent starts a turn
    /// either way.
    pub steer: bool,
}

/// When `agent_wait` returns, besides a timeout or a message from the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitUntil {
    /// As soon as one of the agents has finished.
    Any,
    /// Once all of them have.
    All,
}

/// `agent_wait`: waits for agents of the session to finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentWaitRequest {
    /// Empty: every agent of the session that is running now.
    pub agent_ids: Vec<String>,
    pub until: WaitUntil,
    pub timeout_secs: u64,
}

/// What `agent_manage` does to one of the session's own agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentManageAction {
    /// Its whole conversation leaves its context (the user can restore it): a fresh start for the
    /// next task `agent_send` gives it.
    Clear,
    /// Its conversation is summarized to free context.
    Compact,
    /// Out of the user's session list (kept, searchable).
    Archive,
    /// Back into the list.
    Unarchive,
}

impl AgentManageAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Compact => "compact",
            Self::Archive => "archive",
            Self::Unarchive => "unarchive",
        }
    }
}

/// Which of the session's own agents an `agent_manage` or `agent_delete` call is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentTargets {
    /// These agents, as the model named them (the runner checks each is the caller's own).
    Ids(Vec<String>),
    /// Every finished agent the session (or its agents) started; running ones, and ones with a
    /// running agent below them, are left alone.
    AllFinished,
}

/// `agent_manage`: an action on some of the session's own agents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentManageRequest {
    pub targets: AgentTargets,
    pub action: AgentManageAction,
}

/// Callback implemented by `codado-daemon` so the agent tools (`task`, `agent_read`,
/// `agent_send`, `agent_wait`, `agent_stop`) can reach the session's agents (child sessions)
/// without creating a crate dependency cycle. The methods other than `run_subagent` default to
/// an error, for runners that only start agents (tests).
#[async_trait]
pub trait SubagentRunner: Send + Sync {
    /// `task`: starts an agent (or continues one, see [`SubagentRequest::session_id`]).
    async fn run_subagent(&self, req: SubagentRequest, ctx: ToolCtx) -> ToolOutput;

    async fn read_agent(&self, req: AgentReadRequest, ctx: ToolCtx) -> ToolOutput {
        let _ = (req, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }

    async fn send_agent(&self, req: AgentSendRequest, ctx: ToolCtx) -> ToolOutput {
        let _ = (req, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }

    async fn wait_agents(&self, req: AgentWaitRequest, ctx: ToolCtx) -> ToolOutput {
        let _ = (req, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }

    async fn stop_agent(&self, agent_id: String, ctx: ToolCtx) -> ToolOutput {
        let _ = (agent_id, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }

    async fn manage_agent(&self, req: AgentManageRequest, ctx: ToolCtx) -> ToolOutput {
        let _ = (req, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }

    async fn delete_agent(&self, targets: AgentTargets, ctx: ToolCtx) -> ToolOutput {
        let _ = (targets, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }

    /// What an `agent_merge` of these agents is about, a line each, for the user who is asked. The
    /// call then takes no agent of `all` that is not among them.
    fn merge_lines(&self, targets: &AgentTargets) -> Vec<String> {
        let _ = targets;
        Vec::new()
    }

    async fn merge_agent(&self, req: AgentMergeRequest, ctx: ToolCtx) -> ToolOutput {
        let _ = (req, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }

    async fn board(&self, req: AgentBoardRequest, ctx: ToolCtx) -> ToolOutput {
        let _ = (req, ctx);
        ToolOutput::error(AGENTS_UNAVAILABLE)
    }
}

/// One change `write` or `edit` made to a file: its whole content before and what the tool wrote.
/// The daemon keeps it so the user can rewind the file (docs/CHECKPOINTS_PLAN.md).
pub struct FileEdit {
    /// As the tool resolved it.
    pub path: PathBuf,
    /// `None`: the file did not exist.
    pub before: Option<Vec<u8>>,
    pub after: Vec<u8>,
}

/// Where `write` and `edit` report the changes they made (see [`FileEdit`]). Called once per change
/// that happened, after the write, while the tool still holds the path's lock, so a path's changes
/// arrive in the order they were made. A change that did not happen (an error, identical content)
/// is not reported. Recording never fails the call: an implementation logs its own errors.
#[async_trait]
pub trait FileHistory: Send + Sync {
    async fn record(&self, edit: FileEdit);
}

/// What the agent tools answer where no session can start or reach agents.
pub const AGENTS_UNAVAILABLE: &str = "Error: agents are not available in this context (an agent cannot start or manage agents of its own here). Complete the work directly with your tools.";

/// Everything a tool run may use. Cheap to clone.
#[derive(Clone)]
pub struct ToolCtx {
    pub session_id: SessionId,
    pub cwd: PathBuf,
    pub cancel: CancellationToken,
    /// Fires when the user steers the session while the call runs ("Steer now"): a call that can
    /// go on without the turn (a shell command) moves to a background job and returns, so the
    /// session answers the user now. Never fires outside a turn.
    pub detach: CancellationToken,
    /// Fires when a message of the user joins the turn, "Steer now" or not: a call that only waits
    /// (`job_output`) returns, as nothing is lost by it. A command is left alone.
    pub wait_over: CancellationToken,
    /// Live output chunks (shell, task) shown in the UI while the tool runs.
    pub output: OutputSink,
    /// Per-session read timestamps for stale-write detection.
    pub files: Arc<FileTimes>,
    pub blobs: Arc<dyn BlobStore>,
    pub limits: Limits,
    pub jobs: Arc<JobRegistry>,
    pub shell: ShellConfig,
    /// Whether the session's model accepts images (read returns image attachments if so).
    pub supports_images: bool,
    /// Protected locations and the `webfetch` destination settings (see [`ToolPolicy`]).
    pub policy: Arc<ToolPolicy>,
    /// Agent runner provided by the daemon (`None` in sessions that may not start agents and in
    /// standalone tool tests).
    pub subagent: Option<Arc<dyn SubagentRunner>>,
    /// User note or answer (e.g. from permission response / ask_user).
    pub user_note: Option<String>,
    /// The session's permission mode when the call was approved (the `browser` tool stops a call
    /// whose page wanders onto a site it was not approved for, except in auto mode).
    pub mode: codado_core::PermissionMode,
    /// Keeps what `write` and `edit` replace, for rewinding (`None`: nothing is kept).
    pub history: Option<Arc<dyn FileHistory>>,
    /// The notes the `memory` tool keeps (`None`: the user turned them off).
    pub memory: Option<crate::memory::MemoryStore>,
    /// The images of the conversation the model is sent, as the call started (filled for
    /// `desktop` calls): `desktop` sends only the changed part of a window while the full image
    /// that part belongs to is surely still among them.
    pub images: ImageTally,
}

/// Image attachments in the part of a conversation the model is sent: how many, and about how
/// many bytes of base64 they take in a request. Grows as images come in; a conversation cut short
/// (compaction, removed messages) has fewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageTally {
    pub count: u64,
    pub bytes: u64,
}

impl ImageTally {
    /// Counts one more image of `size` bytes (in a request, base64: 4 bytes for every 3).
    pub fn add(&mut self, size: u64) {
        self.count += 1;
        self.bytes += size.div_ceil(3) * 4;
    }
}

impl ToolCtx {
    /// Resolves `p` against the session cwd (absolute paths pass through).
    ///
    /// Also accepts what models commonly send: surrounding quotes, `~` for the home
    /// directory, `file://` URLs and, on Windows, Git Bash / WSL style drive paths
    /// (`/c/Users/...`, `/mnt/c/...`). `.` and `..` are resolved lexically.
    ///
    /// When the shell tool runs Git Bash (the Windows default), `/tmp` and `~` mean what they
    /// mean there (the user's temp directory and `$HOME`), so a file the shell wrote to `/tmp`
    /// is found under the same path, and the other way round.
    pub fn resolve(&self, p: &str) -> PathBuf {
        resolve_path_as(&self.cwd, p, crate::shell::uses_msys_paths(&self.shell))
    }
}

/// [`ToolCtx::resolve`] for an explicit cwd; `msys` makes `/tmp` and `~` follow Git Bash
/// (Windows only).
pub fn resolve_path_as(cwd: &Path, p: &str, msys: bool) -> PathBuf {
    let msys = msys && cfg!(windows);
    let mut s = p.trim();
    for q in ['"', '\'', '`'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            s = s[1..s.len() - 1].trim();
        }
    }
    if let Some(rest) = s.strip_prefix("file://") {
        s = rest;
        if cfg!(windows) && s.len() >= 3 && s.starts_with('/') && s.as_bytes()[2] == b':' {
            s = &s[1..];
        }
    }
    if s.is_empty() {
        return normalize_lexically(cwd);
    }
    let expanded: PathBuf = if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
        match home_dir(msys) {
            Some(home) if s.len() > 2 => home.join(&s[2..]),
            Some(home) => home,
            None => PathBuf::from(s),
        }
    } else if msys && let Some(tmp) = msys_tmp_path(s) {
        tmp
    } else if let Some(drive) = msys_drive_path(s) {
        drive
    } else {
        PathBuf::from(s)
    };
    let joined = if expanded.is_absolute() { expanded } else { cwd.join(expanded) };
    normalize_lexically(&joined)
}

/// The home directory: `$HOME` under Git Bash when set (bash uses it for `~`), else the
/// platform's (`USERPROFILE` on Windows).
fn home_dir(msys: bool) -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if msys && let Some(home) = var("HOME") {
        let s = home.to_string_lossy();
        if let Some(p) = msys_drive_path(&s) {
            return Some(p);
        }
        let p = PathBuf::from(&home);
        if p.is_absolute() {
            return Some(p);
        }
    }
    var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// `/tmp` or `/tmp/...` → the user's temp directory, which Git Bash mounts as `/tmp`
/// (`none /tmp usertemp` in Git's `/etc/fstab`).
fn msys_tmp_path(s: &str) -> Option<PathBuf> {
    let rest = s.strip_prefix("/tmp")?;
    if !(rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\')) {
        return None;
    }
    let tail = rest.trim_start_matches(['/', '\\']).replace('/', "\\");
    let tmp = std::env::temp_dir();
    Some(if tail.is_empty() { tmp } else { tmp.join(tail) })
}

/// `/c/Users/x` or `/mnt/c/Users/x` → `C:\Users\x` (Windows only).
fn msys_drive_path(s: &str) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let rest = s.strip_prefix("/mnt/").or_else(|| s.strip_prefix('/'))?;
    let mut chars = rest.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let after = chars.as_str();
    if !(after.is_empty() || after.starts_with('/')) {
        return None;
    }
    let tail = after.trim_start_matches('/').replace('/', "\\");
    Some(PathBuf::from(format!("{}:\\{}", drive.to_ascii_uppercase(), tail)))
}

#[derive(Clone, Default)]
pub struct OutputSink(Option<mpsc::UnboundedSender<String>>);

impl OutputSink {
    pub fn new(tx: mpsc::UnboundedSender<String>) -> Self {
        Self(Some(tx))
    }

    pub fn none() -> Self {
        Self(None)
    }

    pub fn send(&self, chunk: impl Into<String>) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(chunk.into());
        }
    }

    /// True when chunks go somewhere (lets producers skip work otherwise).
    pub fn is_active(&self) -> bool {
        self.0.as_ref().is_some_and(|tx| !tx.is_closed())
    }
}

/// Files up to this size also get a content hash. It is what decides whether such a file changed:
/// a file that was merely touched is not reported as modified, and a same-length change that
/// kept the mtime (writes within one timer tick) is not missed.
pub(crate) const HASH_LIMIT: u64 = 8 * 1024 * 1024;

/// What the session knows about one file: its metadata and, for small files, a hash of the exact
/// bytes the model saw (read) or produced (write/edit).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Stamp {
    mtime: Option<SystemTime>,
    len: u64,
    hash: Option<u64>,
}

impl Stamp {
    /// A stamp for content that is known to differ from what is on disk now (the file changed
    /// while it was being read): the next status check reports the file as modified.
    pub(crate) const STALE: Stamp = Stamp { mtime: None, len: u64::MAX, hash: None };

    /// The stamp for a read of the file whose metadata (taken from the open handle *before*
    /// reading) is `meta`. `complete` holds the number of bytes read to the end of the file and
    /// their hash (when the file is small enough to hash); `None` when the read stopped early.
    pub(crate) fn for_read(meta: &Metadata, complete: Option<(u64, Option<u64>)>) -> Stamp {
        let mtime = meta.modified().ok();
        match complete {
            // The file grew or shrank while it was read: what the model saw matches no version.
            Some((read, _)) if read != meta.len() => Stamp::STALE,
            Some((_, Some(hash))) if meta.len() <= HASH_LIMIT => Stamp { mtime, len: meta.len(), hash: Some(hash) },
            _ => Stamp { mtime, len: meta.len(), hash: None },
        }
    }

    /// The stamp for `bytes` just written to `path`. If someone else changed the file in the
    /// meantime, the hash (of our bytes) will not match it and the change is reported.
    pub(crate) fn for_written(path: &Path, bytes: &[u8]) -> Option<Stamp> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.len() != bytes.len() as u64 {
            return Some(Stamp::STALE);
        }
        let hash = (meta.len() <= HASH_LIMIT).then(|| {
            let mut h = ContentHasher::new();
            h.update(bytes);
            h.finish()
        });
        Some(Stamp { mtime: meta.modified().ok(), len: meta.len(), hash })
    }
}

/// Streaming content hash. Chunking does not matter: feeding the bytes in pieces gives the same
/// result as feeding them at once.
pub(crate) struct ContentHasher(std::hash::DefaultHasher);

impl ContentHasher {
    pub(crate) fn new() -> Self {
        Self(std::hash::DefaultHasher::new())
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        self.0.write(bytes);
    }

    pub(crate) fn finish(&self) -> u64 {
        self.0.finish()
    }
}

/// What the session knows about a file relative to its on-disk state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    /// Does not exist on disk.
    Missing,
    /// Exists but this session never read (or wrote) it.
    NotRead,
    /// Read before and unchanged since.
    Unchanged,
    /// Read before but changed on disk since.
    Modified,
}

/// Tracks (mtime, len) of files as last read by the model, per session.
#[derive(Default)]
pub struct FileTimes {
    stamps: Mutex<HashMap<PathBuf, Stamp>>,
    /// Where they are kept across restarts of the daemon: the outputs root and the session.
    saved: Option<(PathBuf, String)>,
}

/// One line of the saved file; the last one about a path counts. No stamp: forgotten.
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedStamp {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stamp: Option<Stamp>,
}

/// In the session's saved-output directory, so it goes when the session does.
const SAVED_STAMPS: &str = "read-files.jsonl";

impl FileTimes {
    pub fn new() -> Self {
        Self::default()
    }

    /// The stamps of `session`, kept under `outputs_root` so that a restart of the daemon does not
    /// make the model read every file again. Without a readable file it starts empty.
    pub fn saved_in(outputs_root: &Path, session: &str) -> Self {
        let mut stamps = HashMap::new();
        let mut lines = 0;
        let text = std::fs::read_to_string(outputs_root.join(session).join(SAVED_STAMPS)).unwrap_or_default();
        // A line cut off by a crash is skipped.
        for s in text.lines().filter_map(|l| serde_json::from_str::<SavedStamp>(l).ok()) {
            lines += 1;
            match s.stamp {
                Some(stamp) => stamps.insert(s.path, stamp),
                None => stamps.remove(&s.path),
            };
        }
        let ft = Self { stamps: Mutex::new(stamps), saved: Some((outputs_root.to_path_buf(), session.to_owned())) };
        let map = ft.lock();
        if lines > 200 && lines > 2 * map.len() {
            ft.save(map.iter().map(|(p, s)| (p.as_path(), Some(*s))), true);
        }
        drop(map);
        ft
    }

    /// Best effort: without it the model reads the file once more after a restart.
    fn save<'a>(&self, stamps: impl Iterator<Item = (&'a Path, Option<Stamp>)>, all: bool) {
        use std::io::Write;
        let Some((root, session)) = &self.saved else { return };
        let mut text = String::new();
        for (path, stamp) in stamps {
            if let Ok(line) = serde_json::to_string(&SavedStamp { path: path.to_path_buf(), stamp }) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        let saved = crate::privdir::ensure_session_outputs_dir(root, session).and_then(|dir| {
            let file = dir.join(SAVED_STAMPS);
            if all {
                let new = dir.join(format!("{SAVED_STAMPS}.new"));
                std::fs::write(&new, &text)?;
                return std::fs::rename(&new, &file);
            }
            std::fs::OpenOptions::new().create(true).append(true).open(file)?.write_all(text.as_bytes())
        });
        if let Err(e) = saved {
            tracing::debug!("could not save which files were read: {e}");
        }
    }

    fn insert(&self, key: PathBuf, stamp: Stamp) {
        let mut map = self.lock();
        if map.get(&key) != Some(&stamp) {
            self.save(std::iter::once((key.as_path(), Some(stamp))), false);
            map.insert(key, stamp);
        }
    }

    /// Records the current on-disk stamp of `path`. The built-in tools record the stamp of the
    /// exact bytes they read or wrote instead ([`FileTimes::record_stamp`]), so a change landing
    /// between their I/O and the stamp is never mistaken for something the model saw.
    pub fn record(&self, path: &Path) {
        let Ok(meta) = std::fs::metadata(path) else {
            self.forget(path);
            return;
        };
        let stamp = Stamp {
            mtime: meta.modified().ok(),
            len: meta.len(),
            hash: content_hash(path, &meta),
        };
        self.insert(path_key(path), stamp);
    }

    /// Records `stamp` for `path` (`None`: the file is gone, forget it).
    pub(crate) fn record_stamp(&self, path: &Path, stamp: Option<Stamp>) {
        match stamp {
            Some(s) => {
                self.insert(path_key(path), s);
            }
            None => self.forget(path),
        }
    }

    /// Drops what is known about `path` (e.g. after it was deleted).
    pub fn forget(&self, path: &Path) {
        let key = path_key(path);
        let mut map = self.lock();
        if map.remove(&key).is_some() {
            self.save(std::iter::once((key.as_path(), None)), false);
        }
    }

    /// Ok if the file does not exist, or was read before and is unchanged since.
    /// Err(message for the model) otherwise.
    pub fn check_writable(&self, path: &Path) -> Result<(), String> {
        match self.status(path) {
            FileStatus::Missing | FileStatus::Unchanged => Ok(()),
            FileStatus::NotRead => Err(format!(
                "Error: {} already exists and has not been read in this session. Read it first \
                 (read tool) so you know its current content, then retry.",
                path.display()
            )),
            FileStatus::Modified => Err(format!(
                "Error: {} was modified on disk since you last read it (by the user, a formatter or \
                 a command). Read it again before changing it, so those changes are not lost.",
                path.display()
            )),
        }
    }

    pub fn status(&self, path: &Path) -> FileStatus {
        let Ok(meta) = std::fs::metadata(path) else {
            return FileStatus::Missing;
        };
        let key = path_key(path);
        let Some(recorded) = self.lock().get(&key).copied() else {
            return FileStatus::NotRead;
        };
        if recorded.len != meta.len() {
            return FileStatus::Modified;
        }
        let mtime = meta.modified().ok();
        let same_mtime = recorded.mtime.is_some() && recorded.mtime == mtime;
        // The content hash, when there is one, decides: mtime has a coarse resolution (a
        // same-length rewrite within one tick keeps it) and touching a file changes it.
        let unchanged = match recorded.hash.map(|h| (h, content_hash(path, &meta))) {
            Some((h, Some(now))) => h == now,
            Some((_, None)) | None => same_mtime,
        };
        if !unchanged {
            return FileStatus::Modified;
        }
        if !same_mtime {
            self.lock().insert(key, Stamp { mtime, ..recorded });
        }
        FileStatus::Unchanged
    }

    /// Whether the session has a stamp for `path` (regardless of staleness).
    pub fn was_read(&self, path: &Path) -> bool {
        self.lock().contains_key(&path_key(path))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Stamp>> {
        self.stamps.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn content_hash(path: &Path, meta: &Metadata) -> Option<u64> {
    if !meta.is_file() || meta.len() > HASH_LIMIT {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = ContentHasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_variants() {
        let cwd = if cfg!(windows) { PathBuf::from(r"C:\work\proj") } else { PathBuf::from("/work/proj") };
        assert_eq!(resolve_path(&cwd, "src/main.rs"), cwd.join("src").join("main.rs"));
        assert_eq!(resolve_path(&cwd, "./a/../b.txt"), cwd.join("b.txt"));
        assert_eq!(resolve_path(&cwd, "\"quoted.txt\""), cwd.join("quoted.txt"));
        assert_eq!(resolve_path(&cwd, ""), cwd);
        assert_eq!(resolve_path(&cwd, "."), cwd);
        #[cfg(windows)]
        {
            assert_eq!(resolve_path(&cwd, "/c/Users/x y/f.txt"), PathBuf::from(r"C:\Users\x y\f.txt"));
            assert_eq!(resolve_path(&cwd, "/mnt/d/data"), PathBuf::from(r"D:\data"));
            assert_eq!(resolve_path(&cwd, "/d"), PathBuf::from(r"D:\"));
            assert_eq!(resolve_path(&cwd, r"D:\abs\file.rs"), PathBuf::from(r"D:\abs\file.rs"));
            assert_eq!(resolve_path(&cwd, "D:/abs/./file.rs"), PathBuf::from(r"D:\abs\file.rs"));
            assert_eq!(resolve_path(&cwd, "file:///C:/x/y.txt"), PathBuf::from(r"C:\x\y.txt"));
            assert_eq!(resolve_path(&cwd, "/src/x"), PathBuf::from(r"C:\src\x"));
        }
        #[cfg(unix)]
        {
            assert_eq!(resolve_path(&cwd, "/etc/hosts"), PathBuf::from("/etc/hosts"));
            assert_eq!(resolve_path(&cwd, "file:///etc/hosts"), PathBuf::from("/etc/hosts"));
        }
        if let Some(home) = home_dir(false) {
            assert_eq!(resolve_path(&cwd, "~/x"), home.join("x"));
        }
    }

    fn resolve_path(cwd: &Path, p: &str) -> PathBuf {
        resolve_path_as(cwd, p, false)
    }

    #[test]
    fn git_bash_tmp_is_the_temp_dir() {
        let cwd = if cfg!(windows) { PathBuf::from(r"C:\work\proj") } else { PathBuf::from("/work/proj") };
        let tmp = normalize_lexically(&std::env::temp_dir());
        if cfg!(windows) {
            assert_eq!(resolve_path_as(&cwd, "/tmp/out.txt", true), tmp.join("out.txt"));
            assert_eq!(resolve_path_as(&cwd, "/tmp/a/b.py", true), tmp.join("a").join("b.py"));
            assert_eq!(resolve_path_as(&cwd, "/tmp", true), tmp);
            // Not under Git Bash (PowerShell resolves /tmp against the drive root, and so do we).
            assert_eq!(resolve_path_as(&cwd, "/tmp/out.txt", false), PathBuf::from(r"C:\tmp\out.txt"));
            // Only the /tmp mount itself, and drive paths keep working.
            assert_eq!(resolve_path_as(&cwd, "/tmpfoo/x", true), PathBuf::from(r"C:\tmpfoo\x"));
            assert_eq!(resolve_path_as(&cwd, "/t/x", true), PathBuf::from(r"T:\x"));
        } else {
            assert_eq!(resolve_path_as(&cwd, "/tmp/out.txt", true), PathBuf::from("/tmp/out.txt"));
        }
    }

    #[test]
    fn content_hasher_ignores_chunking() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut whole = ContentHasher::new();
        whole.update(&data);
        for size in [1, 3, 8, 13, 4096] {
            let mut h = ContentHasher::new();
            for part in data.chunks(size) {
                h.update(part);
            }
            assert_eq!(h.finish(), whole.finish(), "chunk size {size}");
        }
    }

    #[test]
    fn same_length_rewrite_in_the_same_tick_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("g.txt");
        let ft = FileTimes::new();
        for _ in 0..50 {
            std::fs::write(&p, "AAAA").unwrap();
            ft.record(&p);
            std::fs::write(&p, "BBBB").unwrap();
            assert_eq!(ft.status(&p), FileStatus::Modified);
        }
    }

    #[test]
    fn stamps_describe_the_bytes_seen() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.txt");
        std::fs::write(&p, "old content\n").unwrap();
        let meta = std::fs::metadata(&p).unwrap();
        let ft = FileTimes::new();
        // A read that saw "old content" while the file was rewritten (same length) right after.
        let mut seen = ContentHasher::new();
        seen.update(b"old content\n");
        let stamp = Stamp::for_read(&meta, Some((12, Some(seen.finish()))));
        std::fs::write(&p, "new content\n").unwrap();
        ft.record_stamp(&p, Some(stamp));
        assert_eq!(ft.status(&p), FileStatus::Modified);
        // A read that got fewer bytes than the file had: stale whatever is on disk now.
        let meta = std::fs::metadata(&p).unwrap();
        let mut partial = ContentHasher::new();
        partial.update(b"new");
        ft.record_stamp(&p, Some(Stamp::for_read(&meta, Some((3, Some(partial.finish()))))));
        assert_eq!(ft.status(&p), FileStatus::Modified);
        // A read of the current content is Unchanged.
        let mut full = ContentHasher::new();
        full.update(b"new content\n");
        ft.record_stamp(&p, Some(Stamp::for_read(&meta, Some((12, Some(full.finish()))))));
        assert_eq!(ft.status(&p), FileStatus::Unchanged);
        // What we wrote is what is on disk.
        std::fs::write(&p, "written\n").unwrap();
        ft.record_stamp(&p, Stamp::for_written(&p, b"written\n"));
        assert_eq!(ft.status(&p), FileStatus::Unchanged);
        // Someone else's same-length write right after ours is not taken for ours.
        std::fs::write(&p, "WRITTEN\n").unwrap();
        ft.record_stamp(&p, Stamp::for_written(&p, b"written\n"));
        assert_eq!(ft.status(&p), FileStatus::Modified);
    }

    #[test]
    fn what_was_read_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("outputs");
        let (a, b, c) = (dir.path().join("a.txt"), dir.path().join("b.txt"), dir.path().join("c.txt"));
        for p in [&a, &b, &c] {
            std::fs::write(p, "one").unwrap();
        }
        let ft = FileTimes::saved_in(&root, "ses_1");
        for _ in 0..150 {
            ft.forget(&a);
            ft.record(&a);
        }
        ft.record(&b);
        ft.record(&c);
        ft.forget(&c);
        drop(ft);
        // A crash in the middle of a line.
        let file = root.join("ses_1").join(SAVED_STAMPS);
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"path\":\"x");
        std::fs::write(&file, text).unwrap();
        std::fs::write(&b, "two").unwrap();

        let ft = FileTimes::saved_in(&root, "ses_1");
        assert_eq!((ft.status(&a), ft.status(&b), ft.status(&c)), (FileStatus::Unchanged, FileStatus::Modified, FileStatus::NotRead));
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 2, "the long file was tidied");
        assert_eq!(FileTimes::saved_in(&root, "ses_2").status(&a), FileStatus::NotRead);
    }

    #[test]
    fn file_times_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        let ft = FileTimes::new();
        assert_eq!(ft.status(&p), FileStatus::Missing);
        assert!(ft.check_writable(&p).is_ok());
        std::fs::write(&p, "one").unwrap();
        assert_eq!(ft.status(&p), FileStatus::NotRead);
        assert!(ft.check_writable(&p).unwrap_err().contains("has not been read"));
        ft.record(&p);
        assert_eq!(ft.status(&p), FileStatus::Unchanged);
        std::fs::write(&p, "two!").unwrap();
        assert_eq!(ft.status(&p), FileStatus::Modified);
        assert!(ft.check_writable(&p).unwrap_err().contains("modified on disk"));
        ft.record(&p);
        assert!(ft.check_writable(&p).is_ok());
    }

    #[test]
    fn touched_but_identical_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "same").unwrap();
        let ft = FileTimes::new();
        ft.record(&p);
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        drop(f);
        assert_eq!(ft.status(&p), FileStatus::Unchanged);
    }

    #[test]
    fn keys_are_case_insensitive_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("Mixed.txt");
        std::fs::write(&p, "x").unwrap();
        let ft = FileTimes::new();
        ft.record(&p);
        let other = dir.path().join("mixed.TXT");
        if cfg!(windows) {
            assert_eq!(ft.status(&other), FileStatus::Unchanged);
        }
        let dotted = dir.path().join(".").join("Mixed.txt");
        assert_eq!(ft.status(&dotted), FileStatus::Unchanged);
    }
}
