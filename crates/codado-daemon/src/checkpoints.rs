//! File checkpoints (docs/CHECKPOINTS_PLAN.md): what `write` and `edit` replaced is kept in the
//! store, so the user can put the files back as they were before one of the session's messages
//! ("Rewind files to here"), and undo that.
//!
//! Recording: each `write`/`edit` call gets a [`Recorder`] in its `ToolCtx`; the tool hands it the
//! bytes it replaced and the bytes it wrote once the write succeeded. Rewinding: the changes from
//! the message on (the session's own by `seq`, its agents' by time) make a plan per file
//! ([`preview`]); applying it ([`apply`], run by the session's actor) records the rewind's own
//! changes the same way, so a rewind can be undone with the same machinery.

use crate::hub::{HubError, HubInner, HubResult};
use crate::session::{self, Guard};
use async_trait::async_trait;
use codado_core::config::Config;
use codado_core::protocol::{
    FileRewindPreview, FileRewindRecord, RewindAction, RewindCommand, RewindFailure, RewindFile, RewindFileState, RewindFilesResult,
};
use codado_core::{Message, MessageId, Part, SessionId, ToolState};
use codado_store::{FileChangeRecord, file_change_dropped as dropped};
use codado_tools::{FileEdit, FileHistory, comparable, real_path};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Prefix of the `client_msg_id` of the note about a rewind, followed by its id: undoing the
/// rewind withdraws the note while it is still queued.
pub(crate) const REWIND_NOTE_PREFIX: &str = "file-rewind:";
/// The `tool` of the changes a rewind itself makes.
pub(crate) const REWIND_TOOL: &str = "rewind";
/// The most files a preview lists (a rewind applies to all of them).
const MAX_LISTED_FILES: usize = 500;
/// The most commands a preview lists.
const MAX_COMMANDS: usize = 20;
const MAX_COMMAND_CHARS: usize = 300;
/// Diff lines per file, and the size above which a file gets no diff.
const DIFF_LINES: usize = 400;
const DIFF_MAX_BYTES: usize = 1 << 20;
/// Diff text per preview: files past it are listed without one.
const DIFF_BUDGET: usize = 2 << 20;
/// Files a note names.
const NOTE_FILES: usize = crate::forks::MAX_CHANGED_FILES;

fn limits(config: &Config) -> (u64, u64) {
    (config.checkpoints.max_file_bytes(), config.checkpoints.session_budget_bytes())
}

// ---- recording ------------------------------------------------------------------------------

/// Keeps what one `write` or `edit` call replaced (see `ToolCtx::history`).
pub(crate) struct Recorder {
    hub: Arc<HubInner>,
    session_id: SessionId,
    message_id: MessageId,
    seq: u64,
    call_id: String,
    tool: String,
}

impl Recorder {
    /// The hook for a call of `tool`, or none: checkpoints are off, or the tool changes no files
    /// the daemon can account for (only `write` and `edit` report their changes).
    pub(crate) fn for_call(
        hub: &Arc<HubInner>,
        config: &Config,
        session_id: &SessionId,
        message: (&MessageId, u64),
        call_id: &str,
        tool: &str,
    ) -> Option<Arc<dyn FileHistory>> {
        if !config.checkpoints.enabled || !matches!(tool, "write" | "edit") {
            return None;
        }
        Some(Arc::new(Self {
            hub: hub.clone(),
            session_id: session_id.clone(),
            message_id: message.0.clone(),
            seq: message.1,
            call_id: call_id.to_owned(),
            tool: tool.to_owned(),
        }))
    }
}

#[async_trait]
impl FileHistory for Recorder {
    async fn record(&self, edit: FileEdit) {
        let (max_file, budget) = limits(&self.hub.config());
        let FileEdit { path, before, after } = edit;
        let after_sha = hash(after).await;
        let mut row = prior_content(&self.hub, &path, before, max_file).await;
        row.session_id = self.session_id.0.clone();
        row.message_id = Some(self.message_id.0.clone());
        row.seq = self.seq;
        row.call_id = Some(self.call_id.clone());
        row.tool = self.tool.clone();
        row.after_sha = Some(after_sha);
        if let Err(e) = self.hub.store.record_file_changes(vec![row], Some(budget)).await {
            tracing::warn!(session = %self.session_id, path = %path.display(), "cannot record a file change: {e}");
        }
    }
}

async fn hash(bytes: Vec<u8>) -> String {
    if bytes.len() < 64 * 1024 {
        return codado_store::sha256_hex(&bytes);
    }
    tokio::task::spawn_blocking(move || codado_store::sha256_hex(&bytes)).await.unwrap_or_default()
}

/// A change record for `path` with its prior content kept (`before`; none: there was no file):
/// path, real folder, time, digest, size and blob. The caller fills in who made it.
async fn prior_content(hub: &HubInner, path: &Path, before: Option<Vec<u8>>, max_file: u64) -> FileChangeRecord {
    let owned = path.to_path_buf();
    let joined = tokio::task::spawn_blocking(move || {
        let sha = before.as_deref().map(codado_store::sha256_hex);
        let parent = owned.parent().map(|p| real_path(p).to_string_lossy().into_owned());
        (before, sha, parent)
    })
    .await;
    let (before, before_sha, real_parent) = match joined {
        Ok(done) => done,
        Err(e) => {
            // Nothing is known of the file before the change, not even whether it existed: an
            // error without a digest, which a rewind shows as unavailable (never as "did not
            // exist", which it would delete).
            tracing::warn!(path = %path.display(), "cannot keep a file's prior content: {e}");
            return FileChangeRecord {
                path: path.to_string_lossy().into_owned(),
                created_at: codado_core::now_ms(),
                dropped: Some(dropped::ERROR.to_owned()),
                ..FileChangeRecord::default()
            };
        }
    };
    let before_size = before.as_ref().map_or(0, |b| b.len() as u64);
    let (mut blob, mut why) = (None, None);
    if let Some(bytes) = &before {
        if before_size > max_file {
            why = Some(dropped::TOO_LARGE.to_owned());
        } else {
            match hub.blobs.put(bytes).await {
                Ok(sha) => blob = Some(sha),
                Err(e) => {
                    tracing::warn!(path = %path.display(), "cannot keep a file's prior content: {e}");
                    why = Some(dropped::ERROR.to_owned());
                }
            }
        }
    }
    FileChangeRecord {
        path: path.to_string_lossy().into_owned(),
        real_parent,
        created_at: codado_core::now_ms(),
        before_sha,
        before_size,
        blob,
        dropped: why,
        ..FileChangeRecord::default()
    }
}

// ---- what a rewind covers -------------------------------------------------------------------

/// Where a rewind starts, read from the session's state.
#[derive(Clone, Debug)]
pub(crate) struct Anchor {
    pub lead: SessionId,
    pub cwd: PathBuf,
    pub target: Target,
    /// The shell commands of the session's own messages in the range.
    pub commands: Vec<String>,
    /// The `seq` a change recorded now belongs to (the session's last message): a later rewind to
    /// an earlier message covers it, one to a later message does not.
    pub record_seq: u64,
}

#[derive(Clone, Debug)]
pub(crate) enum Target {
    /// Back to just before this message.
    Message { id: MessageId, seq: u64, created_at: i64, snippet: String },
    /// Undo this rewind.
    Undo { rewind_id: String },
}

/// Reads the rewind's starting point from the session (`message_id` or `rewind_id`, exactly one).
pub(crate) fn anchor(g: &Guard<'_>, message_id: Option<&MessageId>, rewind_id: Option<&str>) -> HubResult<Anchor> {
    let lead = g.session.id.clone();
    let cwd = PathBuf::from(&g.session.cwd);
    let record_seq = g.messages.last().map_or(0, |m| m.seq);
    match (message_id, rewind_id) {
        (Some(id), None) => {
            let at = g
                .messages
                .iter()
                .position(|m| &m.id == id)
                .ok_or_else(|| HubError::NotFound(format!("message {id} not found in session {lead}")))?;
            let m = &g.messages[at];
            let commands = g.messages[at..].iter().flat_map(|m| shell_commands(m, None)).collect();
            let target = Target::Message { id: id.clone(), seq: m.seq, created_at: m.created_at, snippet: snippet(m) };
            Ok(Anchor { lead, cwd, target, commands, record_seq })
        }
        (None, Some(rewind_id)) => {
            let list = FileRewindRecord::list_from_meta(&g.session.meta);
            let record = list
                .iter()
                .find(|r| r.id == rewind_id)
                .ok_or_else(|| HubError::NotFound(format!("rewind {rewind_id} not found in session {lead}")))?;
            if record.undone_at.is_some() {
                return Err(HubError::Invalid("this rewind was already undone".into()));
            }
            Ok(Anchor { lead, cwd, target: Target::Undo { rewind_id: rewind_id.to_owned() }, commands: Vec::new(), record_seq })
        }
        _ => Err(HubError::Invalid("give either message_id or rewind_id".into())),
    }
}

/// What a message said, shortened, for the note to the model.
fn snippet(m: &Message) -> String {
    const CHARS: usize = 80;
    let text = crate::forks::draft_of(m).map(|d| d.text).unwrap_or_default();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

/// The commands `shell` calls in `m` ran (started at or after `since`, when given).
fn shell_commands(m: &Message, since: Option<i64>) -> Vec<String> {
    m.parts
        .iter()
        .filter_map(|p| match p {
            Part::ToolCall(tc) if crate::turn::canonical_tool_name(&tc.name) == "shell" => Some(tc),
            _ => None,
        })
        .filter(|tc| matches!(tc.state, ToolState::Running | ToolState::Completed | ToolState::Error | ToolState::Aborted))
        .filter(|tc| since.is_none_or(|t| tc.started_at.unwrap_or(m.created_at) >= t))
        .filter_map(|tc| {
            let input: serde_json::Value = serde_json::from_str(&tc.input).ok()?;
            let cmd = input.get("command").or_else(|| input.get("cmd")).and_then(serde_json::Value::as_str)?.trim();
            (!cmd.is_empty()).then(|| match cmd.char_indices().nth(MAX_COMMAND_CHARS) {
                Some((cut, _)) => format!("{}…", &cmd[..cut]),
                None => cmd.to_owned(),
            })
        })
        .collect()
}

/// The changes a rewind covers, in the order they were recorded, and the commands that ran.
pub(crate) struct Scope {
    records: Vec<FileChangeRecord>,
    agents: u32,
    commands: Vec<RewindCommand>,
    command_count: u32,
}

/// Collects the session's own changes from the anchor on and, for a message, those its agents (at
/// any depth) made since the message was sent.
pub(crate) async fn scope(hub: &Arc<HubInner>, anchor: &Anchor) -> HubResult<Scope> {
    let read = |e: codado_store::StoreError| HubError::Internal(format!("cannot read the file history: {e}"));
    let own = hub.store.file_changes(&anchor.lead).await.map_err(read)?;
    let mut commands: Vec<RewindCommand> =
        anchor.commands.iter().map(|c| RewindCommand { session_id: anchor.lead.clone(), command: c.clone() }).collect();
    let mut agents = 0u32;
    let mut records: Vec<FileChangeRecord> = match &anchor.target {
        Target::Undo { rewind_id } => own.into_iter().filter(|r| r.rewind_id.as_deref() == Some(rewind_id)).collect(),
        Target::Message { seq, created_at, .. } => {
            let mut records: Vec<FileChangeRecord> = own.into_iter().filter(|r| r.seq >= *seq).collect();
            for (agent, depth) in hub.agents.tree(&anchor.lead) {
                if depth == 0 {
                    continue;
                }
                let theirs: Vec<FileChangeRecord> =
                    hub.store.file_changes(&agent).await.map_err(read)?.into_iter().filter(|r| r.created_at >= *created_at).collect();
                if !theirs.is_empty() {
                    agents += 1;
                    records.extend(theirs);
                }
                for command in agent_commands(hub, &agent, *created_at).await {
                    commands.push(RewindCommand { session_id: agent.clone(), command });
                }
            }
            records
        }
    };
    records.sort_by_key(|r| r.id);
    let command_count = u32::try_from(commands.len()).unwrap_or(u32::MAX);
    commands.truncate(MAX_COMMANDS);
    Ok(Scope { records, agents, commands, command_count })
}

/// The commands an agent ran since `since`.
async fn agent_commands(hub: &Arc<HubInner>, agent: &SessionId, since: i64) -> Vec<String> {
    if let Some(shared) = hub.live_shared(agent) {
        let g = shared.lock();
        return g.messages.iter().flat_map(|m| shell_commands(m, Some(since))).collect();
    }
    match hub.store.load_messages(agent).await {
        Ok(messages) => messages.iter().flat_map(|m| shell_commands(m, Some(since))).collect(),
        Err(e) => {
            tracing::debug!(session = %agent, "cannot read an agent's messages: {e}");
            Vec::new()
        }
    }
}

// ---- the plan per file ----------------------------------------------------------------------

/// One file of a rewind, from its recorded changes.
#[derive(Clone, Debug)]
struct FilePlan {
    path: PathBuf,
    display: String,
    /// The content to go back to (none: the file did not exist, so the rewind deletes it).
    target_sha: Option<String>,
    target_blob: Option<String>,
    target_size: u64,
    target_dropped: Option<String>,
    /// What the last change left (none: it deleted the file).
    expected_sha: Option<String>,
    real_parent: Option<String>,
    changed_between: bool,
    sessions: Vec<SessionId>,
    changes: u32,
}

fn key(path: &Path) -> Vec<String> {
    comparable(path)
}

/// `path` relative to `cwd` with `/` when inside it.
fn display(path: &Path, cwd: &Path) -> String {
    match path.strip_prefix(cwd) {
        Ok(rel) if !rel.as_os_str().is_empty() => {
            rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
        }
        _ => path.display().to_string(),
    }
}

/// Groups the changes by file (records in the order they were made).
fn plan_files(records: &[FileChangeRecord], cwd: &Path) -> Vec<FilePlan> {
    let mut order: Vec<Vec<String>> = Vec::new();
    let mut by_file: HashMap<Vec<String>, Vec<&FileChangeRecord>> = HashMap::new();
    for r in records {
        let k = key(Path::new(&r.path));
        if !by_file.contains_key(&k) {
            order.push(k.clone());
        }
        by_file.entry(k).or_default().push(r);
    }
    let mut plans: Vec<FilePlan> = order
        .into_iter()
        .filter_map(|k| {
            let changes = by_file.remove(&k)?;
            let first = changes.first()?;
            let last = changes.last()?;
            let changed_between = changes.windows(2).any(|w| w[1].before_sha != w[0].after_sha);
            let mut sessions: Vec<SessionId> = Vec::new();
            for c in &changes {
                let s = SessionId::from(c.session_id.as_str());
                if !sessions.contains(&s) {
                    sessions.push(s);
                }
            }
            let path = PathBuf::from(&first.path);
            Some(FilePlan {
                display: display(&path, cwd),
                path,
                target_sha: first.before_sha.clone(),
                target_blob: first.blob.clone(),
                target_size: first.before_size,
                target_dropped: first.dropped.clone(),
                expected_sha: last.after_sha.clone(),
                real_parent: last.real_parent.clone().or_else(|| first.real_parent.clone()),
                changed_between,
                sessions,
                changes: u32::try_from(changes.len()).unwrap_or(u32::MAX),
            })
        })
        .collect();
    plans.sort_by(|a, b| a.display.cmp(&b.display));
    plans
}

/// The file on disk now.
#[derive(Debug)]
struct Disk {
    bytes: Option<Vec<u8>>,
    sha: Option<String>,
    /// Its permissions (none: there is no file).
    perms: Option<std::fs::Permissions>,
}

const MB: u64 = 1024 * 1024;
const NOT_A_FILE: &str = "it is no longer a regular file";

/// Refuses a path whose folder now resolves somewhere else than when the agent changed the file.
fn check_parent(path: &Path, real_parent: Option<&str>) -> Result<(), String> {
    if let (Some(recorded), Some(parent)) = (real_parent, path.parent())
        && comparable(&real_path(parent)) != comparable(Path::new(recorded))
    {
        return Err("its folder now leads somewhere else".into());
    }
    Ok(())
}

const NOW_A_LINK: &str = "it is now a symbolic link";

/// Opens `path` for reading, refusing a link at its end, and (Unix) without waiting for a writer
/// when it is a pipe: what [`inspect`] checks after this is the file it reads.
#[cfg(not(windows))]
fn open_no_follow(path: &Path) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path).map_err(|e| format!("it cannot be read: {e}"))
}

/// Opens `path` for reading, refusing a link at its end. It is opened as usual (through a link:
/// filters such as OneDrive's or deduplication hand out the content only that way), then compared
/// with the file the path itself names, opened without following a link.
#[cfg(windows)]
fn open_no_follow(path: &Path) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let cannot = |e: std::io::Error| format!("it cannot be read: {e}");
    let file = std::fs::File::open(path).map_err(cannot)?;
    let named = std::fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path).map_err(cannot)?;
    if named.metadata().map_err(cannot)?.file_type().is_symlink() {
        return Err(NOW_A_LINK.into());
    }
    // The volume and the file index say which file a handle is.
    let identity = |info: [u32; 13]| (info[7], info[11], info[12]);
    if identity(file_info(&named).map_err(cannot)?) != identity(file_info(&file).map_err(cannot)?) {
        return Err(NOW_A_LINK.into());
    }
    Ok(file)
}

/// `BY_HANDLE_FILE_INFORMATION` of an open file, as 13 `u32`s: the attributes, three `FILETIME`s
/// (two each), the volume serial number, the size (high, low), the number of links, the file
/// index (high, low). (The standard library's `number_of_links` and `file_index` are not stable.)
#[cfg(windows)]
fn file_info(file: &std::fs::File) -> std::io::Result<[u32; 13]> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut u32) -> i32;
    }
    let mut info = [0u32; 13];
    // SAFETY: the handle is open for as long as `file` lives, and `info` has the size and
    // alignment of the structure the call fills in.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info)
}

/// How many names (hard links) the open file has.
#[cfg(unix)]
fn link_count(_file: &std::fs::File, meta: &std::fs::Metadata) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(meta.nlink())
}

/// How many names (hard links) the open file has.
#[cfg(windows)]
fn link_count(file: &std::fs::File, _meta: &std::fs::Metadata) -> std::io::Result<u64> {
    Ok(u64::from(file_info(file)?[10]))
}

#[cfg(not(any(unix, windows)))]
fn link_count(_file: &std::fs::File, _meta: &std::fs::Metadata) -> std::io::Result<u64> {
    Ok(1)
}

/// Reads `path` for a rewind. Refuses (the reason is why the file is unavailable):
/// - a path whose folder now resolves somewhere else than when the agent changed it, or that is
///   now a link: an agent could otherwise plant a link so the rewind writes old content into
///   another file;
/// - anything but a regular file (a folder, a pipe that would never answer, a device);
/// - a file with more than one name (a hard link): writing it would change the other names too;
/// - a file larger than `max_file`: the rewind could not keep it for its undo, and it is never
///   read whole (a huge or sparse file would fill the memory).
fn inspect(path: &Path, real_parent: Option<&str>, max_file: u64) -> Result<Disk, String> {
    check_parent(path, real_parent)?;
    let cannot = |e: std::io::Error| format!("it cannot be read: {e}");
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => return Err(NOW_A_LINK.into()),
        Ok(m) if m.is_dir() => return Err("it is now a folder".into()),
        Ok(m) if !m.is_file() => return Err(NOT_A_FILE.into()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Disk { bytes: None, sha: None, perms: None }),
        Err(e) => return Err(cannot(e)),
    }
    // From here on, what is checked is the file actually read (it may have been swapped meanwhile).
    let file = open_no_follow(path)?;
    let meta = file.metadata().map_err(cannot)?;
    if meta.file_type().is_symlink() {
        return Err(NOW_A_LINK.into());
    }
    if !meta.is_file() {
        return Err(NOT_A_FILE.into());
    }
    if link_count(&file, &meta).map_err(cannot)? > 1 {
        return Err("it now has more than one name (a hard link): writing it would change another file too".into());
    }
    let too_large = || {
        format!("it is now larger than {} MB (checkpoints.max_file_mb), too large to keep for undoing the rewind", max_file / MB)
    };
    if meta.len() > max_file {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    (&file).take(max_file.saturating_add(1)).read_to_end(&mut bytes).map_err(cannot)?;
    if bytes.len() as u64 > max_file {
        return Err(too_large());
    }
    let sha = codado_store::sha256_hex(&bytes);
    Ok(Disk { bytes: Some(bytes), sha: Some(sha), perms: Some(meta.permissions()) })
}

fn dropped_reason(why: Option<&str>, max_file: u64) -> String {
    match why {
        Some(dropped::TOO_LARGE) => {
            format!("its earlier content was not kept: it was larger than {} MB (checkpoints.max_file_mb)", max_file / MB)
        }
        Some(dropped::BUDGET) => {
            "its earlier content was dropped to keep the session's file history within checkpoints.session_budget_mb".into()
        }
        Some(dropped::ERROR) => "its earlier content could not be saved".into(),
        Some(dropped::EXPIRED) => {
            "its history from that point is no longer kept: changes older than checkpoints.keep_days are dropped".into()
        }
        Some(dropped::ERASED) => "its earlier content went with a message that was erased".into(),
        _ => "its earlier content is no longer stored".into(),
    }
}

/// Why nothing at all is known of the file before the plan's first change (none: its digest is
/// known, or the file did not exist): the change was recorded without a digest because its
/// recording failed, or it is the stub left of history that expired. Neither "unchanged" nor
/// "delete" can be decided then.
fn unknown_target(plan: &FilePlan, max_file: u64) -> Option<String> {
    (plan.target_sha.is_none() && plan.target_dropped.is_some())
        .then(|| dropped_reason(plan.target_dropped.as_deref(), max_file))
}

/// One file evaluated against the disk.
struct Evaluated {
    file: RewindFile,
    /// The content the rewind writes (`Restore`).
    target: Option<Vec<u8>>,
    /// What is on disk now.
    current: Option<Vec<u8>>,
    current_sha: Option<String>,
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(8000)].contains(&0) || std::str::from_utf8(bytes).is_err()
}

async fn evaluate(hub: &HubInner, plan: &FilePlan, diff: bool, max_file: u64) -> Evaluated {
    let mut file = RewindFile {
        path: plan.path.to_string_lossy().into_owned(),
        display: plan.display.clone(),
        action: RewindAction::None,
        state: RewindFileState::Unavailable,
        reason: None,
        diff: None,
        added: 0,
        removed: 0,
        binary: false,
        size_now: None,
        size_after: plan.target_sha.as_ref().map(|_| plan.target_size),
        changed_between: plan.changed_between,
        sessions: plan.sessions.clone(),
        changes: plan.changes,
    };
    let (path, parent) = (plan.path.clone(), plan.real_parent.clone());
    let disk = tokio::task::spawn_blocking(move || inspect(&path, parent.as_deref(), max_file))
        .await
        .unwrap_or_else(|e| Err(format!("it cannot be read: {e}")));
    let disk = match disk {
        Ok(d) => d,
        Err(reason) => {
            file.reason = Some(reason);
            return Evaluated { file, target: None, current: None, current_sha: None };
        }
    };
    file.size_now = disk.bytes.as_ref().map(|b| b.len() as u64);
    let mut out = Evaluated { file, target: None, current: disk.bytes, current_sha: disk.sha };
    if let Some(reason) = unknown_target(plan, max_file) {
        out.file.reason = Some(reason);
        return out;
    }
    if out.current_sha == plan.target_sha {
        out.file.state = RewindFileState::Unchanged;
        return out;
    }
    if let Some(sha) = &plan.target_sha {
        let Some(blob) = &plan.target_blob else {
            out.file.reason = Some(dropped_reason(plan.target_dropped.as_deref(), max_file));
            return out;
        };
        match hub.blobs.get(blob).await {
            Ok(bytes) if &codado_store::sha256_hex(&bytes) == sha => out.target = Some(bytes),
            Ok(_) | Err(_) => {
                out.file.reason = Some(dropped_reason(None, max_file));
                return out;
            }
        }
        out.file.action = RewindAction::Restore;
    } else {
        out.file.action = RewindAction::Delete;
    }
    out.file.state = if out.current_sha == plan.expected_sha { RewindFileState::Ready } else { RewindFileState::Conflict };
    let old = out.current.as_deref().unwrap_or_default();
    let new = out.target.as_deref().unwrap_or_default();
    if is_binary(old) || is_binary(new) {
        out.file.binary = true;
    } else if diff && old.len() <= DIFF_MAX_BYTES && new.len() <= DIFF_MAX_BYTES {
        let old = String::from_utf8_lossy(old).replace("\r\n", "\n");
        let new = String::from_utf8_lossy(new).replace("\r\n", "\n");
        let label = out.file.display.clone();
        let computed =
            tokio::task::spawn_blocking(move || codado_tools::text_diff(&old, &new, &label, DIFF_LINES)).await.ok();
        if let Some((text, added, removed)) = computed {
            out.file.diff = (!text.is_empty()).then_some(text);
            out.file.added = u32::try_from(added).unwrap_or(u32::MAX);
            out.file.removed = u32::try_from(removed).unwrap_or(u32::MAX);
        }
    }
    out
}

/// `preview_file_rewind`: what applying the rewind would do, file by file. Changes nothing.
pub(crate) async fn preview(hub: &Arc<HubInner>, anchor: &Anchor) -> HubResult<FileRewindPreview> {
    let (max_file, _) = limits(&hub.config());
    let scope = scope(hub, anchor).await?;
    let plans = plan_files(&scope.records, &anchor.cwd);
    let truncated = plans.len() > MAX_LISTED_FILES;
    let mut files = Vec::with_capacity(plans.len().min(MAX_LISTED_FILES));
    let mut diff_left = DIFF_BUDGET;
    for plan in plans.iter().take(MAX_LISTED_FILES) {
        let mut e = evaluate(hub, plan, diff_left > 0, max_file).await;
        if let Some(d) = &e.file.diff {
            if d.len() > diff_left {
                e.file.diff = None;
                diff_left = 0;
            } else {
                diff_left -= d.len();
            }
        }
        files.push(e.file);
    }
    Ok(FileRewindPreview { files, commands: scope.commands, command_count: scope.command_count, agents: scope.agents, truncated })
}

// ---- applying -------------------------------------------------------------------------------

/// What applying a rewind did, for the result, the note and the session's bookkeeping.
pub(crate) struct Applied {
    pub result: RewindFilesResult,
    /// Every file the rewind covered, whatever happened to it (keys from `comparable`).
    pub covered: HashSet<Vec<String>>,
    /// The note for the model, if anything changed.
    pub note: Option<String>,
}

fn named(list: &[String]) -> HashSet<Vec<String>> {
    list.iter().map(|p| key(Path::new(p))).collect()
}

/// A new rewind's id.
pub(crate) fn new_rewind_id() -> String {
    let id = MessageId::new().0;
    format!("rwd_{}", id.strip_prefix(MessageId::PREFIX).unwrap_or(&id))
}

/// Puts `target` at `path` (none: deletes the file), run right after the plan was made and the
/// change recorded, which leaves time for the file to change: it must still pass [`inspect`] and
/// still be what the plan saw (`seen`, its digest; none: there was no file). The content goes to
/// a new file in the same folder that is then renamed over the path, so the rewind never writes
/// through a link that appeared meanwhile, and a crash never leaves the file half written. A file
/// restored over keeps its permissions (Unix: its mode); one recreated gets the defaults.
fn write_back(path: &Path, real_parent: Option<&str>, seen: Option<&str>, target: Option<Vec<u8>>, max_file: u64) -> std::io::Result<()> {
    let now = inspect(path, real_parent, max_file).map_err(std::io::Error::other)?;
    if now.sha.as_deref() != seen {
        return Err(std::io::Error::other("it changed while the rewind ran"));
    }
    let Some(bytes) = target else {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    if now.perms.as_ref().is_some_and(std::fs::Permissions::readonly) {
        return Err(std::io::Error::other("it is read-only"));
    }
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| std::io::Error::other("it has no folder"))?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.rewind-{}.tmp", crate::util::random_hex(4)));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Owner-only until it gets the mode of the file it replaces; a new file gets the
            // default one, as `write` would give it.
            options.mode(if now.perms.is_some() { 0o600 } else { 0o666 });
        }
        let mut f = options.open(&tmp)?;
        f.write_all(&bytes)?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(perms) = &now.perms {
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(perms.mode() & 0o777))?;
            }
        }
        // The folder once more, just before the file takes its place.
        check_parent(path, real_parent).map_err(std::io::Error::other)?;
        let mut attempt = 0;
        loop {
            match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                // Windows: a reader can hold the file a moment.
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 20 => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => return Err(e),
            }
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Applies the rewind `anchor` describes: each file in the plan that is ready (or a conflict named
/// in `overwrite`, and not in `skip`) goes back to its target. Before a file is touched, its current
/// content is recorded as a change of the rewind `rewind_id`. The plan is computed again here: a
/// file that became a conflict after the preview is kept.
pub(crate) async fn apply(
    hub: &Arc<HubInner>,
    anchor: &Anchor,
    overwrite: &[String],
    skip: &[String],
    rewind_id: &str,
) -> HubResult<Applied> {
    let (max_file, budget) = limits(&hub.config());
    let scope = scope(hub, anchor).await?;
    let plans = plan_files(&scope.records, &anchor.cwd);
    let (overwrite, skip) = (named(overwrite), named(skip));
    let mut result = RewindFilesResult::default();
    let mut covered = HashSet::new();
    let mut changed = Vec::new();
    let mut rewound_display = Vec::new();
    let mut kept_display: Vec<(String, Option<String>)> = Vec::new();
    for plan in &plans {
        let k = key(&plan.path);
        covered.insert(k.clone());
        let path_text = plan.path.to_string_lossy().into_owned();
        if skip.contains(&k) {
            result.kept.push(path_text);
            kept_display.push((plan.display.clone(), Some("the user kept it".into())));
            continue;
        }
        // Held from the evaluation to the write: `write` and `edit` (of any session) wait for it.
        let _lock = codado_tools::lock_path(&plan.path).await;
        let e = evaluate(hub, plan, false, max_file).await;
        match e.file.state {
            RewindFileState::Unchanged => continue,
            RewindFileState::Ready => {}
            RewindFileState::Conflict if overwrite.contains(&k) => {}
            RewindFileState::Conflict => {
                result.kept.push(path_text);
                kept_display.push((plan.display.clone(), Some("it changed after the last edit, and the user kept that".into())));
                continue;
            }
            RewindFileState::Unavailable | RewindFileState::Unknown => {
                result.kept.push(path_text);
                kept_display.push((plan.display.clone(), e.file.reason.clone()));
                continue;
            }
        }
        // The file's content now, so the rewind can be undone.
        let mut row = prior_content(hub, &plan.path, e.current, max_file).await;
        row.session_id = anchor.lead.0.clone();
        row.seq = anchor.record_seq;
        row.tool = REWIND_TOOL.to_owned();
        row.rewind_id = Some(rewind_id.to_owned());
        row.after_sha = plan.target_sha.clone();
        if let Err(e) = hub.store.record_file_changes(vec![row], Some(budget)).await {
            result.failed.push(RewindFailure { path: path_text, error: format!("cannot record the change for undo: {e}") });
            continue;
        }
        let (path, parent, target, seen) = (plan.path.clone(), plan.real_parent.clone(), e.target, e.current_sha);
        let written = tokio::task::spawn_blocking(move || write_back(&path, parent.as_deref(), seen.as_deref(), target, max_file))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
        match written {
            Ok(()) => {
                if plan.target_sha.is_some() {
                    result.restored.push(path_text);
                } else {
                    result.deleted.push(path_text);
                }
                rewound_display.push(plan.display.clone());
                changed.push(plan.path.clone());
            }
            Err(e) => {
                result.failed.push(RewindFailure { path: path_text, error: e.to_string() });
                kept_display.push((plan.display.clone(), Some(format!("it could not be written: {e}"))));
            }
        }
    }
    if !changed.is_empty() {
        result.rewind_id = Some(rewind_id.to_owned());
        // What the model knows of a rewound file is out of date, in every session of the tree: it
        // reads it again, unless its edit names the exact text that is there.
        for (id, _) in hub.agents.tree(&anchor.lead) {
            let times = hub.file_times(&id);
            for p in &changed {
                times.forget(p);
            }
        }
        hub.files.invalidate();
    }
    let note = (!changed.is_empty()).then(|| rewind_note(&anchor.target, &rewound_display, &kept_display, scope.command_count));
    Ok(Applied { result, covered, note })
}

fn list(files: impl Iterator<Item = String>) -> String {
    let files: Vec<String> = files.collect();
    let mut out = files.iter().take(NOTE_FILES).map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n");
    if files.len() > NOTE_FILES {
        out.push_str(&format!("\n- … and {} more", files.len() - NOTE_FILES));
    }
    out
}

/// The note for the model after a rewind.
fn rewind_note(target: &Target, rewound: &[String], kept: &[(String, Option<String>)], commands: u32) -> String {
    let mut note = match target {
        Target::Message { snippet, .. } if !snippet.is_empty() => format!(
            "The user rewound files that you (or your agents) changed to how they were before their message \"{snippet}\". These files are back to that state (deleted if they did not exist then):\n"
        ),
        Target::Message { .. } => "The user rewound files that you (or your agents) changed to how they were before one of their messages. These files are back to that state (deleted if they did not exist then):\n".to_owned(),
        Target::Undo { .. } => "The user undid a rewind of files. These files are back to how they were just before that rewind:\n".to_owned(),
    };
    note.push_str(&list(rewound.iter().cloned()));
    if !kept.is_empty() {
        note.push_str("\nThese stay as they are now:\n");
        note.push_str(&list(kept.iter().map(|(f, why)| match why {
            Some(why) => format!("{f} ({why})"),
            None => f.clone(),
        })));
    }
    if commands > 0 {
        note.push_str("\nChanges made by commands were not rewound.");
    }
    note.push_str("\nRead a file again before relying on what you remember of it.");
    note
}

/// Records the rewind in `Session.meta.file_rewinds` (an undo also marks the rewind it undid) and
/// queues the note for the model (an undo first withdraws the undone rewind's note if the model has
/// not seen it yet; then it needs none of its own).
pub(crate) fn book(g: &mut Guard<'_>, anchor: &Anchor, rewind_id: &str, applied: &Applied) {
    let now = codado_core::now_ms();
    let mut list = FileRewindRecord::list_from_meta(&g.session.meta);
    let mut note = applied.note.clone();
    let (message_id, undoes) = match &anchor.target {
        Target::Message { id, .. } => (Some(id.clone()), None),
        Target::Undo { rewind_id: undone } => {
            if let Some(r) = list.iter_mut().find(|r| &r.id == undone) {
                r.undone_at = Some(now);
            }
            let withdrawn = format!("{REWIND_NOTE_PREFIX}{undone}");
            let before = g.session.queued.len();
            g.session.queued.retain(|q| q.client_msg_id.as_deref() != Some(withdrawn.as_str()));
            if g.session.queued.len() != before {
                note = None;
            }
            (None, Some(undone.clone()))
        }
    };
    let files = applied.result.restored.len() + applied.result.deleted.len();
    list.insert(
        0,
        FileRewindRecord {
            id: rewind_id.to_owned(),
            message_id,
            undoes,
            at: now,
            files: u32::try_from(files).unwrap_or(u32::MAX),
            undone_at: None,
        },
    );
    FileRewindRecord::store_list(&list, &mut g.session.meta);
    if let Some(text) = note {
        g.session.queued.push(codado_core::QueuedMessage {
            id: MessageId::new(),
            text,
            attachments: Vec::new(),
            delivery: codado_core::Delivery::Queue,
            origin: codado_core::MessageOrigin::System,
            created_at: now,
            client_msg_id: Some(format!("{REWIND_NOTE_PREFIX}{rewind_id}")),
            keep_tools: false,
            quick_reply: None,
        });
    }
    g.touch();
    g.upserted();
}

/// Refuses a rewind while one of the session's agents runs, or a background job (`shell` with
/// `background`) of the session or of one of its agents: either could write a file being
/// restored, and a job outlives the turn that started it.
pub(crate) fn refuse_running_agents(hub: &HubInner, lead: &SessionId) -> HubResult<()> {
    let mut jobs = Vec::new();
    for (id, depth) in hub.agents.tree(lead) {
        jobs.extend(hub.jobs.running(&id));
        if depth == 0 {
            continue;
        }
        let Some(shared) = hub.live_shared(&id) else { continue };
        if session::was_running(shared.lock().session.status) {
            return Err(HubError::Invalid("an agent of this session is running; stop it first".into()));
        }
    }
    if jobs.is_empty() {
        return Ok(());
    }
    const NAMED: usize = 5;
    let mut names: Vec<String> = jobs
        .iter()
        .take(NAMED)
        .map(|j| {
            let first = j.command.lines().next().unwrap_or("").chars().take(60).collect::<String>();
            format!("{} (`{first}`)", j.id)
        })
        .collect();
    if jobs.len() > NAMED {
        names.push(format!("{} more", jobs.len() - NAMED));
    }
    Err(HubError::Invalid(format!(
        "background job(s) of this session or its agents are still running and could change the files being restored: {}. Stop them first (job_kill, or the jobs list).",
        names.join(", ")
    )))
}

/// Whether a path a removed message changed (as `compact::modified_paths` names it, relative to
/// `cwd` or absolute) is one the rewind covered.
pub(crate) fn covers(covered: &HashSet<Vec<String>>, cwd: &Path, path: &str) -> bool {
    let p = Path::new(path);
    let abs = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    covered.contains(&key(&abs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: i64, path: &str, before: Option<&str>, after: Option<&str>) -> FileChangeRecord {
        FileChangeRecord {
            id,
            session_id: "ses_a".into(),
            path: path.into(),
            before_sha: before.map(str::to_owned),
            blob: before.map(str::to_owned),
            after_sha: after.map(str::to_owned),
            tool: "edit".into(),
            ..FileChangeRecord::default()
        }
    }

    #[test]
    fn a_plan_goes_back_to_the_first_change_and_expects_the_last() {
        let cwd = Path::new(if cfg!(windows) { "C:\\w" } else { "/w" });
        let a = cwd.join("a.rs").to_string_lossy().into_owned();
        let b = cwd.join("sub").join("b.rs").to_string_lossy().into_owned();
        let records =
            vec![rec(1, &a, Some("s0"), Some("s1")), rec(2, &b, None, Some("t1")), rec(3, &a, Some("s1"), Some("s2"))];
        let plans = plan_files(&records, cwd);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].display, "a.rs");
        assert_eq!((plans[0].target_sha.as_deref(), plans[0].expected_sha.as_deref()), (Some("s0"), Some("s2")));
        assert_eq!(plans[0].changes, 2);
        assert!(!plans[0].changed_between);
        assert_eq!(plans[1].display, "sub/b.rs");
        assert_eq!(plans[1].target_sha, None, "created by the agent: the rewind deletes it");
    }

    #[test]
    fn a_change_made_by_someone_else_between_two_edits_is_flagged() {
        let cwd = Path::new(if cfg!(windows) { "C:\\w" } else { "/w" });
        let a = cwd.join("a.rs").to_string_lossy().into_owned();
        let records = vec![rec(1, &a, Some("s0"), Some("s1")), rec(2, &a, Some("user"), Some("s2"))];
        assert!(plan_files(&records, cwd)[0].changed_between);
    }

    #[test]
    fn a_change_whose_prior_state_is_unknown_is_never_taken_for_a_creation() {
        let cwd = Path::new(if cfg!(windows) { "C:\\w" } else { "/w" });
        let a = cwd.join("a.rs").to_string_lossy().into_owned();
        // The recording failed (or this is what is left of expired history): no digest, a reason.
        let mut failed = rec(1, &a, None, Some("s1"));
        failed.dropped = Some(dropped::ERROR.into());
        let plan = &plan_files(&[failed], cwd)[0];
        assert!(unknown_target(plan, MB).is_some_and(|r| r.contains("could not be saved")));
        let mut expired = rec(1, &a, None, Some("s1"));
        expired.dropped = Some(dropped::EXPIRED.into());
        assert!(unknown_target(&plan_files(&[expired], cwd)[0], MB).is_some_and(|r| r.contains("keep_days")));
        // A file the agent created, and content that was only not kept, are known states.
        assert!(unknown_target(&plan_files(&[rec(1, &a, None, Some("s1"))], cwd)[0], MB).is_none());
        let mut large = rec(1, &a, Some("s0"), Some("s1"));
        (large.blob, large.dropped) = (None, Some(dropped::TOO_LARGE.into()));
        assert!(unknown_target(&plan_files(&[large], cwd)[0], MB).is_none());
    }

    #[test]
    fn only_a_regular_file_with_one_name_within_the_size_limit_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let (f, missing) = (dir.path().join("f.txt"), dir.path().join("missing.txt"));
        std::fs::write(&f, "hello\n").unwrap();
        let disk = inspect(&f, None, MB).unwrap();
        assert_eq!(disk.bytes.as_deref(), Some(&b"hello\n"[..]));
        assert_eq!(disk.sha.as_deref(), Some(codado_store::sha256_hex(b"hello\n").as_str()));
        assert!(inspect(&missing, None, MB).unwrap().bytes.is_none());
        assert!(inspect(&f, None, 5).unwrap_err().contains("larger than"), "6 bytes over a 5-byte limit");
        assert!(inspect(dir.path(), None, MB).unwrap_err().contains("folder"));
        let other = dir.path().join("other.txt");
        if std::fs::hard_link(&f, &other).is_ok() {
            assert!(inspect(&f, None, MB).unwrap_err().contains("hard link"));
            std::fs::remove_file(&other).unwrap();
            assert!(inspect(&f, None, MB).is_ok());
        }
        let elsewhere = tempfile::tempdir().unwrap();
        let recorded = real_path(elsewhere.path()).to_string_lossy().into_owned();
        assert!(inspect(&f, Some(&recorded), MB).unwrap_err().contains("folder now leads"));
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_the_file_is_refused_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("f.txt");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("skipped: mkfifo is not available");
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(inspect(&fifo, None, MB)).ok());
        let got = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("inspecting a pipe must not block");
        assert!(got.is_err_and(|r| r.contains("regular file")));
    }

    #[test]
    fn writing_back_refuses_a_file_that_changed_since_the_plan_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        std::fs::write(&f, "agent\n").unwrap();
        let seen = codado_store::sha256_hex(b"agent\n");
        let parent = real_path(dir.path()).to_string_lossy().into_owned();
        std::fs::write(&f, "user\n").unwrap();
        let e = write_back(&f, Some(&parent), Some(&seen), Some(b"orig\n".to_vec()), MB).unwrap_err();
        assert!(e.to_string().contains("changed while the rewind ran"), "{e}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "user\n");
        // As planned: replaced, and no temporary file is left.
        let seen = codado_store::sha256_hex(b"user\n");
        write_back(&f, Some(&parent), Some(&seen), Some(b"orig\n".to_vec()), MB).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "orig\n");
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("f.txt")]);
        // A file that appeared where the plan saw none is not deleted, nor overwritten.
        let e = write_back(&f, Some(&parent), None, None, MB).unwrap_err();
        assert!(e.to_string().contains("changed while the rewind ran"), "{e}");
        assert!(f.exists());
    }

    #[test]
    fn binary_content_gets_no_diff() {
        assert!(is_binary(b"\x89PNG\0\0"));
        assert!(is_binary(&[0xff, 0xfe, 0x41]));
        assert!(!is_binary("ação\n".as_bytes()));
    }

    #[test]
    fn the_note_names_what_was_and_was_not_rewound() {
        let target = Target::Message { id: MessageId::new(), seq: 3, created_at: 0, snippet: "add a cache".into() };
        let note = rewind_note(&target, &["a.rs".into()], &[("b.rs".into(), Some("the user kept it".into()))], 2);
        assert!(note.contains("before their message \"add a cache\""), "{note}");
        assert!(note.contains("- a.rs\nThese stay as they are now:\n- b.rs (the user kept it)"), "{note}");
        assert!(note.contains("commands were not rewound"), "{note}");
        let undo = rewind_note(&Target::Undo { rewind_id: "rwd_1".into() }, &["a.rs".into()], &[], 0);
        assert!(undo.starts_with("The user undid a rewind"), "{undo}");
        assert!(!undo.contains("commands"), "{undo}");
    }

    #[test]
    fn rewind_ids_are_distinct() {
        let (a, b) = (new_rewind_id(), new_rewind_id());
        assert!(a.starts_with("rwd_") && a != b, "{a} {b}");
    }
}
