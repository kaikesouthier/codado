//! Pure application state: consumes client events, terminal events and action results; emits
//! [`Action`]s for the runtime; renders into a ratatui `Frame`. No I/O happens here.

mod input;
mod resync;
mod ui;

use crate::commands::{McpCmd, SlashCommand};
use crate::editor::{Editor, PasteBlock};
use crate::mentions::FileIndex;
use crate::overlays::{ImageState, ImageViewer, ModelPicker, Overlay, SessionSwitcher, ViewerProto};
use crate::paste::PasteBurst;
use crate::sidebar;
use crate::status::ConnState;
use codado_client::{ClientEvent, SyncedSnapshot};
use codado_core::protocol::{AgentMeta, Delta, Event, NoticeLevel, SessionSnapshot, WorktreeAction, WorktreeState};
use codado_core::state::SessionView;
use codado_core::{
    AttachmentId, AttachmentKind, AttachmentMeta, Delivery, Effort, Message, MessageId, MessageOrigin, ModelInfo, ModelRef, Part,
    PermissionDecision, PermissionMode, PermissionRequest, QueuedMessage, RequestId, Role, Session, SessionId,
    SessionStatus, ToolCallPart, ToolState,
};
use codado_view::{ColorDepth, Theme, Transcript, TranscriptOptions};
use image::DynamicImage;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui_image::picker::Picker;
use ratatui_image::thread::{ResizeRequest, ResizeResponse, ThreadProtocol};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub cwd: String,
    pub collapse_reasoning: bool,
    pub mouse: bool,
    pub inline_images: bool,
    pub default_model: Option<ModelRef>,
}

/// Side effects the runtime performs for the app.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    ListSessions,
    ListModels,
    CreateSession { cwd: String, model: Option<ModelRef> },
    /// Subscribe + fetch snapshot.
    OpenSession(SessionId),
    CloseSession(SessionId),
    SendMessage { session_id: SessionId, text: String, attachments: Vec<AttachmentId>, delivery: Delivery },
    /// Upload bytes (clipboard image, dropped file, @mention) and attach them to the draft.
    UploadAttachment { session_id: Option<SessionId>, name: String, mime: String, bytes: Vec<u8> },
    /// Read a local file and upload it (the runtime does the I/O).
    AttachPath { session_id: Option<SessionId>, path: String },
    /// Read an image (or text) from the system clipboard and upload it.
    PasteClipboard { session_id: Option<SessionId> },
    Abort(SessionId),
    RespondPermission { request_id: RequestId, decision: PermissionDecision, note: Option<String> },
    /// "Always allow" with one of the request's broader choices (an MCP server's every tool).
    AllowAlwaysWide { request_id: RequestId, pattern: String },
    /// `/mcp …` for the session's directory (its project's `.mcp.json` servers).
    Mcp { cwd: String, op: McpCmd },
    /// `/server:prompt …`: fills the prompt in and sends it.
    McpPrompt { session_id: SessionId, server: String, prompt: String, args: String, typed: String },
    /// Approve or refuse a project's MCP server after the user saw its entry (`fingerprint`).
    TrustMcp { project: String, name: String, allow: bool, fingerprint: String },
    SetModel { session_id: SessionId, model: ModelRef, effort: Option<Effort> },
    SetPermissionMode { session_id: SessionId, mode: PermissionMode },
    CompactSession { session_id: SessionId, focus: Option<String> },
    /// Fork at a message; the fork comes back as `SessionCreated`.
    ForkSession { session_id: SessionId, message_id: MessageId },
    /// That message and what followed leave the context; its text comes back as `PastedText`.
    RewindSession { session_id: SessionId, message_id: MessageId },
    /// What rewinding the files to just before that message would do (a notice).
    PreviewFileRewind { session_id: SessionId, message_id: MessageId },
    /// Rewinds the files to just before `message_id`, or undoes the rewind `rewind_id`; conflicts
    /// are kept (docs/CHECKPOINTS_PLAN.md).
    RewindFiles { session_id: SessionId, message_id: Option<MessageId>, rewind_id: Option<String> },
    RenameSession { session_id: SessionId, title: String },
    DeleteSession(SessionId),
    /// An agent's worktree: `None` shows its changes (`/worktree`).
    ResolveWorktree { session_id: SessionId, action: Option<WorktreeAction> },
    /// A session's agent defaults (`/worktrees`, `/manager`); `None` keeps a value.
    SetAgentOptions { session_id: SessionId, worktrees: Option<bool>, manager: Option<bool> },
    Quit,
    /// Re-fetch live model lists from every provider (`refresh_models`).
    RefreshModels,
    /// Re-fetch a snapshot of an already open session (after a reconnect), with its stream
    /// position (`ActionResult::SyncedSnapshot`).
    RefreshSession(SessionId),
    /// Download attachment bytes and decode them as an image for the viewer.
    DownloadAttachment { id: AttachmentId },
    /// Walk `root` for `@` mention completion.
    IndexFiles { root: String },
}

/// Results of actions, fed back into the app.
#[derive(Clone, Debug)]
pub enum ActionResult {
    Sessions(Vec<Session>),
    Models(Vec<ModelInfo>),
    SessionCreated(Session),
    /// A snapshot without a stream position: shown as it is, as if it reflected every client
    /// event received so far. The runtime sends `SyncedSnapshot`.
    Snapshot(SessionSnapshot),
    /// A snapshot with its place in the client's event stream (`OpenSession`, `RefreshSession`).
    /// The session becomes the snapshot plus the events received after that place.
    SyncedSnapshot(SyncedSnapshot),
    Attached(AttachmentMeta),
    /// Clipboard had text, not an image: insert into the editor.
    PastedText(String),
    Error(String),
    /// Informational message for the notice area.
    Info(String),
    /// Lines to read in a panel of their own (`/mcp`).
    Text { title: String, lines: Vec<String> },
    /// Lines to read, then `action` if the user confirms with `y` (`/mcp trust`).
    Confirm { title: String, lines: Vec<String>, yes: String, action: Box<Action> },
    /// `AttachPath` failed (e.g. a pasted path that is not a file).
    AttachFailed { path: String, error: String },
    /// File list for `@` completion.
    Files { root: String, files: Vec<String> },
    ImageLoaded { id: AttachmentId, image: Arc<DynamicImage> },
    ImageFailed { id: AttachmentId, error: String },
    /// `OpenSession` failed (deleted, daemon error): stop showing it as loading.
    OpenFailed { id: SessionId, error: String },
    /// `RefreshSession` failed: the transcript keeps what it shows, plus the events held back
    /// while the snapshot was awaited.
    RefreshFailed { id: SessionId, error: String },
    /// `Abort` handed back the session's queued messages: they return to its composer.
    QueueReturned { session_id: SessionId, messages: Vec<QueuedMessage> },
}

/// How the TUI picks its session at startup.
#[derive(Clone, Debug, Default)]
pub struct StartupOptions {
    pub session: Option<SessionId>,
    pub new_session: bool,
    pub model: Option<ModelRef>,
    pub initial_prompt: Option<String>,
}

#[derive(Default)]
struct Startup {
    opts: StartupOptions,
    resolved: bool,
    prompt_target: Option<SessionId>,
    /// The session list arrived at least once.
    listed: bool,
}

/// The draft being composed: editor text plus attachment chips.
#[derive(Default)]
pub(crate) struct Composer {
    editor: Editor,
    attachments: Vec<AttachmentMeta>,
    /// Index into the session history while browsing with Up/Down.
    history_pos: Option<usize>,
    /// The draft saved when history browsing started.
    history_draft: Option<(String, Vec<PasteBlock>)>,
}

impl Composer {
    fn is_empty(&self) -> bool {
        self.editor.is_empty() && self.attachments.is_empty()
    }
}

#[derive(Default)]
struct RateMeter {
    samples: VecDeque<(Instant, usize)>,
}

impl RateMeter {
    const WINDOW: Duration = Duration::from_secs(3);

    fn push(&mut self, now: Instant, chars: usize) {
        self.samples.push_back((now, chars));
        while self.samples.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) > Self::WINDOW) {
            self.samples.pop_front();
        }
    }

    /// Estimated tokens per second (≈4 chars per token) while deltas keep arriving.
    fn rate(&self, now: Instant) -> Option<f64> {
        let (last, _) = self.samples.back()?;
        if now.saturating_duration_since(*last) > Duration::from_secs(2) {
            return None;
        }
        let (first, _) = self.samples.front()?;
        let span = now.saturating_duration_since(*first).as_secs_f64().max(1.0);
        let chars: usize = self.samples.iter().map(|(_, n)| n).sum();
        Some(chars as f64 / 4.0 / span)
    }
}

/// What the session's tool calls tell the UI: background shells not yet seen to finish, and
/// the latest todo list (used when the daemon does not fill `Session::todos`).
#[derive(Default)]
struct ToolTracker {
    running: HashSet<String>,
    todos: Option<Vec<codado_core::TodoItem>>,
}

impl ToolTracker {
    fn job_id_from(part: &ToolCallPart) -> Option<String> {
        let out = part.output.as_ref()?;
        if let Some(id) = out.metadata.get("job_id").and_then(|v| v.as_str()) {
            return Some(id.to_owned());
        }
        out.content
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .find(|w| w.starts_with("job_") && w.len() > 4)
            .map(str::to_owned)
    }

    fn observe(&mut self, part: &ToolCallPart) {
        if !part.state.is_terminal() {
            return;
        }
        let input: serde_json::Value = serde_json::from_str(&part.input).unwrap_or_default();
        let input_job = input.get("job_id").and_then(|v| v.as_str()).map(str::to_owned);
        match part.name.as_str() {
            "todo" | "todowrite" | "todo_write" => {
                let from_meta = part.output.as_ref().and_then(|o| o.metadata.get("todos")).cloned();
                let from_input = input.get("items").or_else(|| input.get("todos")).cloned();
                if let Some(items) = from_meta.or(from_input).and_then(|v| serde_json::from_value(v).ok()) {
                    self.todos = Some(items);
                }
            }
            "shell" => {
                let background = ["background", "run_in_background"]
                    .iter()
                    .any(|k| input.get(*k).and_then(|v| v.as_bool()).unwrap_or(false));
                // The tool waits briefly for early exits and reports `running: false` then.
                let exited = part.output.as_ref().and_then(|o| o.metadata.get("running")).and_then(|v| v.as_bool()) == Some(false);
                if background
                    && !exited
                    && part.state == ToolState::Completed
                    && let Some(id) = Self::job_id_from(part)
                {
                    self.running.insert(id);
                }
            }
            "job_kill" => {
                if let Some(id) = input_job {
                    self.running.remove(&id);
                }
            }
            "job_output" => {
                let Some(id) = input_job else { return };
                let meta = part.output.as_ref().map(|o| &o.metadata);
                let finished = meta.is_some_and(|m| {
                    m.get("running").and_then(|v| v.as_bool()) == Some(false)
                        || m.get("exit_code").is_some_and(|v| !v.is_null())
                        || matches!(m.get("status").and_then(|v| v.as_str()), Some("exited" | "killed" | "finished" | "done"))
                });
                if finished {
                    self.running.remove(&id);
                }
            }
            _ => {}
        }
    }

    fn scan(messages: &[Message]) -> Self {
        let mut t = Self::default();
        for m in messages {
            for p in &m.parts {
                if let Part::ToolCall(tc) = p {
                    t.observe(tc);
                }
            }
        }
        t
    }
}

#[derive(Default)]
struct SessionState {
    transcript: Option<Transcript>,
    loading: bool,
    /// Lines scrolled up from the bottom (0 = following the output).
    scroll: usize,
    /// Largest valid `scroll` at the last draw.
    max_scroll: usize,
    new_below: bool,
    unread: bool,
    pending: Vec<PermissionRequest>,
    history: Vec<String>,
    rate: RateMeter,
    tools: ToolTracker,
    /// This session's events (with stream positions) while a snapshot of it is in flight, and
    /// the position of the last snapshot applied (see `resync`).
    sync: resync::SyncLog,
}

struct Notice {
    level: NoticeLevel,
    text: String,
    at: Instant,
}

impl Notice {
    fn ttl(&self) -> Duration {
        match self.level {
            NoticeLevel::Info => Duration::from_secs(6),
            NoticeLevel::Warn => Duration::from_secs(10),
            NoticeLevel::Error => Duration::from_secs(20),
        }
    }
}

struct QueuedLocal {
    session: SessionId,
    text: String,
    delivery: Delivery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompKind {
    Command,
    Arg,
    File,
}

#[derive(Clone, Debug)]
struct CompItem {
    label: String,
    /// Faint text right after the label (command arguments).
    hint: String,
    detail: String,
    insert: String,
    positions: Vec<usize>,
    /// Accepting with Enter runs the command right away.
    run: bool,
}

struct Completion {
    kind: CompKind,
    /// Byte range of the composer text being completed.
    start: usize,
    end: usize,
    items: Vec<CompItem>,
    selected: usize,
    /// Shown instead of items (e.g. "indexing files…").
    status: Option<String>,
}

/// Rects of the last draw, for mouse hit-testing and scroll math.
#[derive(Default, Clone)]
struct LastLayout {
    area: Rect,
    sidebar: Option<Rect>,
    sidebar_rows: Vec<(u16, SessionId)>,
    transcript: Rect,
    new_pill: Option<Rect>,
}

/// Image display support provided by the runtime (terminal-specific protocol + encoder thread).
pub struct ImageSupport {
    pub picker: Picker,
    pub encoder: std::sync::mpsc::Sender<ResizeRequest>,
}

const MAX_OPEN_SESSIONS: usize = 8;
const CTRL_C_WINDOW: Duration = Duration::from_secs(1);
const SPINNER_EVERY: Duration = Duration::from_millis(100);

pub struct App {
    config: AppConfig,
    startup: Startup,
    now: Instant,
    conn: ConnState,
    sessions: Vec<Session>,
    states: HashMap<SessionId, SessionState>,
    /// Subscribed sessions, most recently focused first.
    open: Vec<SessionId>,
    current: Option<SessionId>,
    models: Vec<ModelInfo>,
    composer: Composer,
    drafts: HashMap<SessionId, Composer>,
    overlay: Option<Overlay>,
    completion: Option<Completion>,
    /// Token start for which the user dismissed the completion popup.
    completion_dismissed: Option<usize>,
    burst: PasteBurst,
    perm_note: Option<(RequestId, Editor)>,
    sidebar_on: bool,
    sidebar_scroll: usize,
    notices: Vec<Notice>,
    quit: bool,
    ctrl_c_at: Option<Instant>,
    dirty: bool,
    full_redraw: bool,
    spinner: usize,
    last_spin: Instant,
    layout: LastLayout,
    file_index: Option<FileIndex>,
    file_index_loading: Option<String>,
    transcript_opts: TranscriptOptions,
    theme: Option<Theme>,
    /// Pasted text that looked like a single path: inserted as text if attaching fails.
    paste_fallback: HashMap<String, String>,
    images: HashMap<AttachmentId, Arc<DynamicImage>>,
    image_support: Option<ImageSupport>,
    fake_cursor: bool,
    queued_local: Vec<QueuedLocal>,
    awaiting_created: bool,
    /// Actions produced outside an event handler (timer-driven paste flushes).
    deferred: Vec<Action>,
    /// Fixed wall clock (ms) for deterministic snapshots; `None` = real time.
    wall_clock: Option<i64>,
    color_depth: ColorDepth,
    /// Sessions deleted while the TUI runs: a snapshot or session list taken before the
    /// deletion may arrive after its `session_deleted` and must not bring them back.
    deleted: HashSet<SessionId>,
    /// Stream position of the last client event received: every `ClientEvent` counts, from 1,
    /// as codado-client numbers them for `SyncedSnapshot::stream_pos` (see `resync`).
    received: u64,
}

impl App {
    pub fn new(config: AppConfig) -> Self {
        let now = Instant::now();
        let transcript_opts = TranscriptOptions { collapse_reasoning: config.collapse_reasoning, expand_tools: false };
        Self {
            config,
            startup: Startup::default(),
            now,
            conn: ConnState::Connecting,
            sessions: Vec::new(),
            states: HashMap::new(),
            open: Vec::new(),
            current: None,
            models: Vec::new(),
            composer: Composer::default(),
            drafts: HashMap::new(),
            overlay: None,
            completion: None,
            completion_dismissed: None,
            burst: PasteBurst::default(),
            perm_note: None,
            sidebar_on: true,
            sidebar_scroll: 0,
            notices: Vec::new(),
            quit: false,
            ctrl_c_at: None,
            dirty: true,
            full_redraw: false,
            spinner: 0,
            last_spin: now,
            layout: LastLayout::default(),
            file_index: None,
            file_index_loading: None,
            transcript_opts,
            theme: None,
            paste_fallback: HashMap::new(),
            images: HashMap::new(),
            image_support: None,
            fake_cursor: false,
            queued_local: Vec::new(),
            awaiting_created: false,
            deferred: Vec::new(),
            wall_clock: None,
            color_depth: ColorDepth::TrueColor,
            deleted: HashSet::new(),
            received: 0,
        }
    }

    /// How the session is chosen once the session list arrives. Call before `startup_actions`.
    pub fn set_startup(&mut self, opts: StartupOptions) {
        self.startup = Startup { opts, ..Startup::default() };
    }

    /// Terminal image support (protocol picker + encoder thread). Without it the viewer
    /// falls back to inline halfblocks.
    pub fn set_image_support(&mut self, support: ImageSupport) {
        self.image_support = Some(support);
    }

    /// Draws a reversed cell at the cursor (headless snapshots have no terminal cursor).
    pub fn set_fake_cursor(&mut self, on: bool) {
        self.fake_cursor = on;
    }

    /// Pins the wall clock used for relative ages (snapshots).
    pub fn set_wall_clock(&mut self, ms: i64) {
        self.wall_clock = Some(ms);
    }

    /// Updates the connection indicator (the runtime calls this around the initial connect).
    pub fn set_connection(&mut self, state: ConnState) {
        if self.conn != state {
            self.conn = state;
            self.dirty = true;
        }
    }

    /// Actions produced by `tick` (e.g. a paste burst that turned out to be a dropped file).
    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.deferred)
    }

    /// True once after Ctrl+L: the runtime clears the terminal before the next draw.
    pub fn take_full_redraw(&mut self) -> bool {
        std::mem::take(&mut self.full_redraw)
    }

    /// The focused transcript has a running tool or a streaming tail to animate.
    fn transcript_animating(&self) -> bool {
        self.current_state().and_then(|s| s.transcript.as_ref()).is_some_and(|t| t.is_animating())
    }

    /// Converts every color of the next frames for terminals without 24-bit color.
    pub fn set_color_depth(&mut self, depth: ColorDepth) {
        self.color_depth = depth;
        self.dirty = true;
    }

    /// True while anything is streaming (the runtime raises the timer resolution).
    pub fn is_streaming(&self) -> bool {
        self.sessions.iter().any(|s| s.status == SessionStatus::Running)
    }

    /// True while timers are pending (spinners, notices, paste bursts, double Ctrl+C).
    pub fn wants_tick(&self) -> bool {
        self.dirty
            || self.is_streaming()
            || self.transcript_animating()
            || !self.notices.is_empty()
            || self.burst.wants_tick(self.now.max(Instant::now()))
            || self.ctrl_c_at.is_some()
    }

    /// Actions to run right after connecting (list sessions, models...).
    pub fn startup_actions(&mut self) -> Vec<Action> {
        self.conn = ConnState::Connected;
        self.dirty = true;
        let mut out = vec![Action::ListSessions, Action::ListModels];
        if let Some(id) = self.startup.opts.session.clone() {
            self.startup.resolved = true;
            self.startup.prompt_target = Some(id.clone());
            self.focus_session(id, &mut out);
        }
        out
    }

    /// Takes every event of the client's event stream, exactly once and in the order the client
    /// delivers them: the app numbers them to place snapshots in the stream (see
    /// `ActionResult::SyncedSnapshot`), so an event that did not come from that stream, or one
    /// left out, would misplace every later snapshot.
    pub fn on_client_event(&mut self, ev: ClientEvent) -> Vec<Action> {
        let mut out = Vec::new();
        // The client counts every variant, and keeps counting across reconnects.
        self.received += 1;
        match ev {
            ClientEvent::Event(e) => self.on_event(e, self.received, &mut out),
            ClientEvent::Disconnected => {
                self.conn = ConnState::Reconnecting;
                self.dirty = true;
            }
            ClientEvent::Reconnected => {
                self.conn = ConnState::Connected;
                self.dirty = true;
                out.push(Action::ListSessions);
                out.push(Action::ListModels);
                // Whatever happened while disconnected is only in fresh snapshots. Positions go
                // on counting, so these sit after `Reconnected`; a snapshot from before the
                // disconnect that is answered late is older than them and dropped.
                self.refresh_open(&mut out);
            }
        }
        out
    }

    /// Re-fetches a snapshot of every open session (what a reconnect does). Each one replaces the
    /// session's transcript, together with the events received after the daemon took it; until
    /// it arrives, the session's events wait for it.
    pub fn refresh_open_sessions(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        self.refresh_open(&mut out);
        out
    }

    fn refresh_open(&mut self, out: &mut Vec<Action>) {
        for id in self.open.clone() {
            self.refresh_session(id, out);
        }
    }

    fn refresh_session(&mut self, id: SessionId, out: &mut Vec<Action>) {
        let received = self.received;
        self.state_mut(&id).sync.begin(received);
        out.push(Action::RefreshSession(id));
    }

    pub fn on_action_result(&mut self, result: ActionResult) -> Vec<Action> {
        let mut out = Vec::new();
        self.dirty = true;
        match result {
            ActionResult::Sessions(list) => {
                let known: HashSet<SessionId> = list.iter().map(|s| s.id.clone()).collect();
                for s in list {
                    if self.deleted.contains(&s.id) {
                        continue;
                    }
                    if matches!(s.status, SessionStatus::Idle | SessionStatus::Error)
                        && let Some(st) = self.states.get_mut(&s.id)
                    {
                        st.pending.clear();
                    }
                    self.upsert_session(s);
                }
                // Sessions deleted while we were disconnected.
                let gone: Vec<SessionId> = self.sessions.iter().filter(|s| !known.contains(&s.id)).map(|s| s.id.clone()).collect();
                for id in gone {
                    if Some(&id) != self.current.as_ref() {
                        self.remove_session(&id, &mut out);
                    }
                }
                self.startup.listed = true;
                if !self.startup.resolved {
                    self.resolve_startup(&mut out);
                }
            }
            ActionResult::Models(models) => {
                self.models = models;
                if let Some(Overlay::Models(p)) = &mut self.overlay {
                    p.loading = false;
                    p.refilter(&self.models);
                }
            }
            ActionResult::SessionCreated(session) => {
                let id = session.id.clone();
                self.upsert_session(session);
                if self.awaiting_created {
                    self.awaiting_created = false;
                    if self.startup.prompt_target.is_none() && self.startup.opts.initial_prompt.is_some() {
                        self.startup.prompt_target = Some(id.clone());
                    }
                    self.focus_session(id, &mut out);
                }
            }
            ActionResult::Snapshot(snap) => self.apply_snapshot(snap, None, &mut out),
            ActionResult::SyncedSnapshot(SyncedSnapshot { snapshot, stream_pos }) => {
                self.apply_snapshot(snapshot, Some(stream_pos), &mut out)
            }
            ActionResult::Attached(meta) => {
                if let Some(p) = meta.source_path.as_ref() {
                    self.paste_fallback.remove(p);
                }
                if !self.composer.attachments.iter().any(|a| a.id == meta.id) {
                    self.composer.attachments.push(meta);
                }
            }
            ActionResult::PastedText(text) => self.insert_paste(text, &mut out),
            ActionResult::Error(e) => self.notice(NoticeLevel::Error, e),
            ActionResult::Info(m) => self.notice(NoticeLevel::Info, m),
            ActionResult::Text { title, lines } => self.overlay = Some(Overlay::Text { title, lines, scroll: 0 }),
            ActionResult::Confirm { title, lines, yes, action } => self.overlay = Some(Overlay::Confirm { title, lines, yes, action, scroll: 0 }),
            ActionResult::AttachFailed { path, error } => match self.paste_fallback.remove(&path) {
                Some(text) => {
                    self.composer.editor.paste(&text);
                    self.after_edit(&mut out);
                }
                None => self.notice(NoticeLevel::Error, format!("cannot attach {path}: {error}")),
            },
            ActionResult::Files { root, files } => {
                if self.file_index_loading.as_deref() == Some(root.as_str()) {
                    self.file_index_loading = None;
                }
                self.file_index = Some(FileIndex::new(root, files));
                self.update_completion(&mut out);
            }
            ActionResult::ImageLoaded { id, image } => {
                self.images.insert(id.clone(), image.clone());
                if self.images.len() > 16 {
                    let keep: HashSet<AttachmentId> = self.viewer_ids();
                    self.images.retain(|k, _| keep.contains(k) || *k == id);
                }
                self.set_viewer_image(&id, image);
            }
            ActionResult::OpenFailed { id, error } => {
                self.notice(NoticeLevel::Error, format!("cannot open session: {error}"));
                self.open.retain(|s| *s != id);
                if let Some(st) = self.states.get_mut(&id) {
                    st.loading = false;
                    st.transcript = None;
                    // No transcript to show the held events on.
                    st.sync.abandon();
                }
                if self.current.as_ref() == Some(&id) {
                    // A stale --session id or a session deleted meanwhile: fall back to the
                    // usual choice once the list is known.
                    self.current = None;
                    self.sessions.retain(|s| s.id != id);
                    self.startup.prompt_target = None;
                    self.startup.resolved = false;
                    // Choose like a plain start once the list is known (now, or when it arrives).
                    if self.startup.listed {
                        self.resolve_startup(&mut out);
                    }
                }
            }
            ActionResult::ImageFailed { id, error } => {
                if let Some(Overlay::Image(v)) = &mut self.overlay
                    && v.current().is_some_and(|m| m.id == id)
                {
                    v.state = ImageState::Failed(error);
                }
            }
            ActionResult::RefreshFailed { id, error } => {
                self.notice(NoticeLevel::Error, format!("cannot reload session: {error}"));
                self.abandon_sync(&id);
            }
            ActionResult::QueueReturned { session_id, messages } => self.restore_queued(session_id, messages, &mut out),
        }
        out
    }

    /// Puts the prompts an abort took out of the queue back into their session's composer, so
    /// they can be edited and sent again instead of being lost. Only user prompts become drafts
    /// (module and system notes do not). Attachments cannot come back as chips: the daemon
    /// returns their ids, not their metadata.
    fn restore_queued(&mut self, session_id: SessionId, messages: Vec<QueuedMessage>, out: &mut Vec<Action>) {
        self.queued_local.retain(|q| q.session != session_id);
        let mut attachments = 0;
        let texts: Vec<String> = messages
            .into_iter()
            .filter(|m| m.origin == MessageOrigin::User)
            .filter_map(|m| {
                attachments += m.attachments.len();
                let text = m.text.trim();
                (!text.is_empty()).then(|| text.to_owned())
            })
            .collect();
        if texts.is_empty() {
            return;
        }
        let restored = texts.join("\n\n");
        let focused = self.current.as_ref() == Some(&session_id);
        let composer = if focused { &mut self.composer } else { self.drafts.entry(session_id).or_default() };
        if !composer.editor.is_blank() {
            composer.editor.insert_str("\n\n");
        }
        composer.editor.paste(&restored);
        if focused {
            self.after_edit(out);
        }
        let n = texts.len();
        let what = if n == 1 { "the queued message is".to_owned() } else { format!("{n} queued messages are") };
        let note = if attachments > 0 { " (without their attachments)" } else { "" };
        self.notice(NoticeLevel::Info, format!("{what} back in the composer{note}"));
    }

    /// The runtime's encoder thread finished resizing an image for the viewer.
    pub fn on_image_encoded(&mut self, response: ResizeResponse) {
        if let Some(Overlay::Image(v)) = &mut self.overlay
            && let ImageState::Ready { proto: Some(ViewerProto::Threaded(p)), .. } = &mut v.state
        {
            p.update_resized_protocol(response);
            self.dirty = true;
        }
    }

    /// Advances spinners/timers. Returns true if a redraw is needed.
    pub fn tick(&mut self) -> bool {
        self.tick_at(Instant::now())
    }

    pub fn tick_at(&mut self, now: Instant) -> bool {
        self.now = now;
        let mut redraw = false;
        if (self.is_streaming() || self.transcript_animating()) && now.saturating_duration_since(self.last_spin) >= SPINNER_EVERY {
            self.spinner = self.spinner.wrapping_add(1);
            self.last_spin = now;
            let frame = self.spinner as u64;
            if let Some(t) = self.current_state_mut().and_then(|s| s.transcript.as_mut()) {
                t.set_spinner_frame(frame);
            }
            redraw = true;
        }
        let before = self.notices.len();
        self.notices.retain(|n| now.saturating_duration_since(n.at) < n.ttl());
        redraw |= before != self.notices.len();
        if let Some(text) = self.burst.tick(now) {
            let mut out = Vec::new();
            self.insert_paste(text, &mut out);
            self.deferred.extend(out);
            redraw = true;
        }
        if self.ctrl_c_at.is_some_and(|t| now.saturating_duration_since(t) > CTRL_C_WINDOW) {
            self.ctrl_c_at = None;
            redraw = true;
        }
        if redraw {
            self.dirty = true;
        }
        redraw || self.dirty
    }

    pub fn needs_redraw(&self) -> bool {
        self.dirty
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        self.render(frame);
        self.dirty = false;
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// What the transcript of an open session shows: its last snapshot plus every event applied
    /// since. `None` until the session is loaded. For tests and other front ends.
    pub fn session_view(&self, id: &SessionId) -> Option<&SessionView> {
        self.states.get(id)?.transcript.as_ref().map(|t| t.view())
    }

    // -----------------------------------------------------------------------------------------
    // Session bookkeeping

    fn session(&self, id: &SessionId) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == *id)
    }

    fn current_session(&self) -> Option<&Session> {
        self.current.as_ref().and_then(|id| self.session(id))
    }

    fn current_state(&self) -> Option<&SessionState> {
        self.current.as_ref().and_then(|id| self.states.get(id))
    }

    fn current_state_mut(&mut self) -> Option<&mut SessionState> {
        let id = self.current.clone()?;
        self.states.get_mut(&id)
    }

    fn state_mut(&mut self, id: &SessionId) -> &mut SessionState {
        self.states.entry(id.clone()).or_default()
    }

    /// The session's messages as far as they are loaded here.
    fn loaded_messages(&self, id: &SessionId) -> &[Message] {
        self.states.get(id).and_then(|st| st.transcript.as_ref()).map_or(&[], |t| t.view().messages.as_slice())
    }

    fn is_busy(&self, id: &SessionId) -> bool {
        self.session(id).is_some_and(|s| matches!(s.status, SessionStatus::Running | SessionStatus::AwaitingPermission))
    }

    fn upsert_session(&mut self, session: Session) {
        // Another client's Optimize panel: a hidden session (`list_sessions` leaves it out too).
        if session.meta.get(codado_core::protocol::PROMPT_HELPER_META_KEY).is_some() {
            return;
        }
        // Archived: out of the list (the desktop shows it under its Archived filter).
        if session.archived_at.is_some() {
            self.sessions.retain(|s| s.id != session.id);
            self.dirty = true;
            return;
        }
        let focused = self.current.as_ref() == Some(&session.id);
        let id = session.id.clone();
        match self.sessions.iter_mut().find(|s| s.id == id) {
            Some(existing) => {
                if !focused && session.message_count > existing.message_count {
                    self.states.entry(id.clone()).or_default().unread = true;
                }
                *existing = session;
            }
            None => {
                self.sessions.push(session);
                sidebar::order(&mut self.sessions);
            }
        }
        self.dirty = true;
    }

    fn remove_session(&mut self, id: &SessionId, out: &mut Vec<Action>) {
        self.sessions.retain(|s| s.id != *id);
        self.states.remove(id);
        self.drafts.remove(id);
        self.open.retain(|s| s != id);
        self.queued_local.retain(|q| q.session != *id);
        if self.current.as_ref() == Some(id) {
            self.current = None;
            self.composer = Composer::default();
            self.completion = None;
            self.perm_note = None;
            let cwd = normalize_cwd(&self.config.cwd);
            let next = self
                .sessions
                .iter()
                .filter(|s| normalize_cwd(&s.cwd) == cwd)
                .max_by_key(|s| s.updated_at)
                .or_else(|| self.sessions.first())
                .map(|s| s.id.clone());
            if let Some(next) = next {
                self.focus_session(next, out);
            }
        }
        if let Some(Overlay::Sessions(sw)) = &mut self.overlay {
            sw.refilter(&self.sessions);
        }
        self.dirty = true;
    }

    fn resolve_startup(&mut self, out: &mut Vec<Action>) {
        self.startup.resolved = true;
        if self.current.is_some() {
            return;
        }
        let cwd = normalize_cwd(&self.config.cwd);
        let pick = if self.startup.opts.new_session {
            None
        } else {
            self.sessions.iter().filter(|s| normalize_cwd(&s.cwd) == cwd).max_by_key(|s| s.updated_at).map(|s| s.id.clone())
        };
        match pick {
            Some(id) => {
                self.startup.prompt_target = Some(id.clone());
                self.focus_session(id, out);
            }
            None => self.create_session(out),
        }
    }

    fn create_session(&mut self, out: &mut Vec<Action>) {
        let model = self.startup.opts.model.clone().or_else(|| self.config.default_model.clone());
        self.awaiting_created = true;
        out.push(Action::CreateSession { cwd: self.config.cwd.clone(), model });
    }

    /// Makes `id` the focused session: swaps drafts, subscribes if needed, clears unread.
    fn focus_session(&mut self, id: SessionId, out: &mut Vec<Action>) {
        if self.current.as_ref() == Some(&id) {
            if !self.open.contains(&id) {
                self.open_session(id, out);
            }
            return;
        }
        if let Some(old) = self.current.take() {
            let draft = std::mem::take(&mut self.composer);
            if !draft.is_empty() {
                self.drafts.insert(old, draft);
            }
        }
        self.composer = self.drafts.remove(&id).unwrap_or_default();
        self.completion = None;
        self.perm_note = None;
        self.current = Some(id.clone());
        let st = self.state_mut(&id);
        st.unread = false;
        if self.open.contains(&id) {
            self.open.retain(|s| *s != id);
            self.open.insert(0, id);
        } else {
            self.open_session(id, out);
        }
        self.dirty = true;
    }

    fn open_session(&mut self, id: SessionId, out: &mut Vec<Action>) {
        self.open.retain(|s| *s != id);
        self.open.insert(0, id.clone());
        let received = self.received;
        let st = self.state_mut(&id);
        st.loading = true;
        st.sync.begin(received);
        out.push(Action::OpenSession(id));
        while self.open.len() > MAX_OPEN_SESSIONS {
            if let Some(old) = self.open.pop() {
                if let Some(st) = self.states.get_mut(&old) {
                    st.transcript = None;
                }
                out.push(Action::CloseSession(old));
            }
        }
    }

    /// Replaces a session with a snapshot of it. With `stream_pos` (its place in the client's
    /// event stream) the events received after that place are applied on top again; see
    /// `resync`. Without it the snapshot is shown as it is.
    fn apply_snapshot(&mut self, snap: SessionSnapshot, stream_pos: Option<u64>, out: &mut Vec<Action>) {
        let id = snap.session.id.clone();
        // Deleted after the daemon took this snapshot (its `session_deleted` came first).
        if self.deleted.contains(&id) {
            return;
        }
        let received = self.received;
        let mut refetch = false;
        let mut replayed = Vec::new();
        let snap = match (self.states.get_mut(&id), stream_pos) {
            (Some(st), Some(pos)) => match st.sync.finish(snap, pos, received) {
                resync::Synced::Current { snapshot, replayed: events } => {
                    replayed = events;
                    snapshot
                }
                // Some events after the snapshot are no longer known: rather than guess, show the
                // snapshot and fetch a newer one.
                resync::Synced::Gap(snap) => {
                    refetch = true;
                    snap
                }
                // A newer snapshot (plus the events since) is already shown.
                resync::Synced::Stale => return,
            },
            (Some(st), None) => {
                st.sync.shown_as_is(received);
                snap
            }
            (None, _) => snap,
        };
        // Replayed events never went through `show_event`: a queued message they deliver still
        // has its placeholder.
        if !self.queued_local.is_empty() {
            let is_user = |mid: &MessageId| snap.messages.iter().any(|m| m.id == *mid && m.role == Role::User);
            for e in &replayed {
                if let Some(text) = delivered_text(e, is_user) {
                    let delivered = text.trim();
                    self.queued_local.retain(|q| !(q.session == id && q.text.trim() == delivered));
                }
            }
        }
        self.upsert_session(snap.session.clone());
        // Closed (evicted) while loading: we are unsubscribed, so a transcript would go stale.
        if !self.open.contains(&id) && self.current.as_ref() != Some(&id) {
            return;
        }
        if refetch {
            self.refresh_session(id.clone(), out);
        }
        let theme = self.theme.get_or_insert_with(Theme::dark).clone();
        let opts = self.transcript_opts.clone();
        let history: Vec<String> = snap
            .messages
            .iter()
            .filter(|m| m.role == Role::User && m.origin == MessageOrigin::User)
            .filter_map(|m| {
                let t: String = m.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.as_str()) } else { None }).collect();
                (!t.trim().is_empty()).then_some(t)
            })
            .collect();
        let pending = snap.pending_permissions.clone();
        let jobs = ToolTracker::scan(&snap.messages);
        let st = self.states.entry(id.clone()).or_default();
        st.pending = pending;
        st.tools = jobs;
        if st.history.is_empty() {
            st.history = history;
        }
        match st.transcript.as_mut() {
            Some(t) => t.reset(snap),
            None => st.transcript = Some(Transcript::new(snap, theme, opts)),
        }
        st.loading = false;
        if !self.open.contains(&id) {
            self.open.insert(0, id.clone());
        }
        if self.startup.prompt_target.as_ref() == Some(&id)
            && let Some(prompt) = self.startup.opts.initial_prompt.take()
            && !prompt.trim().is_empty()
        {
            self.startup.prompt_target = None;
            let delivery = Delivery::Queue;
            out.push(Action::SendMessage { session_id: id.clone(), text: prompt.clone(), attachments: vec![], delivery });
            self.state_mut(&id).history.push(prompt);
        }
        self.dirty = true;
    }

    /// `position`: the event's place in the client's event stream.
    fn on_event(&mut self, e: Event, position: u64, out: &mut Vec<Action>) {
        // The snapshot shown already reflects it (that response overtook the event): applying it
        // again would repeat it. Notices are not part of a snapshot, and a deletion always counts.
        if !matches!(e, Event::Notice { .. } | Event::SessionDeleted { .. })
            && let Some(sid) = e.session_id()
            && self.states.get(sid).is_some_and(|st| st.sync.covers(position))
        {
            return;
        }
        let focused_id = self.current.clone();
        match &e {
            Event::SessionUpserted { session } => self.upsert_session(session.clone()),
            Event::SessionDeleted { session_id } => {
                let id = session_id.clone();
                self.deleted.insert(id.clone());
                self.remove_session(&id, out);
                return;
            }
            Event::SessionStatus { session_id, status } => {
                let focused = focused_id.as_ref() == Some(session_id);
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == *session_id) {
                    let was_busy = matches!(s.status, SessionStatus::Running | SessionStatus::AwaitingPermission);
                    s.status = *status;
                    let now_done = matches!(status, SessionStatus::Idle | SessionStatus::Error);
                    if !focused && was_busy && now_done {
                        self.states.entry(session_id.clone()).or_default().unread = true;
                    }
                }
                if matches!(status, SessionStatus::Idle | SessionStatus::Error) {
                    self.queued_local.retain(|q| q.session != *session_id);
                    // A finished turn has nothing left to approve (resolutions may have been
                    // missed while disconnected).
                    if let Some(st) = self.states.get_mut(session_id) {
                        st.pending.clear();
                    }
                    if self.perm_note.as_ref().is_some_and(|_| focused) {
                        self.perm_note = None;
                    }
                }
                self.dirty = true;
            }
            Event::UsageUpdated { session_id, totals, .. } => {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == *session_id) {
                    s.usage = *totals;
                }
                if focused_id.as_ref() == Some(session_id) {
                    self.dirty = true;
                }
            }
            // The watch lives in the session's meta (the status bar reads it from there).
            Event::WatchStatus { session_id, watch, .. } => {
                if let Some(s) = self.sessions.iter_mut().find(|s| s.id == *session_id) {
                    codado_core::protocol::WatchStatus::store_in(&mut s.meta, watch.as_ref());
                }
                if focused_id.as_ref() == Some(session_id) {
                    self.dirty = true;
                }
            }
            Event::PermissionRequested { session_id, request } => {
                let st = self.state_mut(session_id);
                st.pending.retain(|r| r.id != request.id);
                st.pending.push(request.clone());
                self.dirty = true;
            }
            Event::PermissionResolved { session_id, request_id, .. } => {
                self.state_mut(session_id).pending.retain(|r| r.id != *request_id);
                if self.perm_note.as_ref().is_some_and(|(id, _)| id == request_id) {
                    self.perm_note = None;
                }
                self.dirty = true;
            }
            Event::Notice { session_id, level, message } => {
                let text = match session_id {
                    Some(sid) if Some(sid) != focused_id.as_ref() => {
                        let title = self.session(sid).map(sidebar::display_title).unwrap_or_else(|| sid.to_string());
                        format!("{}: {message}", sidebar::truncate(&title, 24))
                    }
                    _ => message.clone(),
                };
                self.notice(*level, text);
            }
            Event::ModelsUpdated { .. } => out.push(Action::ListModels),
            Event::PartDelta { session_id, delta, .. } => {
                let n = match delta {
                    Delta::Text(s) | Delta::Reasoning(s) | Delta::ToolInput(s) => s.chars().count(),
                    _ => 0,
                };
                if n > 0 {
                    let now = self.now.max(Instant::now());
                    self.state_mut(session_id).rate.push(now, n);
                }
            }
            Event::PartUpdated { session_id, part: Part::ToolCall(tc), .. } => {
                self.state_mut(session_id).tools.observe(tc);
            }
            Event::MessageFinished { session_id, .. } if focused_id.as_ref() != Some(session_id) => {
                self.state_mut(session_id).unread = true;
                self.dirty = true;
            }
            _ => {}
        }

        let Some(sid) = e.session_id().cloned() else { return };
        let Some(st) = self.states.get_mut(&sid) else { return };
        // Also while no transcript exists yet: the snapshot being opened may predate this event.
        st.sync.record(position, &e);
        // The snapshot in flight brings it (see `resync`): on the current transcript it could
        // follow events that only the snapshot holds.
        if st.sync.holding() {
            return;
        }
        self.show_event(&sid, &e);
    }

    /// Applies a session event to the session's transcript, if one is loaded.
    fn show_event(&mut self, sid: &SessionId, e: &Event) {
        let focused = self.current.as_ref() == Some(sid);
        let width = self.layout.transcript.width;
        let Some(st) = self.states.get_mut(sid) else { return };
        let Some(t) = st.transcript.as_mut() else { return };
        if !self.queued_local.is_empty() {
            let view = t.view();
            let is_user = |id: &MessageId| view.message_index(id).and_then(|i| view.messages.get(i)).is_some_and(|m| m.role == Role::User);
            if let Some(text) = delivered_text(e, is_user) {
                let delivered = text.trim();
                self.queued_local.retain(|q| !(q.session == *sid && q.text.trim() == delivered));
            }
        }
        if focused && st.scroll > 0 && width > 0 {
            let before = t.total_lines(width);
            if t.apply(e) {
                let after = t.total_lines(width);
                if after > before {
                    st.scroll += after - before;
                    st.new_below = true;
                }
                self.dirty = true;
            }
        } else if t.apply(e) && focused {
            self.dirty = true;
        }
    }

    /// A snapshot request for `id` failed: once none is in flight, the events held for it reach
    /// the transcript after all.
    fn abandon_sync(&mut self, id: &SessionId) {
        let Some(st) = self.states.get_mut(id) else { return };
        for e in st.sync.abandon() {
            self.show_event(id, &e);
        }
    }

    fn notice(&mut self, level: NoticeLevel, text: String) {
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let now = self.now.max(Instant::now());
        self.notices.retain(|n| n.text != text);
        self.notices.push(Notice { level, text, at: now });
        if self.notices.len() > 4 {
            self.notices.remove(0);
        }
        self.dirty = true;
    }

    // -----------------------------------------------------------------------------------------
    // Commands and composer actions

    fn exec_command(&mut self, cmd: SlashCommand, out: &mut Vec<Action>) {
        let sid = self.current.clone();
        match cmd {
            SlashCommand::New => self.create_session(out),
            SlashCommand::Sessions => self.open_switcher(),
            SlashCommand::Model(None) => self.open_model_picker(out),
            SlashCommand::Model(Some(m)) => {
                if let Some(sid) = sid {
                    self.set_model(sid, m, None, out);
                }
            }
            SlashCommand::Effort(e) => {
                if let Some(s) = self.current_session() {
                    let (id, model) = (s.id.clone(), s.model.clone());
                    self.set_model(id, model, Some(e), out);
                }
            }
            SlashCommand::Mode(m) => {
                if let Some(sid) = sid {
                    self.set_mode(sid, m, out);
                }
            }
            SlashCommand::Compact(focus) => {
                if let Some(sid) = sid {
                    if self.is_busy(&sid) {
                        self.notice(NoticeLevel::Warn, "stop the running turn before compacting".into());
                    } else {
                        self.notice(NoticeLevel::Info, "compacting session context…".into());
                        out.push(Action::CompactSession { session_id: sid, focus });
                    }
                }
            }
            SlashCommand::Fork => {
                if let Some(sid) = sid {
                    let last = self.loaded_messages(&sid).iter().rev().find(|m| !m.discarded && (m.role == Role::User || m.finish.is_some())).map(|m| m.id.clone());
                    match last {
                        Some(message_id) => {
                            self.awaiting_created = true;
                            out.push(Action::ForkSession { session_id: sid, message_id });
                        }
                        None => self.notice(NoticeLevel::Warn, "nothing to fork yet".into()),
                    }
                }
            }
            SlashCommand::Rewind => {
                if let Some(sid) = sid {
                    if self.is_busy(&sid) {
                        self.notice(NoticeLevel::Warn, "stop the running turn before rewinding".into());
                    } else {
                        let last = self.loaded_messages(&sid).iter().rev().find(|m| !m.discarded && m.role == Role::User && m.origin == MessageOrigin::User).map(|m| m.id.clone());
                        match last {
                            Some(message_id) => out.push(Action::RewindSession { session_id: sid, message_id }),
                            None => self.notice(NoticeLevel::Warn, "nothing to rewind".into()),
                        }
                    }
                }
            }
            SlashCommand::RewindFiles { apply } => {
                if let Some(sid) = sid {
                    let last = self.loaded_messages(&sid).iter().rev().find(|m| m.role == Role::User && m.origin == MessageOrigin::User).map(|m| m.id.clone());
                    match last {
                        None => self.notice(NoticeLevel::Warn, "no message to rewind the files to".into()),
                        Some(_) if apply && self.is_busy(&sid) => {
                            self.notice(NoticeLevel::Warn, "stop the running turn before rewinding files".into());
                        }
                        Some(message_id) if apply => {
                            out.push(Action::RewindFiles { session_id: sid, message_id: Some(message_id), rewind_id: None });
                        }
                        Some(message_id) => out.push(Action::PreviewFileRewind { session_id: sid, message_id }),
                    }
                }
            }
            SlashCommand::RewindUndo => {
                if let Some(sid) = sid {
                    let latest = self.session(&sid).and_then(|s| {
                        codado_core::protocol::FileRewindRecord::list_from_meta(&s.meta).into_iter().find(|r| r.undone_at.is_none())
                    });
                    match latest {
                        None => self.notice(NoticeLevel::Warn, "no file rewind to undo".into()),
                        Some(_) if self.is_busy(&sid) => self.notice(NoticeLevel::Warn, "stop the running turn before undoing".into()),
                        Some(r) => out.push(Action::RewindFiles { session_id: sid, message_id: None, rewind_id: Some(r.id) }),
                    }
                }
            }
            SlashCommand::Rename(title) => {
                if let Some(sid) = sid {
                    if let Some(s) = self.sessions.iter_mut().find(|s| s.id == sid) {
                        s.title = title.clone();
                    }
                    out.push(Action::RenameSession { session_id: sid, title });
                }
            }
            SlashCommand::Delete => self.confirm_delete(),
            SlashCommand::Worktree(action) => self.worktree_command(action, out),
            SlashCommand::Worktrees(on) => self.agent_options(Some(on), None, out),
            SlashCommand::Manager(on) => self.agent_options(None, Some(on), out),
            SlashCommand::Attach(path) => {
                let path = self.resolve_path(&path);
                out.push(Action::AttachPath { session_id: sid, path });
            }
            SlashCommand::Image => self.open_image_viewer(out),
            SlashCommand::Thinking => self.toggle_reasoning(),
            SlashCommand::Tools => self.toggle_tools(),
            SlashCommand::Help => self.overlay = Some(Overlay::Help { scroll: 0 }),
            SlashCommand::McpPrompt { server, prompt, args, typed } => match sid {
                Some(session_id) => out.push(Action::McpPrompt { session_id, server, prompt, args, typed }),
                None => {
                    self.composer.editor.paste(&typed);
                    self.notice(NoticeLevel::Warn, "no session is open yet".into());
                }
            },
            SlashCommand::Mcp(op) => out.push(Action::Mcp { cwd: self.session_cwd(), op }),
            SlashCommand::Quit => {
                self.quit = true;
                out.push(Action::Quit);
            }
        }
        self.dirty = true;
    }

    fn session_cwd(&self) -> String {
        self.current_session().map(|s| s.cwd.clone()).unwrap_or_else(|| self.config.cwd.clone())
    }

    /// Joins a relative path onto the session cwd (pure string work, no I/O).
    fn resolve_path(&self, p: &str) -> String {
        let p = p.trim();
        if crate::paste::looks_like_abs_path(p) || std::path::Path::new(p).is_absolute() {
            return p.to_owned();
        }
        std::path::Path::new(&self.session_cwd()).join(p).to_string_lossy().into_owned()
    }

    fn set_model(&mut self, sid: SessionId, model: ModelRef, effort: Option<Effort>, out: &mut Vec<Action>) {
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == sid) {
            s.model = model.clone();
            if let Some(e) = effort {
                s.effort = e;
            }
        }
        out.push(Action::SetModel { session_id: sid, model, effort });
    }

    fn set_mode(&mut self, sid: SessionId, mode: PermissionMode, out: &mut Vec<Action>) {
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == sid) {
            s.permission_mode = mode;
        }
        out.push(Action::SetPermissionMode { session_id: sid, mode });
    }

    fn cycle_mode(&mut self, out: &mut Vec<Action>) {
        let Some(s) = self.current_session() else { return };
        let next = match s.permission_mode {
            PermissionMode::Auto => PermissionMode::AcceptEdits,
            PermissionMode::AcceptEdits => PermissionMode::AskWrites,
            PermissionMode::AskWrites => PermissionMode::ReadOnly,
            PermissionMode::ReadOnly => PermissionMode::Auto,
        };
        let id = s.id.clone();
        self.set_mode(id, next, out);
    }

    fn toggle_reasoning(&mut self) {
        self.transcript_opts.collapse_reasoning = !self.transcript_opts.collapse_reasoning;
        self.apply_transcript_opts();
        let msg = if self.transcript_opts.collapse_reasoning { "reasoning collapsed" } else { "reasoning expanded" };
        self.notice(NoticeLevel::Info, msg.into());
    }

    fn toggle_tools(&mut self) {
        self.transcript_opts.expand_tools = !self.transcript_opts.expand_tools;
        self.apply_transcript_opts();
        let msg = if self.transcript_opts.expand_tools { "tool output expanded" } else { "tool output collapsed" };
        self.notice(NoticeLevel::Info, msg.into());
    }

    fn apply_transcript_opts(&mut self) {
        let opts = self.transcript_opts.clone();
        for st in self.states.values_mut() {
            if let Some(t) = st.transcript.as_mut() {
                t.set_options(opts.clone());
            }
        }
        self.dirty = true;
    }

    fn open_switcher(&mut self) {
        self.overlay = Some(Overlay::Sessions(SessionSwitcher::new(&self.sessions, self.current.as_ref())));
    }

    fn open_model_picker(&mut self, out: &mut Vec<Action>) {
        let current = self.current_session().map(|s| s.model.clone());
        if self.models.is_empty() {
            out.push(Action::ListModels);
        }
        self.overlay = Some(Overlay::Models(ModelPicker::new(current, &self.models)));
    }

    /// `/worktree`: only for an agent with a git worktree; Merge and Discard wait for it to finish.
    fn worktree_command(&mut self, action: Option<WorktreeAction>, out: &mut Vec<Action>) {
        let Some(s) = self.current_session() else { return };
        let wt = AgentMeta::from_meta(&s.meta).and_then(|a| a.worktree);
        let Some(wt) = wt else {
            self.notice(NoticeLevel::Warn, "this session is not an agent with a git worktree".into());
            return;
        };
        let id = s.id.clone();
        if matches!(action, Some(WorktreeAction::Merge | WorktreeAction::Discard)) && self.is_busy(&id) {
            self.notice(NoticeLevel::Warn, "the agent is still running: wait for it or stop it (Esc) first".into());
            return;
        }
        if action.is_some() && matches!(wt.state, WorktreeState::Merged | WorktreeState::Discarded) {
            let done = if wt.state == WorktreeState::Merged { "merged" } else { "discarded" };
            self.notice(NoticeLevel::Info, format!("{} was already {done}", wt.branch));
            return;
        }
        out.push(Action::ResolveWorktree { session_id: id, action });
    }

    /// `/worktrees`, `/manager`: defaults of a top-level session (an agent takes its lead's).
    fn agent_options(&mut self, worktrees: Option<bool>, manager: Option<bool>, out: &mut Vec<Action>) {
        let Some(s) = self.current_session() else { return };
        if s.parent_id.is_some() && AgentMeta::from_meta(&s.meta).is_some() {
            self.notice(NoticeLevel::Warn, "agents take these from their lead: set them in the top-level session".into());
            return;
        }
        out.push(Action::SetAgentOptions { session_id: s.id.clone(), worktrees, manager });
    }

    fn confirm_delete(&mut self) {
        if let Some(s) = self.current_session() {
            self.overlay = Some(Overlay::ConfirmDelete { id: s.id.clone(), title: sidebar::display_title(s) });
        }
    }

    /// Every image attachment visible to the focused session: transcript first, then the draft.
    fn image_attachments(&self) -> Vec<AttachmentMeta> {
        let mut v = Vec::new();
        if let Some(t) = self.current_state().and_then(|s| s.transcript.as_ref()) {
            for m in &t.view().messages {
                for p in &m.parts {
                    match p {
                        Part::Attachment { attachment } if attachment.kind.is_image() => v.push(attachment.clone()),
                        Part::ToolCall(tc) => {
                            if let Some(o) = &tc.output {
                                v.extend(o.attachments.iter().filter(|a| a.kind.is_image()).cloned());
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        v.extend(self.composer.attachments.iter().filter(|a| a.kind.is_image()).cloned());
        let mut seen = HashSet::new();
        v.retain(|a| seen.insert(a.id.clone()));
        v
    }

    fn viewer_ids(&self) -> HashSet<AttachmentId> {
        match &self.overlay {
            Some(Overlay::Image(v)) => v.list.iter().map(|m| m.id.clone()).collect(),
            _ => HashSet::new(),
        }
    }

    fn open_image_viewer(&mut self, out: &mut Vec<Action>) {
        let list = self.image_attachments();
        if list.is_empty() {
            self.notice(NoticeLevel::Info, "no images in this session yet".into());
            return;
        }
        let index = list.len() - 1;
        self.overlay = Some(Overlay::Image(ImageViewer { list, index, state: ImageState::Loading }));
        self.load_viewer_image(out);
    }

    fn load_viewer_image(&mut self, out: &mut Vec<Action>) {
        let Some(Overlay::Image(v)) = &mut self.overlay else { return };
        let Some(meta) = v.current().cloned() else { return };
        match self.images.get(&meta.id).cloned() {
            Some(img) => self.set_viewer_image(&meta.id, img),
            None => {
                v.state = ImageState::Loading;
                out.push(Action::DownloadAttachment { id: meta.id });
            }
        }
    }

    fn set_viewer_image(&mut self, id: &AttachmentId, image: Arc<DynamicImage>) {
        let Some(Overlay::Image(v)) = &mut self.overlay else { return };
        if !v.current().is_some_and(|m| m.id == *id) {
            return;
        }
        let proto = match &self.image_support {
            Some(s) => {
                let p = s.picker.new_resize_protocol((*image).clone());
                Some(ViewerProto::Threaded(Box::new(ThreadProtocol::new(s.encoder.clone(), Some(p)))))
            }
            None => Some(ViewerProto::Inline(Box::new(crate::overlays::headless_picker().new_resize_protocol((*image).clone())))),
        };
        v.state = ImageState::Ready { image, proto };
        self.dirty = true;
    }

    fn pending_for_current(&self) -> Option<(&PermissionRequest, usize)> {
        let st = self.current_state()?;
        let first = st.pending.iter().min_by_key(|r| r.created_at)?;
        Some((first, st.pending.len()))
    }

    fn others_pending(&self) -> usize {
        self.states
            .iter()
            .filter(|(id, _)| Some(*id) != self.current.as_ref())
            .map(|(_, st)| st.pending.len())
            .sum()
    }

    fn respond_permission(&mut self, decision: PermissionDecision, note: Option<String>, out: &mut Vec<Action>) {
        let Some((req, _)) = self.pending_for_current() else { return };
        let id = req.id.clone();
        out.push(Action::RespondPermission { request_id: id.clone(), decision, note });
        if let Some(st) = self.current_state_mut() {
            st.pending.retain(|r| r.id != id);
        }
        self.perm_note = None;
        self.dirty = true;
    }

    /// "Always allow" with the request's first broader choice (an MCP server: every tool of it).
    fn allow_always_wide(&mut self, out: &mut Vec<Action>) {
        let Some((req, _)) = self.pending_for_current() else { return };
        let Some(pattern) = req.always_options.first().map(|o| o.pattern.clone()) else { return };
        let id = req.id.clone();
        out.push(Action::AllowAlwaysWide { request_id: id.clone(), pattern });
        if let Some(st) = self.current_state_mut() {
            st.pending.retain(|r| r.id != id);
        }
        self.perm_note = None;
        self.dirty = true;
    }

    fn scroll_by(&mut self, up: isize) {
        let Some(st) = self.current_state_mut() else { return };
        let next = (st.scroll as isize + up).max(0) as usize;
        st.scroll = if st.max_scroll > 0 { next.min(st.max_scroll) } else { next };
        if st.scroll == 0 {
            st.new_below = false;
        }
        self.dirty = true;
    }

    fn scroll_to_bottom(&mut self) {
        if let Some(st) = self.current_state_mut() {
            st.scroll = 0;
            st.new_below = false;
        }
        self.dirty = true;
    }

    fn scroll_to_top(&mut self) {
        if let Some(st) = self.current_state_mut() {
            st.scroll = if st.max_scroll > 0 { st.max_scroll } else { usize::MAX / 2 };
        }
        self.dirty = true;
    }
}

/// The text of a user message part that `e` brings: a delivered queued or steer message, whose
/// placeholder can go.
fn delivered_text(e: &Event, is_user: impl Fn(&MessageId) -> bool) -> Option<&str> {
    match e {
        // The daemon announces a delivered message whole.
        Event::MessageStarted { message, .. } if message.role == Role::User => message.parts.iter().find_map(|p| match p {
            Part::Text { text } => Some(text.as_str()),
            _ => None,
        }),
        Event::PartStarted { message_id, part: Part::Text { text }, .. }
        | Event::PartUpdated { message_id, part: Part::Text { text }, .. } => is_user(message_id).then_some(text.as_str()),
        _ => None,
    }
}

/// Case/separator-insensitive cwd comparison key (Windows paths are case-insensitive).
pub fn normalize_cwd(p: &str) -> String {
    let mut s = p.trim().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    if cfg!(windows) || s.as_bytes().get(1) == Some(&b':') { s.to_lowercase() } else { s }
}

/// `1920×1080` for images, size otherwise.
pub fn attachment_label(a: &AttachmentMeta) -> String {
    match a.kind {
        AttachmentKind::Image { width, height } => format!("{} {}×{}", a.name, width, height),
        _ => format!("{} {}", a.name, crate::status::fmt_bytes(a.size)),
    }
}

