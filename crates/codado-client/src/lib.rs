//! WebSocket client for the codado daemon, used by the TUI, the headless `codado run`, benches,
//! and future external orchestrators. PUBLIC API CONTRACT.
//!
//! Handles: daemon discovery via daemon.json, auto-spawning the daemon, request/response
//! correlation, automatic reconnect with backoff (re-hello + re-subscribe), and HTTP attachment
//! upload.
//!
//! The daemon token is never put in a URL and is only sent to a listener that has proven it is
//! the daemon that wrote daemon.json (see `identity`): the WebSocket upgrade and the attachment
//! calls carry it in an `Authorization: Bearer` header.

mod conn;
mod http;
mod identity;
pub mod spawn;
mod util;

pub use identity::{daemon_proof, is_valid_nonce};
pub use util::encode_component;

use codado_core::config::ConfigView;
use codado_core::protocol::{
    AgentGroup, AgentOptions, AgentWorktreeDiff, AllowRule, ApiKey, Command, ResolveWorktreeResult, WorktreeAction, CompactSessionResult, DaemonInfo, Event, Job, ListFilesResult, ProviderStatus, SearchHit, SendResult,
    SessionSnapshot, SetApiKeyResult, ShutdownMode, TestProviderResult, UsageSummary, WatchSettings, WatchStatus,
    WorkspaceInfo,
};
use codado_core::{
    AttachmentId, AttachmentMeta, Delivery, Effort, JobId, MessageId, MessageOrigin, ModelInfo, ModelRef, PermissionDecision,
    PermissionMode, QueuedMessage, RequestId, Session, SessionId,
};
use conn::{Answer, Conn, ConnGuard, EventSink, RequestError};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use util::{Backoff, lock};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("daemon not running and could not be started: {0}")]
    Spawn(String),
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("disconnected")]
    Disconnected,
    #[error("daemon error {code}: {message}")]
    Daemon { code: String, message: String },
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("request timed out")]
    Timeout,
}

pub type Result<T> = std::result::Result<T, ClientError>;

impl ClientError {
    /// The daemon does not know the command (an older daemon): code `unknown_command`, or the
    /// `bad_request` "unknown variant" answer of daemons from before that code existed. A client
    /// hides the feature that needs the command instead of reporting an error.
    pub fn is_unknown_command(&self) -> bool {
        match self {
            ClientError::Daemon { code, message } => {
                code == codado_core::protocol::UNKNOWN_COMMAND || (code == "bad_request" && message.contains("unknown variant"))
            }
            _ => false,
        }
    }
}

/// Where [`Client::list_files`] looks.
#[derive(Clone, Copy, Debug)]
pub enum FilesIn<'a> {
    /// The session's working directory.
    Session(&'a SessionId),
    /// An absolute local directory.
    Dir(&'a str),
}

/// What the event stream returned by `connect` delivers.
///
/// **Stream positions.** Number the events received from the stream 1, 2, 3 … (every variant
/// counts). [`Client::get_session_synced`] reports the position its snapshot sits at, so a
/// consumer that re-fetches a session while events keep arriving can drop the queued events the
/// snapshot already contains instead of applying them twice.
// Almost every value is `Event`; boxing it would only add an allocation per streamed delta.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum ClientEvent {
    Event(Event),
    /// Connection lost; the client is reconnecting in the background.
    Disconnected,
    /// Reconnected (possibly to a NEW daemon after an upgrade). Subscriptions were restored;
    /// callers should re-fetch snapshots of open sessions with `get_session_synced`.
    Reconnected,
}

#[derive(Clone, Debug)]
pub struct ConnectOptions {
    pub client_name: String,
    /// Spawn `<exe> daemon` when no daemon answers. `None` = never spawn.
    pub spawn_exe: Option<PathBuf>,
    pub spawn_args: Vec<String>,
    /// How long to wait for a spawned daemon to come up.
    pub spawn_timeout: Duration,
    pub request_timeout: Duration,
    /// Reconnect forever with backoff after a disconnect.
    pub auto_reconnect: bool,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            client_name: "codado".into(),
            spawn_exe: None,
            spawn_args: vec!["daemon".into()],
            spawn_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            auto_reconnect: true,
        }
    }
}

/// Every field of `Command::CreateSession`; `Client::create_session` covers the common subset.
#[derive(Clone, Debug, Default)]
pub struct NewSession {
    pub cwd: String,
    pub model: Option<ModelRef>,
    pub title: Option<String>,
    pub effort: Option<Effort>,
    pub permission_mode: Option<PermissionMode>,
    pub parent_id: Option<SessionId>,
    pub group_id: Option<String>,
    pub tags: Vec<String>,
}

/// A `get_session` snapshot together with its place in the event stream.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncedSnapshot {
    pub snapshot: SessionSnapshot,
    /// The stream position of the snapshot (see [`ClientEvent`]): events of this session numbered
    /// `1..=stream_pos` are already reflected in `snapshot`, later ones are not. A consumer that
    /// replaces its copy of the session with `snapshot` drops this session's events up to and
    /// including `stream_pos` and applies the rest.
    pub stream_pos: u64,
}

/// One connection attempt (connect + hello) never waits longer than this.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a freshly spawned daemon is probed.
const SPAWN_POLL: Duration = Duration::from_millis(25);
/// How long to keep probing after the process we started has exited.
const SPAWN_EXIT_GRACE: Duration = Duration::from_secs(3);
/// How long the health check after a broken upload may take.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// Reads and parses a daemon.json file.
pub fn read_daemon_info(path: &Path) -> Result<DaemonInfo> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ClientError::Connect(format!("daemon not running (no {})", path.display()))
        } else {
            ClientError::Connect(format!("cannot read {}: {e}", path.display()))
        }
    })?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ClientError::Connect(format!("invalid {} (daemon still starting?): {e}", path.display())))
}

enum Discovery {
    /// Re-read on every (re)connect attempt: a live upgrade swaps port and token.
    File(PathBuf),
    Fixed(DaemonInfo),
}

/// A daemon found through [`Discovery`], not yet trusted.
struct Discovered {
    info: DaemonInfo,
    /// The directory whose `daemon.lock` a live daemon holds (file discovery only).
    lock_dir: Option<PathBuf>,
}

enum ConnState {
    Connected(Arc<Conn>),
    Reconnecting,
    Closed,
}

struct Shared {
    opts: ConnectOptions,
    discovery: Discovery,
    ids: AtomicU64,
    state: watch::Sender<ConnState>,
    info: Mutex<Option<DaemonInfo>>,
    /// Remembered in subscription order and restored after every reconnect.
    subscriptions: Mutex<Vec<SessionId>>,
    events: Arc<EventSink>,
    http: OnceLock<reqwest::Client>,
}

impl Shared {
    async fn discover(&self) -> Result<Discovered> {
        match &self.discovery {
            Discovery::Fixed(info) => Ok(Discovered { info: info.clone(), lock_dir: None }),
            Discovery::File(path) => {
                let path = path.clone();
                let info = tokio::task::spawn_blocking({
                    let path = path.clone();
                    move || read_daemon_info(&path)
                })
                .await
                .map_err(|e| ClientError::Connect(format!("daemon discovery failed: {e}")))??;
                let lock_dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
                Ok(Discovered { info, lock_dir: Some(lock_dir) })
            }
        }
    }

    /// The shared HTTP client: attachments, the health check and the identity probe.
    fn http(&self) -> Result<&reqwest::Client> {
        if let Some(client) = self.http.get() {
            return Ok(client);
        }
        let client = http::build_client(self.opts.request_timeout)?;
        Ok(self.http.get_or_init(|| client))
    }

    /// Establishes that whatever listens on the recorded port is the daemon that wrote the
    /// discovery file, before the token (or anything else of ours) is sent to it:
    /// 1. the listener answers a fresh challenge with the keyed proof only the token's owner can
    ///    give (see [`identity`]);
    /// 2. for file discovery, a daemon holds `daemon.lock` next to the file (a crashed daemon
    ///    leaves a stale file behind).
    async fn verify_identity(&self, found: &Discovered, deadline: Instant) -> Result<()> {
        let budget = deadline.saturating_duration_since(Instant::now());
        if budget.is_zero() {
            return Err(ClientError::Connect(format!(
                "timed out connecting to the daemon at 127.0.0.1:{}",
                found.info.port
            )));
        }
        identity::verify(self.http()?, &found.info, budget).await?;
        if let Some(dir) = &found.lock_dir {
            let dir = dir.clone();
            let held = tokio::task::spawn_blocking({
                let dir = dir.clone();
                move || identity::daemon_lock_held(&dir)
            })
            .await
            .map_err(|e| ClientError::Connect(format!("daemon discovery failed: {e}")))?;
            match held {
                Ok(true) => {}
                Ok(false) => {
                    return Err(ClientError::Connect(format!(
                        "daemon not running (stale daemon.json: no daemon holds {})",
                        dir.join(identity::LOCK_FILE).display()
                    )));
                }
                Err(e) => {
                    return Err(ClientError::Connect(format!(
                        "cannot check that a daemon owns {}: {e}",
                        dir.join(identity::LOCK_FILE).display()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Discover + verify identity + connect + hello. With `reconnect`, opening the connection's
    /// event gate announces `ClientEvent::Reconnected`.
    async fn attempt(&self, timeout: Duration, reconnect: bool) -> Result<ConnGuard> {
        let deadline = Instant::now() + timeout;
        let found = self.discover().await?;
        self.verify_identity(&found, deadline).await?;
        let remaining = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100));
        Conn::open(found.info, self.events.clone(), &self.ids, &self.opts.client_name, remaining, reconnect).await
    }

    /// One reconnect attempt: connect, hello and restore every remembered subscription.
    async fn reconnect_once(&self) -> Result<ConnGuard> {
        let timeout = self.opts.request_timeout.clamp(Duration::from_secs(1), ATTEMPT_TIMEOUT);
        let guard = self.attempt(timeout, true).await?;
        let deadline = Instant::now() + self.opts.request_timeout;
        let subscriptions = lock(&self.subscriptions).clone();
        for session_id in subscriptions {
            let cmd = Command::Subscribe { session_id: session_id.clone() };
            match guard.conn().request(&self.ids, &cmd, deadline).await {
                Ok(_) => {}
                Err(RequestError::Failed(ClientError::Daemon { code, message })) => {
                    warn!(session = %session_id, "could not restore subscription ({code}): {message}");
                    lock(&self.subscriptions).retain(|s| s != &session_id);
                }
                Err(RequestError::Failed(e)) => return Err(e),
                Err(RequestError::NotSent) => return Err(ClientError::Disconnected),
            }
        }
        Ok(guard)
    }

    /// Makes `conn` the live connection. Its event gate opens BEFORE requests can use it: a
    /// caller only gets a connection once the state says `Connected`, so every response it sees
    /// is read after the held events were delivered, which keeps stream positions exact.
    fn publish(&self, conn: &Arc<Conn>) {
        *lock(&self.info) = Some(conn.info.clone());
        conn.open_gate();
        self.state.send_replace(ConnState::Connected(conn.clone()));
    }

    async fn wait_connected(&self, deadline: Instant) -> Result<Arc<Conn>> {
        let mut rx = self.state.subscribe();
        loop {
            match &*rx.borrow_and_update() {
                ConnState::Connected(conn) if !conn.is_closed() => return Ok(conn.clone()),
                ConnState::Closed => return Err(ClientError::Disconnected),
                ConnState::Connected(_) | ConnState::Reconnecting => {}
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(ClientError::Disconnected),
                Err(_) => return Err(ClientError::Timeout),
            }
        }
    }
}

/// Owns the background supervisor; dropping the last `Client` clone shuts the connection down.
struct ClientInner {
    shared: Arc<Shared>,
    shutdown: CancellationToken,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Watches the live connection; on loss emits `Disconnected`, fails in-flight requests, then
/// (if enabled) reconnects forever with backoff, re-reading daemon.json every attempt.
async fn supervise(shared: Arc<Shared>, mut conn: Arc<Conn>, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                conn.seal();
                conn.close();
                shared.state.send_replace(ConnState::Closed);
                return;
            }
            _ = conn.closed() => {}
        }
        conn.seal();
        conn.close();
        shared.events.send(ClientEvent::Disconnected);
        if !shared.opts.auto_reconnect {
            info!("lost connection to the daemon");
            shared.state.send_replace(ConnState::Closed);
            return;
        }
        info!("lost connection to the daemon; reconnecting");
        shared.state.send_replace(ConnState::Reconnecting);

        let mut backoff = Backoff::new();
        conn = loop {
            let attempt = async {
                tokio::time::sleep(backoff.next_delay()).await;
                shared.reconnect_once().await
            };
            let result = tokio::select! {
                _ = shutdown.cancelled() => {
                    shared.state.send_replace(ConnState::Closed);
                    return;
                }
                result = attempt => result,
            };
            match result {
                Ok(guard) => break guard.disarm(),
                Err(e) => debug!("reconnect attempt failed: {e}"),
            }
        };
        shared.publish(&conn);
        info!(port = conn.info.port, pid = conn.info.pid, "reconnected to the daemon");
    }
}

/// Decodes a command result, accepting either the bare value or `{ "<key>": value }`.
fn decode<T: DeserializeOwned>(what: &str, key: &str, value: Value) -> Result<T> {
    let value = match value {
        Value::Object(mut map) if map.contains_key(key) => map.remove(key).unwrap_or(Value::Null),
        other => other,
    };
    serde_json::from_value(value).map_err(|e| ClientError::Protocol(format!("unexpected {what} result: {e}")))
}

/// Decodes an `abort` result: `{ "returned_queue": [...] }`, or a bare list. Older daemons
/// answer `{}` (they kept the queue), which means nothing was handed back.
fn decode_returned_queue(value: Value) -> Result<Vec<QueuedMessage>> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Object(map) if !map.contains_key("returned_queue") => Ok(Vec::new()),
        other => decode("abort", "returned_queue", other),
    }
}

/// Cheap to clone; all clones share one connection.
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

impl Client {
    /// Reads daemon.json (via `codado_core::paths`), connects, says hello; spawns the daemon if
    /// configured and none answers. Returns the client and its event stream.
    pub async fn connect(opts: ConnectOptions) -> Result<(Client, mpsc::UnboundedReceiver<ClientEvent>)> {
        Self::connect_with_info_file(codado_core::paths::daemon_info_path(), opts).await
    }

    /// Like [`Client::connect`] but discovers the daemon through an explicit daemon.json path
    /// (daemons started with a custom data dir, tests).
    pub async fn connect_with_info_file(
        info_path: PathBuf,
        opts: ConnectOptions,
    ) -> Result<(Client, mpsc::UnboundedReceiver<ClientEvent>)> {
        let (shared, rx) = Self::shared(opts, Discovery::File(info_path));
        let first_timeout = shared.opts.request_timeout.clamp(Duration::from_millis(500), ATTEMPT_TIMEOUT);
        let first_error = match shared.attempt(first_timeout, false).await {
            Ok(guard) => return Ok((Self::start(shared, guard), rx)),
            Err(e) => e,
        };
        let Some(exe) = shared.opts.spawn_exe.clone() else {
            return Err(first_error);
        };
        // A daemon that answered but refused us will not be fixed by starting another one.
        if !matches!(first_error, ClientError::Connect(_)) {
            return Err(first_error);
        }
        let args = shared.opts.spawn_args.clone();
        debug!(exe = %exe.display(), ?args, "no daemon answered ({first_error}); starting one");
        // Copying the executable (Windows) and CreateProcess are blocking.
        let (spawn_exe, spawn_args) = (exe.clone(), args.clone());
        let mut child = tokio::task::spawn_blocking(move || spawn::spawn_daemon(&spawn_exe, &spawn_args))
            .await
            .map_err(|e| ClientError::Spawn(format!("daemon spawn task failed: {e}")))?
            .map_err(|e| ClientError::Spawn(format!("cannot start `{} {}`: {e}", exe.display(), args.join(" "))))?;

        // Several clients may race to spawn; the daemon is single-instance, so the losers exit
        // and everyone keeps probing daemon.json until the winner answers.
        let spawned_at = Instant::now();
        let mut deadline = spawned_at + shared.opts.spawn_timeout;
        let mut exit_note = String::new();
        loop {
            tokio::time::sleep(SPAWN_POLL).await;
            let remaining = deadline.saturating_duration_since(Instant::now());
            let attempt_timeout = remaining.clamp(Duration::from_millis(200), ATTEMPT_TIMEOUT);
            let last_error = match shared.attempt(attempt_timeout, false).await {
                Ok(guard) => {
                    spawn::release(child);
                    return Ok((Self::start(shared, guard), rx));
                }
                Err(e) => e,
            };
            if exit_note.is_empty()
                && let Ok(Some(status)) = child.try_wait()
            {
                exit_note = format!("; the started process exited ({status})");
                // It may have lost a spawn race to a daemon that is still starting; give that
                // one a moment, but do not wait the whole timeout for a daemon that crashed.
                deadline = deadline.min(Instant::now() + SPAWN_EXIT_GRACE);
            }
            if Instant::now() >= deadline {
                spawn::release(child);
                return Err(ClientError::Spawn(format!(
                    "no daemon answered {:.1}s after running `{} {}`{exit_note}; last error: {last_error}; logs: {}",
                    spawned_at.elapsed().as_secs_f64(),
                    exe.display(),
                    args.join(" "),
                    codado_core::paths::log_dir().display()
                )));
            }
        }
    }

    /// Connects to an explicit daemon (tests). Reconnects go to the same address.
    pub async fn connect_to(info: DaemonInfo, opts: ConnectOptions) -> Result<(Client, mpsc::UnboundedReceiver<ClientEvent>)> {
        let (shared, rx) = Self::shared(opts, Discovery::Fixed(info));
        let timeout = shared.opts.request_timeout.clamp(Duration::from_millis(500), ATTEMPT_TIMEOUT);
        let guard = shared.attempt(timeout, false).await?;
        Ok((Self::start(shared, guard), rx))
    }

    fn shared(opts: ConnectOptions, discovery: Discovery) -> (Arc<Shared>, mpsc::UnboundedReceiver<ClientEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let (state, _) = watch::channel(ConnState::Reconnecting);
        let shared = Arc::new(Shared {
            opts,
            discovery,
            ids: AtomicU64::new(1),
            state,
            info: Mutex::new(None),
            subscriptions: Mutex::new(Vec::new()),
            events: Arc::new(EventSink::new(events)),
            http: OnceLock::new(),
        });
        (shared, rx)
    }

    fn start(shared: Arc<Shared>, guard: ConnGuard) -> Client {
        let conn = guard.disarm();
        shared.publish(&conn);
        let shutdown = CancellationToken::new();
        tokio::spawn(supervise(shared.clone(), conn, shutdown.clone()));
        Client { inner: Arc::new(ClientInner { shared, shutdown }) }
    }

    fn shared_state(&self) -> &Shared {
        &self.inner.shared
    }

    /// The daemon this client is (or was last) connected to.
    pub fn daemon_info(&self) -> DaemonInfo {
        lock(&self.shared_state().info).clone().unwrap_or_else(|| DaemonInfo {
            pid: 0,
            port: 0,
            token: String::new(),
            version: String::new(),
            protocol_version: 0,
            started_at: 0,
        })
    }

    /// True while a live connection is up (false while reconnecting).
    pub fn is_connected(&self) -> bool {
        matches!(&*self.shared_state().state.borrow(), ConnState::Connected(c) if !c.is_closed())
    }

    /// Raw request; returns the `result` JSON. While disconnected, waits for the reconnect up to
    /// `request_timeout`; a request already sent when the connection drops fails with
    /// `Disconnected` (it may or may not have run).
    pub async fn request(&self, cmd: Command) -> Result<serde_json::Value> {
        self.request_answer(cmd).await.map(|answer| answer.value)
    }

    /// `request`, keeping the response's stream position.
    async fn request_answer(&self, cmd: Command) -> Result<Answer> {
        let shared = self.shared_state();
        let deadline = Instant::now() + shared.opts.request_timeout;
        loop {
            let conn = shared.wait_connected(deadline).await?;
            match conn.request(&shared.ids, &cmd, deadline).await {
                Ok(answer) => return Ok(answer),
                Err(RequestError::NotSent) => continue,
                Err(RequestError::Failed(e)) => return Err(e),
            }
        }
    }

    pub async fn list_sessions(&self) -> Result<Vec<Session>> {
        decode("list_sessions", "sessions", self.request(Command::ListSessions).await?)
    }

    pub async fn create_session(&self, cwd: String, model: Option<ModelRef>, title: Option<String>) -> Result<Session> {
        self.create_session_with(NewSession { cwd, model, title, ..NewSession::default() }).await
    }

    pub async fn create_session_with(&self, params: NewSession) -> Result<Session> {
        let cmd = Command::CreateSession {
            cwd: params.cwd,
            model: params.model,
            title: params.title,
            effort: params.effort,
            permission_mode: params.permission_mode,
            parent_id: params.parent_id,
            group_id: params.group_id,
            tags: params.tags,
        };
        decode("create_session", "session", self.request(cmd).await?)
    }

    /// The full session. While subscribed, events of this session that were already queued on
    /// the event stream may be reflected in the snapshot too; use [`Client::get_session_synced`]
    /// to know which.
    pub async fn get_session(&self, id: &SessionId) -> Result<SessionSnapshot> {
        decode("get_session", "snapshot", self.request(Command::GetSession { session_id: id.clone() }).await?)
    }

    /// `get_session` plus the snapshot's position in the event stream, for re-syncing a session
    /// while its events keep streaming (after `Reconnected`, or on demand): replace the local
    /// copy with the snapshot, then skip this session's events numbered up to and including
    /// `stream_pos` (they are already in it) and apply the later ones. See [`ClientEvent`].
    pub async fn get_session_synced(&self, id: &SessionId) -> Result<SyncedSnapshot> {
        let answer = self.request_answer(Command::GetSession { session_id: id.clone() }).await?;
        let snapshot = decode("get_session", "snapshot", answer.value)?;
        Ok(SyncedSnapshot { snapshot, stream_pos: answer.stream_pos })
    }

    pub async fn delete_session(&self, id: &SessionId) -> Result<()> {
        lock(&self.shared_state().subscriptions).retain(|s| s != id);
        self.request(Command::DeleteSession { session_id: id.clone() }).await.map(drop)
    }

    pub async fn rename_session(&self, id: &SessionId, title: String) -> Result<()> {
        self.request(Command::RenameSession { session_id: id.clone(), title }).await.map(drop)
    }

    /// Subscriptions are remembered and restored after reconnects. The subscription is
    /// remembered before the request goes out, so a reconnect racing with it still restores it;
    /// it is forgotten again only when the daemon rejects it.
    pub async fn subscribe(&self, id: &SessionId) -> Result<()> {
        {
            let mut subs = lock(&self.shared_state().subscriptions);
            if !subs.contains(id) {
                subs.push(id.clone());
            }
        }
        match self.request(Command::Subscribe { session_id: id.clone() }).await {
            Ok(_) => Ok(()),
            Err(e @ ClientError::Daemon { .. }) => {
                lock(&self.shared_state().subscriptions).retain(|s| s != id);
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    pub async fn unsubscribe(&self, id: &SessionId) -> Result<()> {
        lock(&self.shared_state().subscriptions).retain(|s| s != id);
        self.request(Command::Unsubscribe { session_id: id.clone() }).await.map(drop)
    }

    /// Sessions currently remembered for re-subscription.
    pub fn subscriptions(&self) -> Vec<SessionId> {
        lock(&self.shared_state().subscriptions).clone()
    }

    pub async fn send_message(
        &self,
        id: &SessionId,
        text: String,
        attachments: Vec<AttachmentId>,
        delivery: Delivery,
    ) -> Result<SendResult> {
        self.send_message_as(id, text, attachments, delivery, None).await
    }

    /// `send_message` with an explicit origin (orchestrators, watchguards, other sessions).
    pub async fn send_message_as(
        &self,
        id: &SessionId,
        text: String,
        attachments: Vec<AttachmentId>,
        delivery: Delivery,
        origin: Option<MessageOrigin>,
    ) -> Result<SendResult> {
        let cmd = Command::SendMessage { session_id: id.clone(), text, attachments, delivery, origin, client_msg_id: None, keep_tools: false };
        decode("send_message", "send_result", self.request(cmd).await?)
    }

    pub async fn abort(&self, id: &SessionId) -> Result<()> {
        self.request(Command::Abort { session_id: id.clone(), keep_agents: false }).await.map(drop)
    }

    /// `abort`, returning the queued messages the daemon removed from the session (every
    /// client's, in queue order), so a client can put its own back into its composer. Empty when
    /// nothing was queued, or with an older daemon that keeps the queue.
    pub async fn abort_returning_queue(&self, id: &SessionId) -> Result<Vec<QueuedMessage>> {
        decode_returned_queue(self.request(Command::Abort { session_id: id.clone(), keep_agents: false }).await?)
    }

    pub async fn respond_permission(&self, id: &RequestId, decision: PermissionDecision, note: Option<String>) -> Result<()> {
        self.respond_permission_with(id, decision, note, None).await
    }

    /// [`Client::respond_permission`] with one of the request's `always_options` (`pattern`) to
    /// remember instead of its own pattern (an MCP server's every tool).
    pub async fn respond_permission_with(&self, id: &RequestId, decision: PermissionDecision, note: Option<String>, pattern: Option<String>) -> Result<()> {
        self.request(Command::RespondPermission { request_id: id.clone(), decision, note, pattern }).await.map(drop)
    }

    pub async fn set_model(&self, id: &SessionId, model: ModelRef, effort: Option<Effort>) -> Result<()> {
        self.request(Command::SetModel { session_id: id.clone(), model, effort }).await.map(drop)
    }

    pub async fn set_permission_mode(&self, id: &SessionId, mode: PermissionMode) -> Result<()> {
        self.request(Command::SetPermissionMode { session_id: id.clone(), mode }).await.map(drop)
    }

    pub async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        decode("list_models", "models", self.request(Command::ListModels).await?)
    }

    /// Re-fetches live model lists from every provider; returns the merged catalog.
    pub async fn refresh_models(&self) -> Result<Vec<ModelInfo>> {
        decode("refresh_models", "models", self.request(Command::RefreshModels).await?)
    }

    /// The second step of a "delete and scrub" (after [`Client::delete_session`]): the daemon
    /// truncates the write-ahead log and rewrites the database without its free pages, so nothing
    /// deleted earlier is left in the files. It blocks every write while it runs; offer it as an
    /// explicit action, never automatically.
    pub async fn scrub_store(&self) -> Result<()> {
        self.request(Command::ScrubStore).await.map(drop)
    }

    // ---- desktop additions (docs/desktop/PROTOCOL_ADDITIONS.md) ------------------------------
    //
    // An older daemon answers these with an error for which [`ClientError::is_unknown_command`] is
    // true: hide the feature instead of reporting it.

    /// Files under a session's directory, or under `cwd`, ranked for an `@` mention (`query` empty:
    /// the most recently modified files). Secret files and protected locations are never listed.
    pub async fn list_files(&self, target: FilesIn<'_>, query: &str, limit: Option<u32>) -> Result<ListFilesResult> {
        let (session_id, cwd) = match target {
            FilesIn::Session(id) => (Some(id.clone()), None),
            FilesIn::Dir(dir) => (None, Some(dir.to_owned())),
        };
        let cmd = Command::ListFiles { session_id, cwd, query: query.to_owned(), limit };
        decode("list_files", "list_files", self.request(cmd).await?)
    }

    /// The configuration as clients see it (no keys, header values or URL credentials).
    pub async fn get_config(&self) -> Result<ConfigView> {
        decode("get_config", "config", self.request(Command::GetConfig).await?)
    }

    /// A JSON merge-patch on config.toml, limited to the allowed fields (`ui.*`, `default_model`,
    /// `default_effort`, `permission_mode`, `resume_on_start`, `providers.<id>.{model_filter,
    /// curate_models, discover_models}`); anything else fails with code `forbidden_field`.
    pub async fn update_config(&self, patch: Value) -> Result<ConfigView> {
        decode("update_config", "config", self.request(Command::UpdateConfig { patch, base_revision: None }).await?)
    }

    /// [`Client::update_config`] for a patch built from the configuration at `base_revision`
    /// (`ConfigView::revision`): refused with code `stale` once it changed (config.toml edited by
    /// hand, another client), so a list sent whole never drops what was added meanwhile. Read the
    /// configuration again and rebuild the patch.
    pub async fn update_config_at(&self, patch: Value, base_revision: u64) -> Result<ConfigView> {
        let cmd = Command::UpdateConfig { patch, base_revision: Some(base_revision) };
        decode("update_config", "config", self.request(cmd).await?)
    }

    /// Takes a notice about config.toml away (`ConfigView::notices`).
    pub async fn dismiss_config_notice(&self, id: &str) -> Result<ConfigView> {
        decode("dismiss_config_notice", "config", self.request(Command::DismissConfigNotice { id: id.to_owned() }).await?)
    }

    /// Stores (`Some`) or removes (`None`) a provider's API key. The daemon never sends it back.
    pub async fn set_api_key(&self, provider: &str, key: Option<&str>) -> Result<SetApiKeyResult> {
        let cmd = Command::SetApiKey { provider: provider.to_owned(), key: key.map(ApiKey::new) };
        decode("set_api_key", "set_api_key", self.request(cmd).await?)
    }

    /// Asks the provider's endpoint for its model list. A failed test is `ok: false`, not an error.
    pub async fn test_provider(&self, provider: &str) -> Result<TestProviderResult> {
        decode("test_provider", "test_provider", self.request(Command::TestProvider { provider: provider.to_owned() }).await?)
    }

    /// Every `web_search` engine and how it stands now, in priority order.
    pub async fn list_search_engines(&self) -> Result<Vec<codado_core::protocol::SearchEngineStatus>> {
        let r: codado_core::protocol::ListSearchEnginesResult =
            decode("list_search_engines", "list_search_engines", self.request(Command::ListSearchEngines).await?)?;
        Ok(r.engines)
    }

    /// Stores (`Some`) or removes (`None`) a search engine's API key. The daemon never sends it back.
    pub async fn set_search_key(&self, engine: &str, key: Option<&str>) -> Result<codado_core::protocol::SetSearchKeyResult> {
        let cmd = Command::SetSearchKey { engine: engine.to_owned(), key: key.map(ApiKey::new) };
        decode("set_search_key", "set_search_key", self.request(cmd).await?)
    }

    /// One real search on one engine. A failed test is `ok: false`, not an error.
    pub async fn test_search_engine(&self, engine: &str) -> Result<codado_core::protocol::TestSearchEngineResult> {
        decode("test_search_engine", "test_search_engine", self.request(Command::TestSearchEngine { engine: engine.to_owned() }).await?)
    }

    // ---- MCP servers (docs/MCP_PLAN.md) ------------------------------------------------------

    /// The user's MCP servers and, with `cwd`, the project servers there (`.mcp.json`).
    pub async fn list_mcp_servers(&self, cwd: Option<&str>) -> Result<codado_core::mcp::ListMcpServersResult> {
        decode("list_mcp_servers", "list_mcp_servers", self.request(Command::ListMcpServers { cwd: cwd.map(str::to_owned) }).await?)
    }

    pub async fn add_mcp_server(&self, name: &str, server: codado_core::mcp::McpServerEdit) -> Result<codado_core::mcp::McpServerStatus> {
        let r: codado_core::mcp::McpServerResult = decode("add_mcp_server", "add_mcp_server", self.request(Command::AddMcpServer { name: name.to_owned(), server }).await?)?;
        Ok(r.server)
    }

    pub async fn update_mcp_server(&self, name: &str, server: codado_core::mcp::McpServerEdit) -> Result<codado_core::mcp::McpServerStatus> {
        let r: codado_core::mcp::McpServerResult =
            decode("update_mcp_server", "update_mcp_server", self.request(Command::UpdateMcpServer { name: name.to_owned(), server }).await?)?;
        Ok(r.server)
    }

    pub async fn remove_mcp_server(&self, name: &str) -> Result<()> {
        self.request(Command::RemoveMcpServer { name: name.to_owned() }).await.map(drop)
    }

    /// Starts a server again; `project` names a project server's directory.
    pub async fn restart_mcp_server(&self, name: &str, project: Option<&str>) -> Result<codado_core::mcp::McpServerStatus> {
        let cmd = Command::RestartMcpServer { name: name.to_owned(), project: project.map(str::to_owned) };
        let r: codado_core::mcp::McpServerResult = decode("restart_mcp_server", "restart_mcp_server", self.request(cmd).await?)?;
        Ok(r.server)
    }

    /// The server's stderr and codado's notes about it, oldest first.
    pub async fn mcp_server_log(&self, name: &str, project: Option<&str>) -> Result<Vec<String>> {
        let cmd = Command::McpServerLog { name: name.to_owned(), project: project.map(str::to_owned) };
        let r: codado_core::mcp::McpServerLogResult = decode("mcp_server_log", "mcp_server_log", self.request(cmd).await?)?;
        Ok(r.lines)
    }

    /// Approves (`Some(true)`), refuses (`Some(false)`) or forgets (`None`) a project's server.
    /// `fingerprint`: the entry the user was shown (its status's `fingerprint`), required to
    /// approve; the daemon refuses when the entry changed since.
    pub async fn trust_mcp_server(&self, project: &str, name: &str, allow: Option<bool>, fingerprint: Option<&str>) -> Result<codado_core::mcp::McpServerStatus> {
        let cmd = Command::TrustMcpServer { project: project.to_owned(), name: name.to_owned(), allow, fingerprint: fingerprint.map(str::to_owned) };
        let r: codado_core::mcp::McpServerResult = decode("trust_mcp_server", "trust_mcp_server", self.request(cmd).await?)?;
        Ok(r.server)
    }

    /// Starts signing in to a remote server: the address to open in a browser.
    pub async fn mcp_sign_in(&self, name: &str, project: Option<&str>) -> Result<String> {
        let cmd = Command::McpSignIn { name: name.to_owned(), project: project.map(str::to_owned) };
        let r: codado_core::mcp::McpSignInResult = decode("mcp_sign_in", "mcp_sign_in", self.request(cmd).await?)?;
        Ok(r.url)
    }

    pub async fn mcp_sign_out(&self, name: &str, project: Option<&str>) -> Result<()> {
        self.request(Command::McpSignOut { name: name.to_owned(), project: project.map(str::to_owned) }).await.map(drop)
    }

    /// Prompts and resources of the running servers of a session.
    pub async fn list_mcp_context(&self, session_id: &SessionId) -> Result<codado_core::mcp::ListMcpContextResult> {
        let cmd = Command::ListMcpContext { session_id: Some(session_id.clone()), cwd: None };
        decode("list_mcp_context", "list_mcp_context", self.request(cmd).await?)
    }

    /// Fills in a server's prompt: the text and attachments of a message, not sent yet.
    pub async fn get_mcp_prompt(
        &self,
        session_id: &SessionId,
        server: &str,
        name: &str,
        arguments: std::collections::BTreeMap<String, String>,
    ) -> Result<codado_core::mcp::McpPromptResult> {
        let cmd = Command::GetMcpPrompt { session_id: Some(session_id.clone()), cwd: None, server: server.to_owned(), name: name.to_owned(), arguments };
        decode("get_mcp_prompt", "get_mcp_prompt", self.request(cmd).await?)
    }

    /// The OpenAI-compatible services the daemon knows by name.
    pub async fn list_provider_presets(&self) -> Result<Vec<codado_core::protocol::ProviderPreset>> {
        let r: codado_core::protocol::ListProviderPresetsResult =
            decode("list_provider_presets", "list_provider_presets", self.request(Command::ListProviderPresets).await?)?;
        Ok(r.presets)
    }

    /// Adds a provider from a preset and/or a base URL. The daemon tests the connection first and
    /// saves nothing when it fails, unless `force`.
    pub async fn add_provider(
        &self,
        id: &str,
        preset: Option<&str>,
        base_url: Option<&str>,
        api_key: Option<&str>,
        force: bool,
    ) -> Result<codado_core::protocol::AddProviderResult> {
        let cmd = Command::AddProvider {
            id: id.to_owned(),
            preset: preset.map(str::to_owned),
            base_url: base_url.map(str::to_owned),
            api_key: api_key.map(ApiKey::new),
            force,
        };
        decode("add_provider", "add_provider", self.request(cmd).await?)
    }

    /// Removes a provider and the key codado stored for it.
    pub async fn remove_provider(&self, id: &str) -> Result<()> {
        self.request(Command::RemoveProvider { id: id.to_owned() }).await?;
        Ok(())
    }

    /// Changes a provider's address, extra headers or model-list settings. The daemon tests a
    /// changed connection first and saves nothing when it fails, unless `force`; on a different
    /// origin the provider keeps no key but `api_key`.
    pub async fn update_provider(
        &self,
        id: &str,
        edit: codado_core::protocol::ProviderEdit,
        api_key: Option<&str>,
        force: bool,
    ) -> Result<codado_core::protocol::UpdateProviderResult> {
        let cmd = Command::UpdateProvider { id: id.to_owned(), edit, api_key: api_key.map(ApiKey::new), force };
        decode("update_provider", "update_provider", self.request(cmd).await?)
    }

    /// Full-text search over session titles and message text.
    pub async fn search_sessions(&self, query: &str, limit: Option<u32>) -> Result<Vec<SearchHit>> {
        let cmd = Command::SearchSessions { query: query.to_owned(), limit };
        decode("search_sessions", "results", self.request(cmd).await?)
    }

    /// Spend and outcomes since `since` (ms since the epoch).
    pub async fn usage_summary(&self, since: i64) -> Result<UsageSummary> {
        decode("usage_summary", "usage_summary", self.request(Command::UsageSummary { since }).await?)
    }

    /// Health of every provider.
    pub async fn list_providers(&self) -> Result<Vec<ProviderStatus>> {
        decode("list_providers", "providers", self.request(Command::ListProviders).await?)
    }

    /// Branch, changes and upstream of a local directory.
    pub async fn get_workspace_info(&self, cwd: &str) -> Result<WorkspaceInfo> {
        decode("get_workspace_info", "workspace_info", self.request(Command::GetWorkspaceInfo { cwd: cwd.to_owned() }).await?)
    }

    /// The session's remembered "allow always" rules.
    pub async fn list_allow_rules(&self, id: &SessionId) -> Result<Vec<AllowRule>> {
        decode("list_allow_rules", "rules", self.request(Command::ListAllowRules { session_id: id.clone() }).await?)
    }

    pub async fn remove_allow_rule(&self, id: &SessionId, rule_id: &str) -> Result<()> {
        let cmd = Command::RemoveAllowRule { session_id: id.clone(), rule_id: rule_id.to_owned() };
        self.request(cmd).await.map(drop)
    }

    /// Background jobs of one session, or of every session (`None`).
    pub async fn list_jobs(&self, id: Option<&SessionId>) -> Result<Vec<Job>> {
        decode("list_jobs", "jobs", self.request(Command::ListJobs { session_id: id.cloned() }).await?)
    }

    /// Replaces the text of a queued message (`not_found` once it was delivered).
    pub async fn update_queued(&self, id: &SessionId, message_id: &MessageId, text: String) -> Result<()> {
        let cmd = Command::UpdateQueued { session_id: id.clone(), message_id: message_id.clone(), text };
        self.request(cmd).await.map(drop)
    }

    pub async fn remove_queued(&self, id: &SessionId, message_id: &MessageId) -> Result<()> {
        let cmd = Command::RemoveQueued { session_id: id.clone(), message_id: message_id.clone() };
        self.request(cmd).await.map(drop)
    }

    /// Turns a queued message into a steering message (delivered at the next step boundary).
    pub async fn promote_queued(&self, id: &SessionId, message_id: &MessageId) -> Result<()> {
        let cmd = Command::PromoteQueued { session_id: id.clone(), message_id: message_id.clone() };
        self.request(cmd).await.map(drop)
    }

    /// Runs the last user turn again after it failed or was stopped, without repeating the user's
    /// message. The failed answers are marked discarded (`messages_discarded`; kept, never sent
    /// to the model again) and a new turn starts. `invalid` while a turn runs or when the last
    /// turn completed; `session_not_found`.
    pub async fn retry_turn(&self, id: &SessionId) -> Result<()> {
        self.request(Command::RetryTurn { session_id: id.clone() }).await.map(drop)
    }

    /// What an agent changed in its git worktree (docs/AGENT_WORKTREES_PLAN.md).
    pub async fn agent_worktree_diff(&self, id: &SessionId) -> Result<AgentWorktreeDiff> {
        let cmd = Command::AgentWorktreeDiff { session_id: id.clone() };
        decode("agent_worktree_diff", "agent_worktree_diff", self.request(cmd).await?)
    }

    /// Merges, keeps or discards an agent's worktree. A conflict or a blocked merge is an
    /// answer (`outcome`) that changed nothing, not an error.
    pub async fn resolve_agent_worktree(&self, id: &SessionId, action: WorktreeAction) -> Result<ResolveWorktreeResult> {
        let cmd = Command::ResolveAgentWorktree { session_id: id.clone(), action };
        decode("resolve_agent_worktree", "resolve_agent_worktree", self.request(cmd).await?)
    }

    /// Sets a session's agent defaults (worktrees, the manager disposition); `None` keeps a value.
    pub async fn set_agent_options(&self, id: &SessionId, worktrees: Option<bool>, manager: Option<bool>) -> Result<AgentOptions> {
        let cmd = Command::SetAgentOptions { session_id: id.clone(), worktrees, manager, models: None };
        decode("set_agent_options", "agent_options", self.request(cmd).await?)
    }

    /// Sets the models a session's agents may use (empty: no list).
    pub async fn set_agent_models(&self, id: &SessionId, models: Vec<ModelRef>) -> Result<AgentOptions> {
        let cmd = Command::SetAgentOptions { session_id: id.clone(), worktrees: None, manager: None, models: Some(models) };
        decode("set_agent_options", "agent_options", self.request(cmd).await?)
    }

    /// The agent group a session belongs to: root, board and recent links.
    pub async fn get_agent_group(&self, id: &SessionId) -> Result<AgentGroup> {
        let cmd = Command::GetAgentGroup { session_id: id.clone() };
        decode("get_agent_group", "agent_group", self.request(cmd).await?)
    }

    /// Summarizes older turns into a structured checkpoint (`Session.meta["compaction"]`) while
    /// keeping recent turns verbatim. Unlocks sessions stuck in `error` state.
    pub async fn compact_session(&self, id: &SessionId, focus: Option<String>) -> Result<CompactSessionResult> {
        let cmd = Command::CompactSession { session_id: id.clone(), focus };
        decode("compact_session", "compact_session", self.request(cmd).await?)
    }

    /// A new session with the context up to a message (docs/FORKS_PLAN.md).
    pub async fn fork_session(
        &self,
        id: &SessionId,
        message_id: &MessageId,
        position: codado_core::protocol::ForkPosition,
        title: Option<String>,
    ) -> Result<codado_core::protocol::ForkSessionResult> {
        let cmd = Command::ForkSession { session_id: id.clone(), message_id: message_id.clone(), position, title, model: None, effort: None };
        decode("fork_session", "fork_session", self.request(cmd).await?)
    }

    /// Takes messages out of the context; they can be restored (docs/FORKS_PLAN.md).
    pub async fn discard_messages(
        &self,
        id: &SessionId,
        message_id: &MessageId,
        scope: codado_core::protocol::DiscardScope,
        allow_summary_reset: bool,
    ) -> Result<codado_core::protocol::DiscardMessagesResult> {
        let cmd = Command::DiscardMessages { session_id: id.clone(), message_id: message_id.clone(), scope, allow_summary_reset };
        decode("discard_messages", "discard_messages", self.request(cmd).await?)
    }

    /// What rewinding the files to just before `message_id`, or undoing the rewind `rewind_id`,
    /// would do (docs/CHECKPOINTS_PLAN.md). Changes nothing.
    pub async fn preview_file_rewind(
        &self,
        id: &SessionId,
        message_id: Option<&MessageId>,
        rewind_id: Option<&str>,
    ) -> Result<codado_core::protocol::FileRewindPreview> {
        let cmd = Command::PreviewFileRewind {
            session_id: id.clone(),
            message_id: message_id.cloned(),
            rewind_id: rewind_id.map(str::to_owned),
        };
        decode("preview_file_rewind", "preview_file_rewind", self.request(cmd).await?)
    }

    /// Rewinds the files as `preview_file_rewind` describes: conflicts are kept unless `overwrite`
    /// names them. See `Command::RewindFiles`.
    pub async fn rewind_files(
        &self,
        id: &SessionId,
        message_id: Option<&MessageId>,
        rewind_id: Option<&str>,
        overwrite: Vec<String>,
    ) -> Result<codado_core::protocol::RewindFilesResult> {
        let cmd = Command::RewindFiles {
            session_id: id.clone(),
            message_id: message_id.cloned(),
            rewind_id: rewind_id.map(str::to_owned),
            overwrite,
            skip: Vec::new(),
            conversation: false,
            allow_summary_reset: false,
        };
        decode("rewind_files", "rewind_files", self.request(cmd).await?)
    }

    /// Stops a background job (no permission prompt) and returns it as it is afterwards
    /// (`exited` once reaped, within about 5 s); `job_exited` follows. `not_found` for an unknown
    /// job.
    pub async fn kill_job(&self, job_id: &JobId) -> Result<Job> {
        decode("kill_job", "job", self.request(Command::KillJob { job_id: job_id.clone() }).await?)
    }

    // ---- watchguard ------------------------------------------------------------------------

    /// Starts (or changes) the watchguard of a session and returns the stored watch. A new
    /// objective starts a new watch; the same objective keeps the nudges used and the cost so far
    /// (raising a cap resumes a stopped watch). `invalid` for an empty objective or settings out
    /// of range, `unknown_model` for a judge model whose provider is not configured.
    pub async fn set_watch(&self, id: &SessionId, objective: &str, settings: WatchSettings) -> Result<WatchStatus> {
        let cmd = Command::SetWatch { session_id: id.clone(), objective: objective.to_owned(), settings };
        let watch: Option<WatchStatus> = decode("set_watch", "watch", self.request(cmd).await?)?;
        watch.ok_or_else(|| ClientError::Protocol("unexpected set_watch result: no watch".into()))
    }

    /// Stops watching a session and forgets its watch (fine when there is none).
    pub async fn clear_watch(&self, id: &SessionId) -> Result<()> {
        self.request(Command::ClearWatch { session_id: id.clone() }).await.map(drop)
    }

    /// The session's watch, `None` when it is not watched.
    pub async fn get_watch(&self, id: &SessionId) -> Result<Option<WatchStatus>> {
        decode("get_watch", "watch", self.request(Command::GetWatch { session_id: id.clone() }).await?)
    }

    fn http(&self) -> Result<&reqwest::Client> {
        self.shared_state().http()
    }

    /// The daemon to talk HTTP to: waits for a reconnect in progress so a live upgrade's new
    /// port and token are used.
    async fn http_target(&self) -> Result<DaemonInfo> {
        let shared = self.shared_state();
        let deadline = Instant::now() + shared.opts.request_timeout;
        Ok(shared.wait_connected(deadline).await?.info.clone())
    }

    /// HTTP POST /v1/attachments. A file over the daemon's `limits.max_attachment_bytes` fails
    /// with `ClientError::Daemon { code: "too_large", .. }`.
    pub async fn upload_attachment(
        &self,
        session_id: Option<&SessionId>,
        name: &str,
        mime: &str,
        bytes: Vec<u8>,
    ) -> Result<AttachmentMeta> {
        let info = self.http_target().await?;
        let mime = if mime.trim().is_empty() { "application/octet-stream" } else { mime.trim() };
        let size = bytes.len();
        let sent = self
            .http()?
            .post(http::upload_url(&info, session_id, name))
            .bearer_auth(&info.token)
            .header(reqwest::header::CONTENT_TYPE, mime)
            .body(bytes)
            .send()
            .await;
        let resp = match sent {
            Ok(resp) => resp,
            Err(e) => return Err(self.upload_send_error(&info, size, e).await),
        };
        let body = http::read_upload(resp, size).await?;
        serde_json::from_slice(&body).map_err(|e| ClientError::Protocol(format!("invalid attachment metadata: {e}")))
    }

    /// Classifies an upload whose request failed. The daemon refuses an oversized body as soon
    /// as it passes the limit: it answers 413 and closes the connection while we are still
    /// sending, and the resulting reset usually destroys that answer before we read it. Its
    /// upload route checks the Host, Origin and token first (from the request head alone, so a
    /// valid request is never cut short for those reasons) and only then reads the body, so a
    /// daemon that is still alive after cutting an upload short refused its size. Anything else
    /// stays a transport error.
    async fn upload_send_error(&self, info: &DaemonInfo, size: usize, e: reqwest::Error) -> ClientError {
        if http::broke_midway(&e) && self.daemon_alive(info).await {
            return http::too_large(size, "it closed the connection before the upload finished");
        }
        http::transport_error("attachment upload", e)
    }

    /// Whether the daemon at `info` answers its health check right now.
    async fn daemon_alive(&self, info: &DaemonInfo) -> bool {
        let Ok(client) = self.http() else { return false };
        match client.get(http::health_url(info)).timeout(HEALTH_TIMEOUT).send().await {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    /// HTTP GET /v1/attachments/<id>.
    pub async fn download_attachment(&self, id: &AttachmentId) -> Result<Vec<u8>> {
        let info = self.http_target().await?;
        let resp = self
            .http()?
            .get(http::download_url(&info, id))
            .bearer_auth(&info.token)
            .send()
            .await
            .map_err(|e| http::transport_error("attachment download", e))?;
        http::read_success("attachment download", resp).await
    }

    /// Asks the daemon to shut down. A daemon that drops the connection before answering
    /// (`now`) counts as success.
    pub async fn shutdown(&self, mode: ShutdownMode) -> Result<()> {
        match self.request(Command::Shutdown { mode }).await {
            Ok(_) | Err(ClientError::Disconnected) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decode_accepts_bare_and_wrapped_results() {
        let bare: Vec<u32> = decode("x", "items", json!([1, 2])).unwrap();
        assert_eq!(bare, vec![1, 2]);
        let wrapped: Vec<u32> = decode("x", "items", json!({"items": [3]})).unwrap();
        assert_eq!(wrapped, vec![3]);
        let err = decode::<Vec<u32>>("list_things", "items", json!({"other": 1})).unwrap_err();
        assert!(matches!(err, ClientError::Protocol(ref m) if m.contains("list_things")), "{err}");
    }

    #[test]
    fn abort_result_decodes_the_returned_queue() {
        let queued = json!({
            "id": "msg_1",
            "text": "next step",
            "attachments": [],
            "delivery": "queue",
            "origin": "user",
            "created_at": 5
        });
        let returned = decode_returned_queue(json!({ "returned_queue": [queued.clone()] })).unwrap();
        assert_eq!(returned.len(), 1);
        assert_eq!(returned[0].text, "next step");
        assert_eq!(returned[0].id.to_string(), "msg_1");
        assert_eq!(decode_returned_queue(json!([queued])).unwrap().len(), 1);
        // Older daemons answer `{}`.
        assert!(decode_returned_queue(json!({})).unwrap().is_empty());
        assert!(decode_returned_queue(Value::Null).unwrap().is_empty());
        assert!(decode_returned_queue(json!({ "returned_queue": [] })).unwrap().is_empty());
        let err = decode_returned_queue(json!({ "returned_queue": 7 })).unwrap_err();
        assert!(matches!(err, ClientError::Protocol(_)), "{err}");
    }

    #[test]
    fn unknown_commands_are_recognized_from_old_and_new_daemons() {
        let new = ClientError::Daemon { code: "unknown_command".into(), message: "unknown command `list_files`".into() };
        let old = ClientError::Daemon {
            code: "bad_request".into(),
            message: "invalid command: unknown variant `list_files`, expected one of `hello`".into(),
        };
        let other = ClientError::Daemon { code: "bad_request".into(), message: "missing field `cwd`".into() };
        assert!(new.is_unknown_command() && old.is_unknown_command());
        assert!(!other.is_unknown_command() && !ClientError::Timeout.is_unknown_command());
    }

    #[test]
    fn addition_results_decode_bare_and_wrapped() {
        let rules: Vec<AllowRule> =
            decode("list_allow_rules", "rules", json!({"rules": [{"id": "rule_1", "tool": "shell", "pattern": "ls"}]})).unwrap();
        assert_eq!(rules[0].created_at, 0);
        let summary: UsageSummary = decode("usage_summary", "usage_summary", json!({"total_usd": 1.5})).unwrap();
        assert_eq!(summary.total_usd, 1.5);
        let view: ConfigView = decode("get_config", "config", json!({"config": {"ui": {"theme": "light"}}})).unwrap();
        assert_eq!(view.ui.theme, codado_core::config::UiTheme::Light);
        let files: ListFilesResult = decode("list_files", "list_files", json!({"files": [], "truncated": true})).unwrap();
        assert!(files.truncated);
    }

    #[test]
    fn read_daemon_info_reports_missing_and_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.json");
        let err = read_daemon_info(&path).unwrap_err();
        assert!(matches!(err, ClientError::Connect(ref m) if m.contains("not running")), "{err}");
        std::fs::write(&path, b"{\"pid\": 1, \"po").unwrap();
        assert!(matches!(read_daemon_info(&path), Err(ClientError::Connect(_))));
        let info = DaemonInfo {
            pid: 7,
            port: 9,
            token: "tok".into(),
            version: "0.1.0".into(),
            protocol_version: 1,
            started_at: 5,
        };
        std::fs::write(&path, serde_json::to_vec(&info).unwrap()).unwrap();
        assert_eq!(read_daemon_info(&path).unwrap(), info);
    }
}
