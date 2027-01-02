//! `SessionHub`: the single in-process API over all sessions. The WS server is one adapter over
//! it; daemon modules (watchguard, orchestrator) use it directly.

use crate::actor::{Actor, ActorCmd};
use crate::events::{EventBus, WireEvent};
use crate::session::{self, SessionShared};
use codado_core::blob::BlobStore;
use codado_core::chat::ToolSpec;
use codado_core::config::{Config, ConfigView};
use codado_core::protocol::{
    AGENT_META_KEY, AllowRule, COMPACTION_META_KEY, CompactSessionResult, Event, Job, ListFilesResult, ProviderErrorInfo, ProviderStatus, SearchHit,
    SendResult, SessionSnapshot, SetApiKeyResult, ShutdownMode, TestProviderResult, UsageSummary, WorkspaceInfo,
};
use codado_core::{
    AttachmentId, Delivery, Effort, JobId, MessageId, MessageOrigin, ModelInfo, ModelRef, PermissionDecision, PermissionMode,
    QueuedMessage, RequestId, Session, SessionId, SessionStatus, UsageTotals, now_ms,
};
use codado_provider::ProviderRegistry;
use codado_store::Store;
use codado_tools::{FileTimes, JobRegistry, ToolPolicy, ToolRegistry};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::task::TaskTracker;

pub use crate::forks::ForkRequest;

/// Parameters for creating a session (mirrors `Command::CreateSession`).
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

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("session not found: {0}")]
    SessionNotFound(SessionId),
    #[error("permission request not found: {0}")]
    RequestNotFound(RequestId),
    #[error("unknown model: {0}")]
    UnknownModel(String),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("daemon is shutting down")]
    ShuttingDown,
    #[error("internal error: {0}")]
    Internal(String),
    /// `update_config` touched a field clients may not change.
    #[error("{0}")]
    ForbiddenField(String),
    #[error("provider not configured: {0}")]
    ProviderNotFound(String),
    /// A queued message, allow rule or similar item that does not exist (any more).
    #[error("{0}")]
    NotFound(String),
    /// `update_config` built on a configuration that changed since (`base_revision`).
    #[error("{0}")]
    Stale(String),
}

impl HubError {
    /// Stable machine-readable code used in protocol error responses.
    pub fn code(&self) -> &'static str {
        match self {
            Self::SessionNotFound(_) => "session_not_found",
            Self::RequestNotFound(_) => "request_not_found",
            Self::UnknownModel(_) => "unknown_model",
            Self::Invalid(_) => "invalid",
            Self::ShuttingDown => "shutting_down",
            Self::Internal(_) => "internal",
            Self::ForbiddenField(_) => "forbidden_field",
            Self::ProviderNotFound(_) => "provider_not_found",
            Self::NotFound(_) => "not_found",
            Self::Stale(_) => "stale",
        }
    }
}

pub type HubResult<T> = Result<T, HubError>;

/// The arguments of `rewind_files` (see `Command::RewindFiles` and docs/CHECKPOINTS_PLAN.md).
#[derive(Clone, Debug, Default)]
pub struct RewindRequest {
    /// Back to just before this message...
    pub message_id: Option<MessageId>,
    /// ...or undo this rewind.
    pub rewind_id: Option<String>,
    /// Files in conflict to overwrite anyway (absolute, as the preview lists them).
    pub overwrite: Vec<String>,
    /// Files to keep as they are.
    pub skip: Vec<String>,
    /// Also take the message and everything after it out of the context.
    pub conversation: bool,
    pub allow_summary_reset: bool,
}

const TITLE_MAX_CHARS: usize = 200;

#[derive(Clone)]
pub(crate) struct ActorHandle {
    tx: mpsc::UnboundedSender<ActorCmd>,
    shared: Arc<SessionShared>,
}

pub(crate) struct HubInner {
    pub store: Store,
    pub blobs: Arc<dyn BlobStore>,
    /// The configuration in effect; `update_config` and `set_api_key` replace it (see `config()`).
    config: RwLock<Arc<Config>>,
    /// Rebuilt when provider settings or keys change (see `providers()`).
    providers: RwLock<ProviderRegistry>,
    /// Providers were built from the configuration (false: a test passed its own registry).
    pub providers_from_config: bool,
    /// Configured providers that could not be built, and why.
    provider_failures: Mutex<BTreeMap<String, String>>,
    /// The tool sets sessions get (every tool; no agent tools; read-only), computed once: a
    /// session's profile follows from its meta and never changes (see `crate::agents`).
    pub profiles: crate::agents::Profiles,
    /// MCP servers and their tools (see `crate::mcp`).
    pub mcp: Arc<crate::mcp::McpManager>,
    /// The user's decisions about projects' agent types (see `crate::agent_types`).
    pub agent_type_trust: Arc<crate::mcp::project::Trust>,
    /// One change of an agent type's file at a time.
    pub agent_type_lock: tokio::sync::Mutex<()>,
    pub bus: EventBus,
    pub jobs: Arc<JobRegistry>,
    pub announced_jobs: crate::jobs::Announced,
    /// The language servers that check files after edits (docs/LSP_PLAN.md).
    pub lsp: codado_tools::lsp::LspManager,
    /// Protected locations and `webfetch` settings every tool run carries.
    pub policy: Arc<ToolPolicy>,
    pub install_id: String,
    pub data_dir: PathBuf,
    /// Where config.toml and `.env` live (`update_config`, `set_api_key`).
    pub config_dir: PathBuf,
    /// Where agents' git worktrees go (`crate::worktree`).
    pub worktrees_dir: PathBuf,
    /// Keys set with `set_api_key` while the daemon runs (never in the process environment).
    pub secrets: crate::settings::Secrets,
    /// One settings change at a time.
    pub settings_lock: tokio::sync::Mutex<()>,
    /// config.toml as last read or written, the record of the settings last accepted, and the
    /// notices about hand edits (`crate::config_watch`).
    pub(crate) config_guard: Mutex<crate::config_watch::Guard>,
    /// `ConfigView::revision`: one more for every change of the configuration in effect.
    pub(crate) config_revision: AtomicU64,
    pub health: crate::health::Health,
    /// How many requests go to a provider at once, and whose first.
    pub gate: crate::gate::Gate,
    pub files: crate::files::FileIndex,
    /// How `set_watch` / `clear_watch` reach the watchguard module.
    pub watch: crate::watchguard::Control,
    pub handoff_grace: Duration,
    pub idle_timeout: Duration,
    actors: Mutex<HashMap<SessionId, ActorHandle>>,
    deleted: Mutex<HashSet<SessionId>>,
    requests: Mutex<HashMap<RequestId, SessionId>>,
    file_times: Mutex<HashMap<SessionId, Arc<FileTimes>>>,
    /// Safety limits: the files each session's shell commands downloaded (`crate::safety`).
    safety_downloads: Mutex<HashMap<SessionId, Arc<crate::safety::Downloads>>>,
    /// Safety limits: the SSH hosts the user already uses, read from `~/.ssh` when the daemon
    /// started (`DaemonOptions::ssh_dir`).
    pub known_ssh_hosts: Arc<codado_tools::safety::KnownHosts>,
    /// Who is whose agent, and the `agent_wait`s running now.
    pub(crate) agents: crate::agents::Agents,
    /// Cancelled when the daemon stops: a manual compaction (which the session's actor waits for
    /// before it stops) ends then instead of holding up the shutdown for as long as the summarizer
    /// takes.
    pub(crate) compaction_stop: tokio_util::sync::CancellationToken,
    session_count: AtomicUsize,
    shutting_down: AtomicBool,
    tasks: TaskTracker,
    refresh: tokio::sync::Mutex<()>,
}

/// The locations no tool may list or open silently: codado's own data and configuration
/// directories and the `.env` file it loads provider keys from (the home-relative credential
/// stores are built into `ToolPolicy`).
fn build_policy(config: &Config, data_dir: &Path, config_dir: &Path) -> ToolPolicy {
    let mut protected = vec![data_dir.to_path_buf(), codado_core::paths::config_dir()];
    if config_dir != codado_core::paths::config_dir() {
        protected.push(config_dir.to_path_buf());
    }
    if let Some(env_file) = std::env::var_os(crate::config_load::ENV_FILE_VAR).filter(|v| !v.is_empty()) {
        protected.push(PathBuf::from(env_file));
    }
    // The shell tool saves the full output of truncated commands here, one directory per session
    // (removed with the session); reading them is not protected. `[git] trusted_dirs` decides
    // where the `git` tool may run `status` and `diff` (it is not a setting clients can change).
    ToolPolicy::new(protected, config.webfetch.clone())
        .with_saved_outputs(data_dir.join(OUTPUTS_DIR))
        .with_git(config.git.clone())
        .with_search(codado_tools::SearchRuntime::new(config.search.clone()))
        .with_desktop(codado_tools::DesktopSettings::new(config.desktop.clone()))
        // The browser's profile, downloads and spending live in the data directory; saved logins
        // (passwords) beside config.toml, both protected from every tool.
        .with_browser(codado_tools::BrowserSettings::new(
            config.browser.clone(),
            data_dir.to_path_buf(),
            config_dir.join(codado_tools::browser::logins::FILE_NAME),
        ))
}

/// `<data dir>/outputs/<session id>/<job id>.log`: saved shell output (see `build_policy`).
pub(crate) const OUTPUTS_DIR: &str = "outputs";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct HubParts {
    pub store: Store,
    pub config: Arc<Config>,
    pub providers: ProviderRegistry,
    pub providers_from_config: bool,
    pub provider_failures: BTreeMap<String, String>,
    pub tools: ToolRegistry,
    pub install_id: String,
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub worktrees_dir: PathBuf,
    pub handoff_grace: Duration,
    pub idle_timeout: Duration,
    pub session_count: usize,
    pub known_ssh_hosts: Arc<codado_tools::safety::KnownHosts>,
}

/// Rough token count of a text (four characters per token).
pub(crate) fn estimate_tokens(chars: usize) -> u64 {
    (chars as u64).div_ceil(4)
}

/// Estimated tokens of the system prompt and of the tool specs a request carries
/// (`usage_updated.context`, usage estimates of stopped requests).
pub(crate) fn context_base(system: &str, tool_specs: &[ToolSpec]) -> (u64, u64) {
    let tools_chars = serde_json::to_string(tool_specs).map_or(0, |s| s.chars().count());
    (estimate_tokens(system.chars().count()), estimate_tokens(tools_chars))
}

impl HubInner {
    pub fn new(p: HubParts) -> Arc<Self> {
        let profiles = crate::agents::Profiles::new(&p.tools);
        let policy = Arc::new(build_policy(&p.config, &p.data_dir, &p.config_dir));
        // Unix: jobs are journaled, so the next daemon can stop what a crash left behind.
        let jobs = if cfg!(unix) { JobRegistry::with_journal(p.data_dir.join("jobs.json")) } else { JobRegistry::new() };
        let bus = EventBus::new(crate::events::BUS_CAPACITY);
        let mcp = crate::mcp::McpManager::new(&p.data_dir, bus.clone(), p.config.clone());
        let lsp = codado_tools::lsp::LspManager::new(p.config.lsp.clone(), p.config.shell.clone());
        let gate = crate::gate::Gate::default();
        gate.configure(&p.config);
        let inner = Arc::new(Self {
            blobs: p.store.blobs(),
            store: p.store,
            config: RwLock::new(p.config),
            providers: RwLock::new(p.providers),
            providers_from_config: p.providers_from_config,
            provider_failures: Mutex::new(p.provider_failures),
            profiles,
            mcp,
            bus,
            jobs: Arc::new(jobs),
            announced_jobs: Default::default(),
            lsp,
            policy,
            install_id: p.install_id,
            agent_type_trust: crate::agent_types::new_trust(&p.data_dir),
            agent_type_lock: Default::default(),
            data_dir: p.data_dir,
            config_dir: p.config_dir,
            worktrees_dir: p.worktrees_dir,
            secrets: Default::default(),
            settings_lock: tokio::sync::Mutex::new(()),
            config_guard: Default::default(),
            config_revision: AtomicU64::new(1),
            health: Default::default(),
            gate,
            files: Default::default(),
            watch: Default::default(),
            handoff_grace: p.handoff_grace,
            idle_timeout: p.idle_timeout,
            actors: Mutex::new(HashMap::new()),
            deleted: Mutex::new(HashSet::new()),
            requests: Mutex::new(HashMap::new()),
            file_times: Mutex::new(HashMap::new()),
            safety_downloads: Mutex::new(HashMap::new()),
            known_ssh_hosts: p.known_ssh_hosts,
            agents: Default::default(),
            compaction_stop: Default::default(),
            session_count: AtomicUsize::new(p.session_count),
            shutting_down: AtomicBool::new(false),
            tasks: TaskTracker::new(),
            refresh: tokio::sync::Mutex::new(()),
        });
        inner.refresh_search();
        // The desktop tool's stop hotkey, pressed while a turn's indicator shows between its
        // desktop calls, stops that turn (a daemon gone, the handler is dropped).
        let hub = Arc::downgrade(&inner);
        codado_tools::desktop::on_stop_turn(move |id| match hub.upgrade() {
            Some(hub) => hub.desktop_hotkey_stop(id),
            None => codado_tools::desktop::TurnStop::Gone,
        });
        inner
    }

    /// The desktop stop hotkey was pressed while `id`'s turn had the indicator up between its
    /// calls: that turn stops (`ActorCmd::DesktopStop`). Says whether a turn of `id` runs here to
    /// stop (desktop control pauses only then). Called on the indicator's thread: never blocks.
    fn desktop_hotkey_stop(&self, id: &SessionId) -> codado_tools::desktop::TurnStop {
        // The session's lock only once the actors' is released: never both at once.
        let Some((shared, tx)) = lock(&self.actors).get(id).map(|h| (h.shared.clone(), h.tx.clone())) else {
            return codado_tools::desktop::TurnStop::NoTurn;
        };
        if !matches!(shared.lock().session.status, SessionStatus::Running | SessionStatus::AwaitingPermission) {
            return codado_tools::desktop::TurnStop::NoTurn;
        }
        match tx.send(ActorCmd::DesktopStop) {
            Ok(()) => codado_tools::desktop::TurnStop::Stopped,
            Err(_) => codado_tools::desktop::TurnStop::NoTurn,
        }
    }

    /// The configuration in effect now (a snapshot: a later settings change does not alter it).
    pub fn config(&self) -> Arc<Config> {
        self.config.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The configuration in effect and its revision, read together (the revision moves on with
    /// every change, under the same lock).
    pub(crate) fn config_with_revision(&self) -> (Arc<Config>, u64) {
        let slot = self.config.read().unwrap_or_else(|e| e.into_inner());
        (slot.clone(), self.config_revision.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Puts a configuration a client's settings command made in effect.
    pub(crate) fn set_config(&self, config: Config) {
        self.apply_config(config, crate::config_watch::ConfigSource::Client);
    }

    /// Puts `config` in effect: every part that keeps its own copy follows it, and the revision
    /// moves on with it.
    pub(crate) fn apply_config(&self, config: Config, source: crate::config_watch::ConfigSource) {
        self.policy.desktop.set(config.desktop.clone());
        self.policy.git.set(config.git.clone());
        self.policy.browser.set(config.browser.clone());
        if !config.browser.enabled
            && codado_tools::browser::running()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            // Turned off: the browser closes now rather than when it next goes idle.
            rt.spawn(codado_tools::browser::shutdown());
        }
        self.mcp.set_config(&config);
        self.gate.configure(&config);
        self.lsp.set_config(config.lsp.clone(), config.shell.clone());
        let baseline = crate::config_watch::Baseline::of(&config);
        {
            let mut slot = self.config.write().unwrap_or_else(|e| e.into_inner());
            self.config_revision.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *slot = Arc::new(config);
        }
        self.config_accepted(baseline, source);
        self.refresh_search();
    }

    /// The providers in effect now (cheap clone).
    pub fn providers(&self) -> ProviderRegistry {
        self.providers.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn set_providers(&self, providers: ProviderRegistry, failures: BTreeMap<String, String>) {
        *self.providers.write().unwrap_or_else(|e| e.into_inner()) = providers;
        *lock(&self.provider_failures) = failures;
    }

    /// The status of one provider: configured (built or not) or registered by a test.
    pub(crate) fn provider_status(&self, id: &str) -> Option<ProviderStatus> {
        let config = self.config();
        let registry = self.providers();
        let provider = registry.get(id);
        let cfg = config.providers.get(id);
        let failure = lock(&self.provider_failures).get(id).cloned();
        if provider.is_none() && cfg.is_none() {
            return None;
        }
        let live = self.health.live(id);
        let mut status = ProviderStatus {
            id: id.to_owned(),
            profile: cfg
                .map(|c| serde_json::to_value(c.profile).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default())
                .unwrap_or_else(|| "custom".to_owned()),
            // A provider a test registered itself carries its own credentials.
            has_api_key: cfg.is_none_or(|c| crate::settings::resolve_key(id, c, &config.providers, &self.secrets).is_some()),
            connected: live.connected,
            latency_ms: live.latency_ms,
            rate_limited_until: live.rate_limited_until,
            last_error: live.last_error,
            models: provider.as_ref().map_or(0, |p| u32::try_from(p.models().len()).unwrap_or(u32::MAX)),
        };
        if provider.is_none()
            && let Some(why) = failure
        {
            status.connected = Some(false);
            status.last_error = Some(ProviderErrorInfo { code: "config".into(), message: why, at: now_ms() });
        }
        Some(status)
    }

    /// Every provider's status, sorted by id.
    pub(crate) fn provider_statuses(&self) -> Vec<ProviderStatus> {
        let mut ids: Vec<String> = self.providers().provider_ids();
        ids.extend(self.config().providers.keys().cloned());
        ids.sort();
        ids.dedup();
        ids.iter().filter_map(|id| self.provider_status(id)).collect()
    }

    /// Sends `provider_status` when the provider's status changed since it was last sent.
    pub(crate) fn publish_provider_status(&self, id: &str) {
        if let Some(status) = self.provider_status(id)
            && self.health.should_publish(&status)
        {
            self.bus.emit(Event::ProviderStatus { status });
        }
    }

    pub fn file_times(&self, id: &SessionId) -> Arc<FileTimes> {
        lock(&self.file_times).entry(id.clone()).or_insert_with(|| Arc::new(FileTimes::saved_in(&self.data_dir.join(OUTPUTS_DIR), id.as_str()))).clone()
    }

    /// The files session `id`'s shell commands downloaded (safety limits: running one later is a
    /// `download_run` hit).
    pub(crate) fn safety_downloads(&self, id: &SessionId) -> Arc<crate::safety::Downloads> {
        lock(&self.safety_downloads).entry(id.clone()).or_default().clone()
    }

    /// The tool set of `session` (see `agents::Profiles::for_session`).
    /// The index of the notes for a session in `cwd` whose tool set has `memory` (`has_tool`), as its
    /// context carries it. `None` without notes, or when the user turned memory off.
    pub(crate) async fn memory_block(&self, cwd: &str, has_tool: bool) -> Option<String> {
        if !has_tool || !self.config().memory.enabled {
            return None;
        }
        let (dir, cwd) = (self.data_dir.clone(), PathBuf::from(cwd));
        let index = tokio::task::spawn_blocking(move || codado_tools::MemoryStore::new(&dir, &cwd).index()).await.ok()??;
        Some(crate::prompt::render_memory(&index))
    }

    pub(crate) fn profile_for(&self, session: &Session) -> Arc<crate::agents::ToolProfile> {
        self.profiles.narrowed(self.base_profile(session), session)
    }

    /// [`Self::profile_for`] before the session's agent type takes tools away.
    fn base_profile(&self, session: &Session) -> Arc<crate::agents::ToolProfile> {
        let config = self.config();
        let opt = crate::agents::OptIn { desktop: config.desktop.enabled, browser: config.browser.enabled };
        self.profiles.for_session(session, config.limits.max_agent_depth, opt)
    }

    /// The tool set of `session` for the next request: [`Self::profile_for`] plus the tools of
    /// its MCP servers (see `crate::mcp`), and the project servers waiting for approval. `wait`:
    /// first wait for servers that are still starting (until the token fires).
    pub(crate) async fn turn_profile(
        &self,
        session: &Session,
        wait: Option<&tokio_util::sync::CancellationToken>,
    ) -> (Arc<crate::agents::ToolProfile>, Vec<String>) {
        let base = self.base_profile(session);
        // The profile says which MCP tools it gets: none for prompt helpers, only those the user
        // marked read-only for `explore` agents (with or without the browser).
        let access = base.mcp;
        let window = self.providers().model_info(&session.model).map(|i| i.context_window);
        let (profile, pending) = self.mcp.session_profile(base, access, Path::new(&session.cwd), &session.meta, window, wait).await;
        (self.profiles.narrowed(profile, session), pending)
    }

    /// Runs `f` on the session's live state through its actor (loading the session if needed),
    /// serialized with the actor's other commands, and returns what it computed.
    pub(crate) async fn with_state<T: Send + 'static>(
        self: &Arc<Self>,
        id: &SessionId,
        f: impl FnOnce(&mut session::Guard<'_>) -> T + Send + 'static,
    ) -> HubResult<T> {
        let (tx, rx) = oneshot::channel();
        let run: crate::actor::StateEdit = Box::new(move |g: &mut session::Guard<'_>| {
            let _ = tx.send(f(g));
        });
        self.dispatch(id, ActorCmd::Edit(run)).await?;
        rx.await.map_err(|_| HubError::SessionNotFound(id.clone()))
    }

    /// Every provider key the daemon knows (configured, set with `set_api_key`, or read from the
    /// environment), for scrubbing text that is stored or shown (`compact::scrub_secrets`).
    pub(crate) fn secret_values(&self) -> Vec<String> {
        let config = self.config();
        let mut keys: Vec<String> = config
            .providers
            .iter()
            .filter_map(|(id, cfg)| crate::settings::resolve_key(id, cfg, &config.providers, &self.secrets))
            .chain(self.policy.search.secret_values())
            .chain(self.mcp.secret_values())
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// The live state of session `id`, when its actor is running.
    pub(crate) fn live_shared(&self, id: &SessionId) -> Option<Arc<SessionShared>> {
        lock(&self.actors).get(id).map(|h| h.shared.clone())
    }

    pub(crate) fn spawn_background(&self, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        self.tasks.spawn(fut);
    }

    pub fn register_request(&self, id: &RequestId, session: &SessionId) {
        lock(&self.requests).insert(id.clone(), session.clone());
    }

    pub fn unregister_request(&self, id: &RequestId) {
        lock(&self.requests).remove(id);
    }

    pub fn session_count(&self) -> usize {
        self.session_count.load(Ordering::Relaxed)
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn refresh_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.refresh
    }

    pub fn subscribe_wire(&self) -> broadcast::Receiver<Arc<WireEvent>> {
        self.bus.subscribe_wire()
    }

    /// Removes an idle actor unless a command is waiting for it. Sends happen under the same
    /// lock, so no command can be lost between the check and the removal.
    pub fn try_remove_idle(&self, shared: &Arc<SessionShared>, rx: &mpsc::UnboundedReceiver<ActorCmd>) -> bool {
        let mut actors = lock(&self.actors);
        // One with background jobs stays: it is the one to tell its model when they end or are stopped.
        if !rx.is_empty() || !self.jobs.running(&shared.id).is_empty() {
            return false;
        }
        if actors.get(&shared.id).is_some_and(|h| Arc::ptr_eq(&h.shared, shared)) {
            actors.remove(&shared.id);
        }
        true
    }

    pub fn remove_actor(&self, shared: &Arc<SessionShared>) {
        let mut actors = lock(&self.actors);
        if actors.get(&shared.id).is_some_and(|h| Arc::ptr_eq(&h.shared, shared)) {
            actors.remove(&shared.id);
        }
    }

    fn live(&self, id: &SessionId) -> Option<ActorHandle> {
        lock(&self.actors).get(id).cloned()
    }

    /// Final steps of a delete, run by the session's actor after its turn stopped. The session's
    /// agents are deleted after it (in the background: each one stops its own turn first).
    pub async fn finish_delete(self: &Arc<Self>, shared: &Arc<SessionShared>) -> HubResult<()> {
        let id = shared.id.clone();
        lock(&self.deleted).insert(id.clone());
        let pending: Vec<RequestId> = {
            let mut g = shared.lock();
            let ids = g.pending.iter().map(|p| p.request.id.clone()).collect();
            g.pending.clear();
            ids
        };
        {
            let mut requests = lock(&self.requests);
            for r in pending {
                requests.remove(&r);
            }
        }
        if let Err(e) = self.store.delete_session(&id).await {
            lock(&self.deleted).remove(&id);
            return Err(HubError::Internal(format!("cannot delete session: {e}")));
        }
        self.remove_actor(shared);
        self.after_delete(&id, |ev| shared.lock().emit(ev)).await;
        Ok(())
    }

    /// Claims the delete of a session that has no actor, so it can go without being loaded (see
    /// [`Self::delete_unloaded`]): false when it has an actor, which deletes it instead. Decided
    /// under the actors lock, where [`Self::spawn_actor`] checks `deleted` before registering: no
    /// actor can start for the session after a claim.
    pub(crate) fn claim_unloaded_delete(&self, id: &SessionId) -> bool {
        let actors = lock(&self.actors);
        if actors.contains_key(id) {
            return false;
        }
        lock(&self.deleted).insert(id.clone())
    }

    /// Deletes a session claimed by [`Self::claim_unloaded_delete`]. Starting its actor would load
    /// the whole transcript first (seconds for a long one, and again for every idle agent below
    /// it) only to drop it: nothing of it is running, so nothing needs stopping.
    pub(crate) async fn delete_unloaded(self: &Arc<Self>, id: &SessionId) -> HubResult<()> {
        let release = |e: HubError| {
            lock(&self.deleted).remove(id);
            Err(e)
        };
        match self.store.get_session(id).await {
            Ok(Some(_)) => {}
            Ok(None) => return release(HubError::SessionNotFound(id.clone())),
            Err(e) => return release(HubError::Internal(format!("cannot load session {id}: {e}"))),
        }
        if let Err(e) = self.store.delete_session(id).await {
            return release(HubError::Internal(format!("cannot delete session: {e}")));
        }
        self.after_delete(id, |ev| {
            self.bus.emit(ev);
        })
        .await;
        Ok(())
    }

    /// What follows a session's rows: its jobs stop, clients hear it is gone (`emit`), its saved
    /// output goes, and its agents are deleted after it.
    async fn after_delete(self: &Arc<Self>, id: &SessionId, emit: impl FnOnce(Event)) {
        lock(&self.file_times).remove(id);
        lock(&self.safety_downloads).remove(id);
        let worktree = self.agents.take_worktree(id);
        let agents = self.agents.remove(id);
        self.jobs.kill_session_jobs(id).await;
        codado_tools::terminal::close_session(id);
        codado_tools::canvas::forget_session(id);
        codado_tools::hints::forget_session(id);
        if let Some((wt, description)) = worktree {
            // Its jobs are stopped: nothing runs in the worktree any more.
            let agent = id.clone();
            self.tasks.spawn(async move {
                let note = crate::worktree::remove_for_delete(&wt, &description, agent.as_str()).await;
                if !note.is_empty() {
                    tracing::info!(session = %agent, "deleted agent's worktree: {note}");
                }
            });
        }
        let _ = self.session_count.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
        // Gone from every listing now; removing its saved output is the session's own business.
        emit(Event::SessionDeleted { session_id: id.clone() });
        // The store owns the database and the blobs; this directory is the one other place a
        // session's data lives (saved shell output). Jobs are stopped first so nothing writes
        // into it while it is removed.
        let (root, session) = (self.data_dir.join(OUTPUTS_DIR), id.0.clone());
        match tokio::task::spawn_blocking(move || codado_tools::privdir::remove_session_outputs(&root, &session)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(session = %id, "cannot remove the saved shell output of a deleted session: {e}"),
            Err(e) => tracing::warn!(session = %id, "removing the saved shell output of a deleted session failed: {e}"),
        }
        if !agents.is_empty() {
            self.tasks.spawn(crate::agents::delete_agents(self.clone(), agents));
        }
    }

    /// Loads a session and starts its actor (unless another caller just did).
    async fn spawn_actor(self: &Arc<Self>, id: &SessionId) -> HubResult<()> {
        if lock(&self.deleted).contains(id) {
            return Err(HubError::SessionNotFound(id.clone()));
        }
        let session = self
            .store
            .get_session(id)
            .await
            .map_err(|e| HubError::Internal(format!("cannot load session {id}: {e}")))?
            .ok_or_else(|| HubError::SessionNotFound(id.clone()))?;
        let messages = self
            .store
            .load_messages(id)
            .await
            .map_err(|e| HubError::Internal(format!("cannot load messages of {id}: {e}")))?;
        let mut session = session;
        if !session.queued.is_empty() {
            // A crash between storing a delivered message and persisting the shortened queue
            // leaves it in both places: it was delivered, so it must not be delivered again.
            let delivered: HashSet<&MessageId> = messages.iter().map(|m| &m.id).collect();
            session.queued.retain(|q| !delivered.contains(&q.id));
        }
        // Path rules with wildcards (an older daemon matched everything below them) are no longer
        // honoured: they go, and the next save stores the session without them.
        let dropped = crate::permissions::drop_wildcard_path_rules(&mut session.meta);
        if dropped > 0 {
            tracing::warn!(session = %id, "dropped {dropped} remembered path rule(s) with wildcards; the user is asked again");
        }
        // The compaction checkpoint's text lives in the blob the meta names; the model sees a
        // note in its place if the blob cannot be read (`SessionState::compaction`).
        let checkpoint = match codado_core::protocol::CompactionState::from_meta(&session.meta).and_then(|c| c.checkpoint_blob) {
            Some(sha) => match self.blobs.get(&sha).await {
                Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                Err(e) => {
                    tracing::warn!(session = %id, "cannot load the compaction checkpoint {sha}: {e}");
                    None
                }
            },
            None => None,
        };
        let mut actors = lock(&self.actors);
        if actors.contains_key(id) {
            return Ok(());
        }
        if lock(&self.deleted).contains(id) {
            return Err(HubError::SessionNotFound(id.clone()));
        }
        let flush = Duration::from_millis(self.config().limits.delta_flush_ms);
        let shared = Arc::new(SessionShared::new(session, messages, self.bus.clone(), self.store.clone(), flush));
        shared.lock().checkpoint = checkpoint;
        let (tx, rx) = mpsc::unbounded_channel();
        actors.insert(id.clone(), ActorHandle { tx, shared: shared.clone() });
        let actor = Actor::new(self.clone(), shared, rx);
        self.tasks.spawn(actor.run());
        Ok(())
    }

    /// Delivers a command to the session's actor, starting it if needed.
    pub async fn dispatch(self: &Arc<Self>, id: &SessionId, mut cmd: ActorCmd) -> HubResult<()> {
        for _ in 0..3 {
            let stale = {
                let mut actors = lock(&self.actors);
                match actors.get(id) {
                    Some(h) => match h.tx.send(cmd) {
                        Ok(()) => return Ok(()),
                        Err(mpsc::error::SendError(back)) => {
                            // The actor exited without unregistering (panic): replace it.
                            cmd = back;
                            actors.remove(id);
                            true
                        }
                    },
                    None => false,
                }
            };
            if stale {
                tracing::warn!(session = %id, "session actor had stopped; restarting it");
            }
            self.spawn_actor(id).await?;
        }
        Err(HubError::Internal(format!("session actor for {id} keeps stopping")))
    }

    /// Hands a command to the session's actor; commands handed over in order are applied in order.
    async fn enqueue<T>(
        self: &Arc<Self>,
        id: &SessionId,
        make: impl FnOnce(oneshot::Sender<HubResult<T>>) -> ActorCmd,
    ) -> HubResult<Reply<T>> {
        let (tx, rx) = oneshot::channel();
        self.dispatch(id, make(tx)).await?;
        Ok(Reply(rx))
    }

    async fn call<T>(self: &Arc<Self>, id: &SessionId, make: impl FnOnce(oneshot::Sender<HubResult<T>>) -> ActorCmd) -> HubResult<T> {
        self.enqueue(id, make).await?.wait().await
    }

    pub async fn snapshot_with_seq(self: &Arc<Self>, id: &SessionId) -> HubResult<(SessionSnapshot, u64)> {
        self.call(id, ActorCmd::Snapshot).await
    }

    /// Stops every live session according to `mode` and waits until they have persisted.
    pub async fn shutdown(self: &Arc<Self>, mode: ShutdownMode) {
        // Agents are sessions: they stop and resume like any other, and a report that could not be
        // delivered while stopping is delivered by the next daemon (`agents::report_pending`).
        self.shutting_down.store(true, Ordering::SeqCst);
        self.compaction_stop.cancel();
        let handles: Vec<ActorHandle> = lock(&self.actors).values().cloned().collect();
        let mut waits = Vec::with_capacity(handles.len());
        for h in handles {
            let (tx, rx) = oneshot::channel();
            if h.tx.send(ActorCmd::Shutdown { mode, reply: tx }).is_ok() {
                waits.push(rx);
            }
        }
        for w in waits {
            let _ = w.await;
        }
        // The desktop indicator goes with the daemon (the turns that showed it ended above).
        codado_tools::desktop::shutdown();
        codado_tools::browser::shutdown().await;
        codado_tools::terminal::shutdown();
        codado_tools::canvas::shutdown().await;
        // MCP servers close with the daemon (a live upgrade starts them again, lazily).
        self.mcp.shutdown().await;
        if let Err(e) = self.store.flush().await {
            tracing::error!("store flush failed during shutdown: {e}");
        }
    }

    /// Tells sessions about background jobs that ended on their own (not killed).
    pub async fn watch_jobs(self: Arc<Self>, stop: tokio_util::sync::CancellationToken) {
        let mut rx = self.jobs.subscribe();
        loop {
            let ev = tokio::select! {
                _ = stop.cancelled() => return,
                ev = rx.recv() => ev,
            };
            match ev {
                Ok(codado_tools::JobEvent::Exited { job_id, session_id, exit }) => {
                    if lock(&self.deleted).contains(&session_id) {
                        continue;
                    }
                    self.announce_job_exited(&job_id, &session_id, &exit);
                    // A background build may have changed files the mention index holds.
                    self.files.invalidate();
                    if exit.killed || self.is_shutting_down() {
                        continue;
                    }
                    let command = self.jobs.info(&job_id).map(|i| i.command).unwrap_or_default();
                    let command = command.lines().next().unwrap_or("").chars().take(200).collect::<String>();
                    let how = match exit.code {
                        Some(code) => format!("exited with code {code}"),
                        None => "ended".to_owned(),
                    };
                    let how = match &exit.over_memory {
                        Some(why) => format!("{how} ({why})"),
                        None => how,
                    };
                    let text = if command.is_empty() {
                        format!("Background job {job_id} {how}. Use job_output to read its final output.")
                    } else {
                        format!("Background job {job_id} (`{command}`) {how}. Use job_output to read its final output.")
                    };
                    if let Err(e) = self.dispatch(&session_id, ActorCmd::Notify { text, origin: MessageOrigin::System, wake: true }).await {
                        tracing::debug!(session = %session_id, "cannot deliver job notice: {e}");
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!("missed {n} background job events"),
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    /// Applies a stronger shutdown mode to sessions that are already stopping.
    pub fn escalate(&self, mode: ShutdownMode) {
        for h in lock(&self.actors).values() {
            let (reply, _) = oneshot::channel();
            let _ = h.tx.send(ActorCmd::Shutdown { mode, reply });
        }
    }

    /// Waits until every actor task (including ones started during shutdown) has finished.
    pub async fn wait_actors(&self, timeout: Duration) {
        self.tasks.close();
        let _ = tokio::time::timeout(timeout, self.tasks.wait()).await;
    }
}

/// The answer to a command already handed to a session actor (see `HubInner::enqueue`).
pub(crate) struct Reply<T>(oneshot::Receiver<HubResult<T>>);

impl<T> Reply<T> {
    pub async fn wait(self) -> HubResult<T> {
        self.0.await.map_err(|_| HubError::Internal("the session actor stopped before answering".into()))?
    }
}

#[derive(Clone)]
pub struct SessionHub {
    pub(crate) inner: Arc<HubInner>,
}

impl SessionHub {
    pub(crate) fn new(inner: Arc<HubInner>) -> Self {
        Self { inner }
    }

    /// Every event for every session, in per-session order. Slow receivers that lag get
    /// `RecvError::Lagged` and must re-sync with `get_session`.
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.inner.bus.subscribe()
    }

    pub async fn list_sessions(&self) -> HubResult<Vec<Session>> {
        let mut sessions = self
            .inner
            .store
            .list_sessions()
            .await
            .map_err(|e| HubError::Internal(format!("cannot list sessions: {e}")))?;
        let live: Vec<ActorHandle> = lock(&self.inner.actors).values().cloned().collect();
        let deleted = lock(&self.inner.deleted).clone();
        sessions.retain(|s| !deleted.contains(&s.id));
        for h in live {
            let current = h.shared.lock().session.clone();
            match sessions.iter_mut().find(|s| s.id == current.id) {
                Some(s) => *s = current,
                None => sessions.push(current),
            }
        }
        sessions.retain(|s| !crate::prompt_helper::is_helper(s));
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
        Ok(sessions)
    }

    pub async fn create_session(&self, params: NewSession) -> HubResult<Session> {
        let mut meta = serde_json::Value::Object(serde_json::Map::new());
        let models = self.inner.config().agent_models.clone();
        if !models.is_empty() {
            codado_core::protocol::AgentOptions { models, ..Default::default() }.store_in(&mut meta);
        }
        self.create_session_with_meta(params, meta).await
    }

    /// Creates the session of an agent: `meta.agent` is set from the start, so its first turn
    /// already has the agent's tool profile.
    pub(crate) async fn create_agent_session(&self, params: NewSession, agent: &codado_core::protocol::AgentMeta) -> HubResult<Session> {
        let mut meta = serde_json::Value::Object(serde_json::Map::new());
        agent.store_in(&mut meta);
        self.create_session_with_meta(params, meta).await
    }

    async fn create_session_with_meta(&self, params: NewSession, meta: serde_json::Value) -> HubResult<Session> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        let cwd = validate_cwd(&params.cwd).await?;
        let model = params.model.unwrap_or_else(|| self.inner.config().default_model.clone());
        self.check_model(&model)?;
        let now = now_ms();
        let title = params
            .title
            .map(|t| clean_title(&t))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| session::DEFAULT_TITLE.to_owned());
        let session = Session {
            id: SessionId::new(),
            title,
            cwd,
            model,
            effort: params.effort.unwrap_or(self.inner.config().default_effort),
            permission_mode: params.permission_mode.unwrap_or(self.inner.config().permission_mode),
            status: SessionStatus::Idle,
            created_at: now,
            updated_at: now,
            parent_id: params.parent_id,
            group_id: params.group_id,
            tags: params.tags,
            meta,
            usage: UsageTotals::default(),
            message_count: 0,
            queued: Vec::new(),
            todos: Vec::new(),
            last_user_at: None,
            archived_at: None,
        };
        self.inner
            .store
            .upsert_session(&session)
            .await
            .map_err(|e| HubError::Internal(format!("cannot save session: {e}")))?;
        self.inner.session_count.fetch_add(1, Ordering::Relaxed);
        self.inner.bus.emit(Event::SessionUpserted { session: session.clone() });
        Ok(session)
    }

    pub async fn get_session(&self, id: &SessionId) -> HubResult<SessionSnapshot> {
        Ok(self.inner.snapshot_with_seq(id).await?.0)
    }

    /// Whether the session exists (live or stored).
    pub async fn session_exists(&self, id: &SessionId) -> HubResult<bool> {
        if self.inner.live(id).is_some() {
            return Ok(true);
        }
        if lock(&self.inner.deleted).contains(id) {
            return Ok(false);
        }
        self.inner
            .store
            .get_session(id)
            .await
            .map(|s| s.is_some())
            .map_err(|e| HubError::Internal(format!("cannot load session {id}: {e}")))
    }

    pub async fn delete_session(&self, id: &SessionId) -> HubResult<()> {
        self.dispatch_delete(id).await?.wait().await
    }

    /// `delete_session` up to the point where the session has the command (see `Reply`). A session
    /// that is not loaded is deleted without loading it; it is marked deleted before this returns,
    /// so commands handed over after it find it gone.
    pub(crate) async fn dispatch_delete(&self, id: &SessionId) -> HubResult<Reply<()>> {
        if self.inner.claim_unloaded_delete(id) {
            let (tx, rx) = oneshot::channel();
            let (inner, id) = (self.inner.clone(), id.clone());
            self.inner.tasks.spawn(async move {
                let _ = tx.send(inner.delete_unloaded(&id).await);
            });
            return Ok(Reply(rx));
        }
        self.inner.enqueue(id, ActorCmd::Delete).await
    }

    /// `archive_session`: archives the session and every agent below it (`archived`), or brings
    /// them back. Refused, with nothing changed, while any of them runs: stop it first.
    pub async fn archive_session(&self, id: &SessionId, archived: bool) -> HubResult<()> {
        if !self.session_exists(id).await? {
            return Err(HubError::SessionNotFound(id.clone()));
        }
        let tree: Vec<SessionId> = self.inner.agents.tree(id).into_iter().map(|(s, _)| s).collect();
        let busy = |s: &SessionId| {
            self.inner.live_shared(s).is_some_and(|sh| {
                let g = sh.lock();
                matches!(g.session.status, SessionStatus::Running | SessionStatus::AwaitingPermission) || session::has_pending_input(&g.session)
            })
        };
        if tree.iter().any(busy) {
            return Err(HubError::Invalid("the session or one of its agents is running; stop it first".into()));
        }
        let at = archived.then(codado_core::now_ms);
        for s in &tree {
            self.inner.enqueue(s, |reply| ActorCmd::Archive { at, reply }).await?.wait().await?;
        }
        Ok(())
    }

    // ---- agent worktrees and groups (docs/AGENT_WORKTREES_PLAN.md) ---------------------------

    /// `agent_worktree_diff`: what an agent changed in its git worktree.
    pub async fn agent_worktree_diff(&self, id: &SessionId) -> HubResult<codado_core::protocol::AgentWorktreeDiff> {
        let row = self.session_row(id).await?;
        let wt = codado_core::protocol::AgentMeta::from_meta(&row.meta)
            .and_then(|a| a.worktree)
            .ok_or_else(|| HubError::Invalid(format!("{id} is not an agent with a git worktree")))?;
        if matches!(wt.state, codado_core::protocol::WorktreeState::Merged | codado_core::protocol::WorktreeState::Discarded) {
            return Ok(codado_core::protocol::AgentWorktreeDiff { worktree: wt, commits: 0, files: Vec::new(), uncommitted: 0, patch: String::new(), truncated: false });
        }
        let s = crate::worktree::summary(&wt, true).await.map_err(|e| HubError::Internal(format!("cannot read the agent's changes: {e}")))?;
        let (patch, truncated) = s.patch.unwrap_or_default();
        Ok(codado_core::protocol::AgentWorktreeDiff { worktree: wt, commits: s.commits, files: s.files, uncommitted: s.uncommitted, patch, truncated })
    }

    /// `resolve_agent_worktree`: the user's Merge / Keep / Discard. The user decides here, so it
    /// does not ask; a conflict or a blocked merge is an answer, not an error.
    pub async fn resolve_agent_worktree(
        &self,
        id: &SessionId,
        action: codado_core::protocol::WorktreeAction,
    ) -> HubResult<codado_core::protocol::ResolveWorktreeResult> {
        if !self.session_exists(id).await? {
            return Err(HubError::SessionNotFound(id.clone()));
        }
        crate::agents::resolve_worktree(&self.inner, id, action).await.map_err(HubError::Invalid)
    }

    /// `set_agent_options`: a session's agent defaults (`meta.agent_options`); returns them all.
    pub async fn set_agent_options(&self, id: &SessionId, worktrees: Option<bool>, manager: Option<bool>) -> HubResult<codado_core::protocol::AgentOptions> {
        self.inner
            .with_state(id, move |g| {
                let mut o = codado_core::protocol::AgentOptions::from_meta(&g.session.meta);
                let before = o.clone();
                if let Some(w) = worktrees {
                    o.worktrees = w;
                }
                if let Some(m) = manager {
                    o.manager = m;
                }
                if o != before {
                    o.store_in(&mut g.session.meta);
                    g.upserted();
                }
                o
            })
            .await
    }

    /// The models a session's agents may use (`meta.agent_options.models`; empty: no list). Agents
    /// that run already keep theirs.
    pub async fn set_agent_models(&self, id: &SessionId, models: Vec<ModelRef>) -> HubResult<codado_core::protocol::AgentOptions> {
        let models = crate::agent_models::clean(models).map_err(HubError::Invalid)?;
        self.inner
            .with_state(id, move |g| {
                let mut o = codado_core::protocol::AgentOptions::from_meta(&g.session.meta);
                if o.models != models {
                    o.models = models;
                    o.store_in(&mut g.session.meta);
                    g.upserted();
                }
                o
            })
            .await
    }

    /// codado's data folder, which holds the notes of the `memory` tool.
    pub(crate) fn memory_dir(&self) -> PathBuf {
        self.inner.data_dir.clone()
    }

    /// The agent types: the client commands (see `crate::agent_types`).
    pub(crate) fn inner(&self) -> &Arc<HubInner> {
        &self.inner
    }

    /// Where a terminal of session `id` opens; its changes go to every client.
    pub(crate) async fn terminal_spec(&self, id: &SessionId, shell: Option<String>, cols: u16, rows: u16) -> HubResult<codado_tools::terminal::OpenSpec> {
        let session = self.session_row(id).await?;
        let bus = self.inner.bus.clone();
        Ok(codado_tools::terminal::OpenSpec {
            session: id.clone(),
            cwd: session.cwd.into(),
            shell,
            cols,
            rows,
            config: self.inner.config().shell.clone(),
            listener: Arc::new(move |terminal, closed| {
                bus.emit(Event::TerminalState { terminal, closed });
            }),
        })
    }

    /// `get_agent_group`: the group `id` belongs to, its board and recent links.
    pub async fn get_agent_group(&self, id: &SessionId) -> HubResult<codado_core::protocol::AgentGroup> {
        if !self.session_exists(id).await? {
            return Err(HubError::SessionNotFound(id.clone()));
        }
        Ok(crate::agents::group(&self.inner, id).await)
    }

    pub async fn rename_session(&self, id: &SessionId, title: String) -> HubResult<()> {
        self.dispatch_rename(id, title).await?.wait().await
    }

    pub(crate) async fn dispatch_rename(&self, id: &SessionId, title: String) -> HubResult<Reply<()>> {
        let title = clean_title(&title);
        if title.is_empty() {
            return Err(HubError::Invalid("title must not be empty".into()));
        }
        self.inner.enqueue(id, |reply| ActorCmd::Rename { title, reply }).await
    }

    pub async fn send_message(
        &self,
        id: &SessionId,
        text: String,
        attachments: Vec<AttachmentId>,
        delivery: Delivery,
        origin: MessageOrigin,
    ) -> HubResult<SendResult> {
        self.dispatch_send(id, text, attachments, delivery, origin, None, false).await?.wait().await
    }

    /// `send_message` with the client's id for the send: a send whose `client_msg_id` the
    /// session already has (queued, or a user message of the history) adds nothing and answers
    /// the earlier message (`SendResult.duplicate`).
    pub async fn send_message_once(
        &self,
        id: &SessionId,
        text: String,
        attachments: Vec<AttachmentId>,
        delivery: Delivery,
        origin: MessageOrigin,
        client_msg_id: String,
    ) -> HubResult<SendResult> {
        self.dispatch_send(id, text, attachments, delivery, origin, Some(client_msg_id), false).await?.wait().await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn dispatch_send(
        &self,
        id: &SessionId,
        text: String,
        attachments: Vec<AttachmentId>,
        delivery: Delivery,
        origin: MessageOrigin,
        client_msg_id: Option<String>,
        keep_tools: bool,
    ) -> HubResult<Reply<SendResult>> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        if text.trim().is_empty() && attachments.is_empty() {
            return Err(HubError::Invalid("message is empty".into()));
        }
        let origin = checked_origin(origin)?;
        if let Some(c) = &client_msg_id
            && !valid_client_msg_id(c)
        {
            return Err(HubError::Invalid("client_msg_id must be 1 to 128 printable ASCII characters".into()));
        }
        for a in &attachments {
            let found = self
                .inner
                .store
                .attachment(a)
                .await
                .map_err(|e| HubError::Internal(format!("cannot look up attachment {a}: {e}")))?;
            if found.is_none() {
                return Err(HubError::Invalid(format!("unknown attachment {a}")));
            }
        }
        let msg = QueuedMessage { id: MessageId::new(), text, attachments, delivery, origin, created_at: now_ms(), client_msg_id, keep_tools, quick_reply: None };
        self.inner.enqueue(id, |reply| ActorCmd::Send { msg, reply }).await
    }

    /// Stops the running turn; resolves once that turn has ended. Queued messages are not run
    /// afterwards: they are removed from the session (see `abort_returning_queue`).
    pub async fn abort(&self, id: &SessionId) -> HubResult<()> {
        self.abort_returning_queue(id).await.map(drop)
    }

    /// `abort`, returning the user's queued messages it removed from the session, so a client
    /// can put them back into its composer. Messages sent after the abort run once the stopped
    /// turn has ended. Daemon notes stay queued for the next turn.
    pub async fn abort_returning_queue(&self, id: &SessionId) -> HubResult<Vec<QueuedMessage>> {
        self.dispatch_abort(id, false).await?.wait().await
    }

    /// `abort` of this session alone (`Command::Abort { keep_agents: true }`): its running agents
    /// keep working, and their reports wait in the session until the user writes again.
    pub async fn abort_keeping_agents(&self, id: &SessionId) -> HubResult<Vec<QueuedMessage>> {
        self.dispatch_abort(id, true).await?.wait().await
    }

    pub(crate) async fn dispatch_abort(&self, id: &SessionId, keep_agents: bool) -> HubResult<Reply<Vec<QueuedMessage>>> {
        self.inner.enqueue(id, move |reply| if keep_agents { ActorCmd::AbortOwn(reply) } else { ActorCmd::Abort(reply) }).await
    }

    pub async fn respond_permission(&self, id: &RequestId, decision: PermissionDecision, note: Option<String>) -> HubResult<()> {
        self.respond_permission_with(id, decision, note, None).await
    }

    /// [`Self::respond_permission`] with the "allow always" the user picked among the request's
    /// `always_options` (`None`: the request's own `pattern`).
    pub async fn respond_permission_with(
        &self,
        id: &RequestId,
        decision: PermissionDecision,
        note: Option<String>,
        pattern: Option<String>,
    ) -> HubResult<()> {
        let session = lock(&self.inner.requests).get(id).cloned().ok_or_else(|| HubError::RequestNotFound(id.clone()))?;
        let handle = self.inner.live(&session).ok_or_else(|| HubError::RequestNotFound(id.clone()))?;
        let resolved = handle.shared.resolve_permission(id, decision, note, pattern).map_err(|_| HubError::RequestNotFound(id.clone()))?;
        let mut requests = lock(&self.inner.requests);
        for r in resolved {
            requests.remove(&r);
        }
        Ok(())
    }

    pub async fn set_model(&self, id: &SessionId, model: ModelRef, effort: Option<Effort>) -> HubResult<()> {
        self.dispatch_set_model(id, model, effort).await?.wait().await
    }

    pub(crate) async fn dispatch_set_model(&self, id: &SessionId, model: ModelRef, effort: Option<Effort>) -> HubResult<Reply<()>> {
        self.check_model(&model)?;
        self.inner.enqueue(id, |reply| ActorCmd::SetModel { model, effort, reply }).await
    }

    pub async fn set_permission_mode(&self, id: &SessionId, mode: PermissionMode) -> HubResult<()> {
        self.dispatch_set_permission_mode(id, mode).await?.wait().await
    }

    pub(crate) async fn dispatch_set_permission_mode(&self, id: &SessionId, mode: PermissionMode) -> HubResult<Reply<()>> {
        self.inner.enqueue(id, |reply| ActorCmd::SetMode { mode, reply }).await
    }

    /// Replaces `Session.meta` (module state such as a watchguard objective). The daemon's own
    /// keys (`context`, `permission_rules`) are preserved.
    pub async fn set_meta(&self, id: &SessionId, meta: serde_json::Value) -> HubResult<()> {
        self.inner.call(id, |reply| ActorCmd::SetMeta { meta, reply }).await
    }

    /// Runs `f` on the session's live state (loading the session if needed) and returns what it
    /// computed: nothing is copied but what `f` takes (daemon modules, e.g. the watchguard's
    /// digest of a long history).
    pub(crate) async fn inspect<T: Send + 'static>(
        &self,
        id: &SessionId,
        f: impl FnOnce(&session::SessionState) -> T + Send + 'static,
    ) -> HubResult<T> {
        let (tx, rx) = oneshot::channel();
        let run = Box::new(move |st: &session::SessionState| {
            let _ = tx.send(f(st));
        });
        self.inner.dispatch(id, ActorCmd::Inspect(run)).await?;
        rx.await.map_err(|_| HubError::Internal(format!("session {id} is not available")))
    }

    /// Atomic read-modify-write of one module-owned key of `Session.meta` (see
    /// [`crate::actor::MetaEdit`]); returns the value stored afterwards. The daemon's own keys
    /// are refused.
    pub(crate) async fn edit_meta(&self, id: &SessionId, key: &str, edit: crate::actor::MetaEdit) -> HubResult<Option<serde_json::Value>> {
        if matches!(
            key,
            session::META_CONTEXT
                | session::META_RULES
                | COMPACTION_META_KEY
                | AGENT_META_KEY
                | session::META_AGENT_WAKES
                | crate::situation::META_SITUATION
                | codado_core::protocol::AGENT_OPTIONS_META_KEY
                | crate::worktree::GUARD_META_KEY
        ) {
            return Err(HubError::Invalid(format!("`{key}` is owned by the daemon")));
        }
        let key = key.to_owned();
        self.inner.call(id, |reply| ActorCmd::EditMeta { key, edit, reply }).await
    }

    pub fn list_models(&self) -> Vec<ModelInfo> {
        self.inner.providers().list_models()
    }

    /// Sessions currently loaded in memory (each has a live actor). Idle sessions unload after a
    /// while and reload on demand.
    pub fn loaded_session_count(&self) -> usize {
        lock(&self.inner.actors).len()
    }

    /// Re-fetches every provider's live model list, updates the cache file and returns the
    /// merged catalog. Discovery failures become notices.
    pub async fn refresh_models(&self) -> HubResult<Vec<ModelInfo>> {
        Ok(crate::catalog::refresh(&self.inner).await)
    }

    /// Truncates the write-ahead log and rewrites the database without its free pages (see
    /// `Command::ScrubStore`). Blocks every write while it runs.
    pub async fn scrub_store(&self) -> HubResult<()> {
        self.inner.store.scrub().await.map_err(|e| HubError::Internal(format!("cannot scrub the store: {e}")))
    }

    // ---- desktop additions (docs/desktop/PROTOCOL_ADDITIONS.md) -----------------------------

    /// A session's row (live or stored), without loading its messages.
    pub(crate) async fn session_row(&self, id: &SessionId) -> HubResult<Session> {
        if let Some(h) = self.inner.live(id) {
            return Ok(h.shared.lock().session.clone());
        }
        if lock(&self.inner.deleted).contains(id) {
            return Err(HubError::SessionNotFound(id.clone()));
        }
        self.inner
            .store
            .get_session(id)
            .await
            .map_err(|e| HubError::Internal(format!("cannot load session {id}: {e}")))?
            .ok_or_else(|| HubError::SessionNotFound(id.clone()))
    }

    /// The working directory of a session (live or stored).
    pub(crate) async fn session_cwd(&self, id: &SessionId) -> HubResult<String> {
        Ok(self.session_row(id).await?.cwd)
    }

    /// Files under the session's directory (or `cwd`) ranked for `query` (`@` mentions). Secret
    /// files and protected locations are never listed.
    pub async fn list_files(
        &self,
        session_id: Option<&SessionId>,
        cwd: Option<&str>,
        query: &str,
        limit: Option<u32>,
    ) -> HubResult<ListFilesResult> {
        let root = match (session_id, cwd) {
            (Some(id), _) => self.session_cwd(id).await?,
            (None, Some(cwd)) => validate_cwd(cwd).await?,
            (None, None) => return Err(HubError::Invalid("list_files needs a session_id or a cwd".into())),
        };
        let limit = limit.unwrap_or(crate::files::DEFAULT_LIMIT);
        self.inner.files.query(Path::new(&root), &self.inner.policy, query, limit).await.map_err(HubError::Invalid)
    }

    /// The configuration as clients may see it (no keys, header values or URL credentials), after
    /// a hand edit of config.toml was applied (unless a settings change is in progress).
    pub async fn get_config(&self) -> ConfigView {
        if let Ok(_guard) = self.inner.settings_lock.try_lock() {
            self.inner.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        }
        self.inner.config_view()
    }

    /// Applies an allowlisted JSON merge-patch to config.toml and to the configuration in effect.
    pub async fn update_config(&self, patch: serde_json::Value) -> HubResult<ConfigView> {
        self.inner.update_config(patch, None).await
    }

    /// [`SessionHub::update_config`], refused with `stale` unless the configuration is still at
    /// `base_revision` (`ConfigView::revision`) once config.toml's hand edits are applied.
    pub async fn update_config_at(&self, patch: serde_json::Value, base_revision: Option<u64>) -> HubResult<ConfigView> {
        self.inner.update_config(patch, base_revision).await
    }

    /// Takes a notice about config.toml away (`ConfigView::notices`).
    pub fn dismiss_config_notice(&self, id: &str) -> HubResult<ConfigView> {
        self.inner.dismiss_config_notice(id)?;
        Ok(self.inner.config_view())
    }

    /// Stores (`Some`) or removes (`None`) a provider's API key in `<config_dir>/.env`.
    pub async fn set_api_key(&self, provider: &str, key: Option<&str>) -> HubResult<SetApiKeyResult> {
        self.inner.set_api_key(provider, key).await
    }

    /// Every `web_search` engine and how it stands now.
    pub fn list_search_engines(&self) -> codado_core::protocol::ListSearchEnginesResult {
        self.inner.list_search_engines()
    }

    /// The language servers: which were found, which run (docs/LSP_PLAN.md).
    pub fn lsp_status(&self) -> codado_core::protocol::LspStatusResult {
        self.inner.lsp.status()
    }

    /// What the `desktop` tool did lately, newest first (docs/DESKTOP_CONTROL_PLAN.md).
    pub fn desktop_activity(&self) -> codado_core::protocol::DesktopActivityResult {
        codado_tools::desktop::activity::recent()
    }

    /// Stores or removes a search engine's API key.
    pub async fn set_search_key(&self, engine: &str, key: Option<&str>) -> HubResult<codado_core::protocol::SetSearchKeyResult> {
        self.inner.set_search_key(engine, key).await
    }

    /// One real search on one engine.
    pub async fn test_search_engine(&self, engine: &str) -> HubResult<codado_core::protocol::TestSearchEngineResult> {
        self.inner.test_search_engine(engine).await
    }

    /// The `browser` tool's browser, solving services, spending and saved logins.
    pub async fn browser_status(&self) -> HubResult<codado_core::protocol::BrowserStatusResult> {
        self.inner.browser_status().await
    }

    /// Downloads Chrome for Testing into the data directory.
    pub async fn install_browser(&self) -> HubResult<codado_core::protocol::BrowserStatusResult> {
        self.inner.install_browser().await
    }

    /// Closes the browser and deletes its profile (every site signed out).
    pub async fn clear_browser_profile(&self) -> HubResult<codado_core::protocol::BrowserStatusResult> {
        self.inner.clear_browser_profile().await
    }

    /// Stores or removes a captcha-solving service's key.
    pub async fn set_solver_key(&self, service: &str, key: Option<&str>) -> HubResult<codado_core::protocol::SetSolverKeyResult> {
        self.inner.set_solver_key(service, key).await
    }

    /// Asks a solving service for the balance (free).
    pub async fn test_solver(&self, service: &str) -> HubResult<codado_core::protocol::TestSolverResult> {
        self.inner.test_solver(service).await
    }

    /// Adds or replaces a saved login (`password: None` keeps the stored one).
    pub async fn set_browser_login(&self, name: &str, site: &str, username: &str, password: Option<&str>) -> HubResult<codado_core::protocol::BrowserLoginsResult> {
        self.inner.set_browser_login(name, site, username, password).await
    }

    pub async fn remove_browser_login(&self, name: &str) -> HubResult<codado_core::protocol::BrowserLoginsResult> {
        self.inner.remove_browser_login(name).await
    }

    /// A saved login's password, for the user.
    pub async fn reveal_browser_login(&self, name: &str) -> HubResult<codado_core::protocol::RevealBrowserLoginResult> {
        self.inner.reveal_browser_login(name).await
    }

    /// Asks the provider's configured endpoint for its model list.
    pub async fn test_provider(&self, provider: &str) -> HubResult<TestProviderResult> {
        self.inner.test_provider(provider).await
    }

    /// The OpenAI-compatible services codado knows by name.
    pub fn list_provider_presets(&self) -> Vec<codado_core::protocol::ProviderPreset> {
        self.inner.list_provider_presets()
    }

    /// Adds a provider (never changes an existing one); tested first unless `force`.
    pub async fn add_provider(
        &self,
        id: &str,
        preset: Option<&str>,
        base_url: Option<&str>,
        api_key: Option<&str>,
        force: bool,
    ) -> HubResult<codado_core::protocol::AddProviderResult> {
        self.inner.add_provider(id, preset, base_url, api_key, force).await
    }

    /// Removes a provider and the key codado stored for it.
    pub async fn remove_provider(&self, id: &str) -> HubResult<()> {
        self.inner.remove_provider(id).await
    }

    /// Changes a provider's address, headers or model-list settings; a changed connection is
    /// tested first unless `force`, and no key or header value reaches a different origin.
    pub async fn update_provider(
        &self,
        id: &str,
        edit: &codado_core::protocol::ProviderEdit,
        api_key: Option<&str>,
        force: bool,
    ) -> HubResult<codado_core::protocol::UpdateProviderResult> {
        self.inner.update_provider(id, edit, api_key, force).await
    }

    // ---- MCP servers (see `crate::mcp::commands`) -----------------------------------------

    pub fn list_mcp_servers(&self, cwd: Option<&str>) -> codado_core::mcp::ListMcpServersResult {
        self.inner.list_mcp_servers(cwd)
    }

    pub async fn add_mcp_server(&self, name: &str, server: codado_core::mcp::McpServerEdit) -> HubResult<codado_core::mcp::McpServerResult> {
        self.inner.add_mcp_server(name, server).await
    }

    pub async fn update_mcp_server(&self, name: &str, server: codado_core::mcp::McpServerEdit) -> HubResult<codado_core::mcp::McpServerResult> {
        self.inner.update_mcp_server(name, server).await
    }

    pub async fn remove_mcp_server(&self, name: &str) -> HubResult<()> {
        self.inner.remove_mcp_server(name).await
    }

    pub async fn restart_mcp_server(&self, name: &str, project: Option<&str>) -> HubResult<codado_core::mcp::McpServerResult> {
        self.inner.restart_mcp_server(name, project).await
    }

    pub fn mcp_server_log(&self, name: &str, project: Option<&str>) -> HubResult<codado_core::mcp::McpServerLogResult> {
        self.inner.mcp_server_log(name, project)
    }

    pub async fn trust_mcp_server(
        &self,
        project: &str,
        name: &str,
        allow: Option<bool>,
        fingerprint: Option<&str>,
    ) -> HubResult<codado_core::mcp::McpServerResult> {
        self.inner.trust_mcp_server(project, name, allow, fingerprint).await
    }

    pub async fn mcp_sign_in(&self, name: &str, project: Option<&str>) -> HubResult<codado_core::mcp::McpSignInResult> {
        self.inner.mcp_sign_in(name, project).await
    }

    pub async fn mcp_sign_out(&self, name: &str, project: Option<&str>) -> HubResult<()> {
        self.inner.mcp_sign_out(name, project).await
    }

    /// Full-text search over session titles and message text.
    pub async fn search_sessions(&self, query: &str, limit: Option<u32>) -> HubResult<Vec<SearchHit>> {
        let limit = limit.unwrap_or(30).clamp(1, 200) as usize;
        let hits = self
            .inner
            .store
            .search_sessions(query, limit)
            .await
            .map_err(|e| HubError::Internal(format!("search failed: {e}")))?;
        let deleted = lock(&self.inner.deleted).clone();
        let helper = |id: &SessionId| {
            self.inner.live_shared(id).is_some_and(|s| crate::prompt_helper::is_helper(&s.lock().session))
        };
        Ok(hits.into_iter().filter(|h| !deleted.contains(&h.session_id) && !helper(&h.session_id)).map(wire_hit).collect())
    }

    /// Spend and outcomes since `since` (ms since the epoch).
    pub async fn usage_summary(&self, since: i64) -> HubResult<UsageSummary> {
        let u = self
            .inner
            .store
            .usage_summary(since)
            .await
            .map_err(|e| HubError::Internal(format!("cannot compute the usage summary: {e}")))?;
        Ok(wire_usage(u))
    }

    /// Health of every configured or registered provider.
    pub fn list_providers(&self) -> Vec<ProviderStatus> {
        self.inner.provider_statuses()
    }

    /// Branch, changes and upstream of a local directory (hardened git; see `workspace`).
    pub async fn workspace_info(&self, cwd: &str) -> HubResult<WorkspaceInfo> {
        let dir = validate_cwd(cwd).await?;
        let git = self.inner.config().git.clone();
        Ok(crate::workspace::workspace_info(&dir, &git).await)
    }

    /// The session's remembered "allow always" rules.
    pub async fn list_allow_rules(&self, id: &SessionId) -> HubResult<Vec<AllowRule>> {
        self.inner.call(id, ActorCmd::Rules).await
    }

    pub async fn remove_allow_rule(&self, id: &SessionId, rule_id: String) -> HubResult<()> {
        self.dispatch_remove_allow_rule(id, rule_id).await?.wait().await
    }

    pub(crate) async fn dispatch_remove_allow_rule(&self, id: &SessionId, rule_id: String) -> HubResult<Reply<()>> {
        self.inner.enqueue(id, |reply| ActorCmd::RemoveRule { rule_id, reply }).await
    }

    /// Background jobs of one session, or of every session.
    pub async fn list_jobs(&self, id: Option<&SessionId>) -> HubResult<Vec<Job>> {
        let sessions: Vec<SessionId> = match id {
            Some(id) => {
                if !self.session_exists(id).await? {
                    return Err(HubError::SessionNotFound(id.clone()));
                }
                vec![id.clone()]
            }
            None => self.list_sessions().await?.into_iter().map(|s| s.id).collect(),
        };
        Ok(self.inner.wire_jobs(&sessions))
    }

    pub async fn update_queued(&self, id: &SessionId, message_id: MessageId, text: String) -> HubResult<()> {
        self.dispatch_queue_edit(id, message_id, crate::actor::QueueEdit::Text(text)).await?.wait().await
    }

    pub async fn remove_queued(&self, id: &SessionId, message_id: MessageId) -> HubResult<()> {
        self.dispatch_queue_edit(id, message_id, crate::actor::QueueEdit::Remove).await?.wait().await
    }

    /// Turns a queued message into a steering message (delivered at the next step boundary).
    pub async fn promote_queued(&self, id: &SessionId, message_id: MessageId) -> HubResult<()> {
        self.dispatch_queue_edit(id, message_id, crate::actor::QueueEdit::Promote).await?.wait().await
    }

    pub(crate) async fn dispatch_queue_edit(
        &self,
        id: &SessionId,
        message_id: MessageId,
        edit: crate::actor::QueueEdit,
    ) -> HubResult<Reply<()>> {
        self.inner.enqueue(id, |reply| ActorCmd::EditQueued { message_id, edit, reply }).await
    }

    /// Runs the last user turn again after it failed or was stopped, without repeating the user's
    /// message: the trailing failed or stopped answers are marked discarded (kept and shown,
    /// never sent to the model again) and a new turn starts. `invalid` while a turn runs or when
    /// the last turn completed.
    pub async fn retry_turn(&self, id: &SessionId) -> HubResult<()> {
        self.dispatch_retry_turn(id).await?.wait().await
    }

    /// A new session with the context up to a message; the source is not touched. Built from the
    /// stored rows through the source's actor, so it works on any session, loaded or not, and
    /// while the source runs. See docs/FORKS_PLAN.md.
    pub async fn fork_session(&self, id: &SessionId, req: crate::forks::ForkRequest) -> HubResult<codado_core::protocol::ForkSessionResult> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        if let Some(model) = &req.model {
            self.check_model(model)?;
        }
        let (source, messages) = self.inner.with_state(id, |g| (g.session.clone(), g.messages.clone())).await?;
        if crate::prompt_helper::is_helper(&source) {
            return Err(HubError::Invalid("a prompt helper cannot be forked".into()));
        }
        let mut plan = crate::forks::plan_fork(&source, &messages, &req, now_ms())?;
        drop(messages);
        plan.session.title = clean_title(&plan.session.title);
        // The models the chat's agents may use are part of how the user set the chat up; an
        // agent's are its group's.
        let models = crate::agent_models::of_group(&self.inner, id).await;
        if !models.is_empty() {
            codado_core::protocol::AgentOptions { models, ..Default::default() }.store_in(&mut plan.session.meta);
        }
        let fork_id = plan.session.id.clone();
        let copied_messages = plan.messages.len() as u64;
        self.inner
            .store
            .insert_session_with_messages(&plan.session, &plan.messages)
            .await
            .map_err(|e| HubError::Internal(format!("cannot save the fork: {e}")))?;
        self.inner.session_count.fetch_add(1, Ordering::Relaxed);
        self.inner.bus.emit(Event::SessionUpserted { session: plan.session.clone() });
        if let Some(text) = plan.note.take() {
            self.inner.dispatch(&fork_id, ActorCmd::Notify { text, origin: MessageOrigin::System, wake: false }).await?;
        }
        let inner = self.inner.clone();
        let session = self
            .inner
            .with_state(&fork_id, move |g| {
                crate::forks::refresh_context(&inner, g, &crate::converter::MediaCache::default());
                g.upserted();
                g.session.clone()
            })
            .await?;
        Ok(codado_core::protocol::ForkSessionResult { session, draft: plan.draft, changed_files: plan.changed_files, copied_messages })
    }

    /// Takes messages out of the context; `restore_messages` brings them back.
    pub async fn discard_messages(
        &self,
        id: &SessionId,
        message_id: MessageId,
        scope: codado_core::protocol::DiscardScope,
        allow_summary_reset: bool,
    ) -> HubResult<codado_core::protocol::DiscardMessagesResult> {
        self.dispatch_discard_messages(id, message_id, scope, allow_summary_reset).await?.wait().await
    }

    pub(crate) async fn dispatch_discard_messages(
        &self,
        id: &SessionId,
        message_id: MessageId,
        scope: codado_core::protocol::DiscardScope,
        allow_summary_reset: bool,
    ) -> HubResult<Reply<codado_core::protocol::DiscardMessagesResult>> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        self.inner.enqueue(id, |reply| ActorCmd::Discard { message_id, scope, allow_summary_reset, reply }).await
    }

    /// Puts removed messages back into the context.
    pub async fn restore_messages(
        &self,
        id: &SessionId,
        message_ids: Vec<MessageId>,
        allow_summary_reset: bool,
    ) -> HubResult<codado_core::protocol::RestoreMessagesResult> {
        self.dispatch_restore_messages(id, message_ids, allow_summary_reset).await?.wait().await
    }

    pub(crate) async fn dispatch_restore_messages(
        &self,
        id: &SessionId,
        message_ids: Vec<MessageId>,
        allow_summary_reset: bool,
    ) -> HubResult<Reply<codado_core::protocol::RestoreMessagesResult>> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        self.inner.enqueue(id, |reply| ActorCmd::Restore { message_ids, allow_summary_reset, reply }).await
    }

    /// Erases removed messages for good; the spend they carry stays.
    pub async fn erase_messages(&self, id: &SessionId, message_ids: Vec<MessageId>) -> HubResult<codado_core::protocol::EraseMessagesResult> {
        self.dispatch_erase_messages(id, message_ids).await?.wait().await
    }

    pub(crate) async fn dispatch_erase_messages(
        &self,
        id: &SessionId,
        message_ids: Vec<MessageId>,
    ) -> HubResult<Reply<codado_core::protocol::EraseMessagesResult>> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        self.inner.enqueue(id, |reply| ActorCmd::Erase { message_ids, reply }).await
    }

    /// What rewinding the files to just before `message_id` (or undoing the rewind `rewind_id`)
    /// would do, file by file (docs/CHECKPOINTS_PLAN.md). Changes nothing.
    pub async fn preview_file_rewind(
        &self,
        id: &SessionId,
        message_id: Option<MessageId>,
        rewind_id: Option<String>,
    ) -> HubResult<codado_core::protocol::FileRewindPreview> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        let anchor = self
            .inner
            .with_state(id, move |g| crate::checkpoints::anchor(g, message_id.as_ref(), rewind_id.as_deref()))
            .await??;
        crate::checkpoints::preview(&self.inner, &anchor).await
    }

    /// Rewinds the files as `preview_file_rewind` describes (see `Command::RewindFiles`).
    pub async fn rewind_files(
        &self,
        id: &SessionId,
        request: RewindRequest,
    ) -> HubResult<codado_core::protocol::RewindFilesResult> {
        self.dispatch_rewind_files(id, request).await?.wait().await
    }

    pub(crate) async fn dispatch_rewind_files(
        &self,
        id: &SessionId,
        request: RewindRequest,
    ) -> HubResult<Reply<codado_core::protocol::RewindFilesResult>> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        self.inner.enqueue(id, |reply| ActorCmd::RewindFiles { request, reply }).await
    }

    /// Starts a prompt helper (docs/PROMPT_HELPER_PLAN.md).
    pub async fn start_prompt_helper(
        &self,
        session_id: Option<SessionId>,
        cwd: Option<String>,
        draft: String,
        attachments: Vec<String>,
        model: Option<ModelRef>,
    ) -> HubResult<codado_core::protocol::PromptHelperResult> {
        use codado_core::protocol::{PromptHelperMeta, PromptHelperResult};
        if draft.trim().is_empty() {
            return Err(HubError::Invalid("there is nothing to optimize: the draft is empty".into()));
        }
        let secrets = self.inner.secret_values();
        let (parent, digest) = match &session_id {
            Some(id) => {
                let inner_secrets = secrets.clone();
                let (session, digest) = self
                    .inner
                    .with_state(id, move |g| {
                        let digest = crate::prompt_helper::digest(g, &inner_secrets);
                        (g.session.clone(), digest)
                    })
                    .await?;
                (Some(session), digest)
            }
            None => (None, None),
        };
        let cwd = match (&parent, cwd) {
            (Some(s), _) => s.cwd.clone(),
            (None, Some(cwd)) => cwd,
            (None, None) => return Err(HubError::Invalid("a prompt helper needs a session or a directory".into())),
        };
        let session_model = parent.as_ref().map_or_else(|| self.inner.config().default_model.clone(), |s| s.model.clone());
        let model = model.unwrap_or_else(|| crate::prompt_helper::quick_model(&self.list_models(), &session_model));
        self.check_model(&model)?;
        let mut meta = serde_json::Value::Object(serde_json::Map::new());
        PromptHelperMeta { of: session_id.clone() }.store_in(&mut meta);
        // The parent's environment block, so the first request does not wait for git.
        if let (Some(context), Some(map)) = (parent.as_ref().and_then(|s| s.meta.get(session::META_CONTEXT)), meta.as_object_mut()) {
            map.insert(session::META_CONTEXT.to_owned(), context.clone());
        }
        let params = NewSession {
            cwd,
            model: Some(model.clone()),
            title: Some(crate::prompt_helper::TITLE.to_owned()),
            effort: Some(Effort::Off),
            permission_mode: parent.as_ref().map(|s| s.permission_mode),
            parent_id: session_id,
            group_id: None,
            tags: Vec::new(),
        };
        let helper = self.create_session_with_meta(params, meta).await?;
        let first = crate::prompt_helper::first_message(digest.as_deref(), &draft, &attachments, &secrets);
        if let Err(e) = self.send_message(&helper.id, first, Vec::new(), Delivery::Queue, MessageOrigin::User).await {
            let _ = self.delete_session(&helper.id).await;
            return Err(e);
        }
        Ok(PromptHelperResult { helper_id: helper.id.clone(), model, session: helper })
    }

    /// Ends a prompt helper: its spend moves to its parent session and it is deleted.
    pub async fn close_prompt_helper(&self, id: &SessionId) -> HubResult<()> {
        use codado_core::protocol::PromptHelperMeta;
        let (meta, usages) = self
            .inner
            .with_state(id, |g| {
                (PromptHelperMeta::from_meta(&g.session.meta), g.messages.iter().filter_map(|m| m.usage).collect::<Vec<_>>())
            })
            .await?;
        let Some(meta) = meta else {
            return Err(HubError::Invalid(format!("session {id} is not a prompt helper")));
        };
        if let Some(parent) = meta.of.filter(|_| !usages.is_empty()) {
            let parent_id = parent.clone();
            let moved = self
                .inner
                .with_state(&parent, move |g| {
                    let header = session::add_side_usage(g, None, &usages);
                    let (totals, context) = (g.session.usage, g.context);
                    g.emit(Event::UsageUpdated { session_id: parent_id, totals, context });
                    g.upserted();
                    header
                })
                .await;
            match moved {
                Ok(Some(header)) => {
                    if let Err(e) = self.inner.store.update_message_header(&header).await {
                        tracing::warn!(session = %parent, "cannot store a prompt helper's spend: {e}");
                    }
                }
                Ok(None) => {}
                // The parent was deleted meanwhile: its spend went with it.
                Err(e) => tracing::debug!(session = %parent, "cannot move a prompt helper's spend: {e}"),
            }
        }
        self.delete_session(id).await
    }

    pub(crate) async fn dispatch_retry_turn(&self, id: &SessionId) -> HubResult<Reply<()>> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        self.inner.enqueue(id, ActorCmd::Retry).await
    }

    /// Summarizes older turns of the session into a structured checkpoint (`Session.meta["compaction"]`)
    /// while keeping recent messages verbatim. Unlocks sessions stuck in `error` state.
    pub async fn compact_session(&self, id: &SessionId, focus: Option<String>) -> HubResult<CompactSessionResult> {
        self.dispatch_compact_session(id, focus).await?.wait().await
    }

    pub(crate) async fn dispatch_compact_session(
        &self,
        id: &SessionId,
        focus: Option<String>,
    ) -> HubResult<Reply<CompactSessionResult>> {
        if self.inner.is_shutting_down() {
            return Err(HubError::ShuttingDown);
        }
        let focus = focus.map(|f| f.trim().to_owned()).filter(|f| !f.is_empty());
        self.inner.enqueue(id, |reply| ActorCmd::Compact { focus, reply }).await
    }

    /// Stops a background job for the user. A trusted client asked, so there is no permission
    /// prompt (the `job_kill` tool is the model's way, and that one asks). Waits up to 5 s for the
    /// process tree to be reaped; when it was, `job_exited` is emitted before this returns and
    /// the session is told (a note for the model's next request), since the job was the agent's.
    pub async fn kill_job(&self, id: &JobId) -> HubResult<Job> {
        let not_found = || HubError::NotFound(format!("background job {id} not found"));
        let Some(before) = self.inner.jobs.info(id) else {
            return Err(not_found());
        };
        if lock(&self.inner.deleted).contains(&before.session_id) {
            return Err(not_found());
        }
        let after = self.inner.jobs.kill(id).await.unwrap_or_else(|| before.clone());
        if before.exit.is_none()
            && let Some(exit) = &after.exit
        {
            // The job watcher announces it too; whoever comes second sends nothing.
            self.inner.announce_job_exited(id, &after.session_id, exit);
            let command: String = after.command.lines().next().unwrap_or("").chars().take(200).collect();
            let text = if command.is_empty() {
                format!("The user stopped background job {id}. Use job_output to read its final output.")
            } else {
                format!("The user stopped background job {id} (`{command}`). Use job_output to read its final output.")
            };
            if let Err(e) = self.inner.dispatch(&after.session_id, ActorCmd::Notify { text, origin: MessageOrigin::System, wake: false }).await {
                tracing::debug!(session = %after.session_id, "cannot deliver the job notice: {e}");
            }
        }
        Ok(crate::jobs::wire_job(&after))
    }

    /// Continues a turn interrupted by a daemon restart.
    pub(crate) async fn resume(&self, id: &SessionId, note: bool) -> HubResult<()> {
        self.inner.dispatch(id, ActorCmd::Resume { note }).await
    }

    pub(crate) fn check_model(&self, model: &ModelRef) -> HubResult<()> {
        if self.inner.providers().get(&model.provider).is_none() {
            return Err(HubError::UnknownModel(format!("{model} (provider `{}` is not configured)", model.provider)));
        }
        Ok(())
    }
}

fn wire_hit(h: codado_store::SearchHit) -> SearchHit {
    let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    SearchHit {
        session_id: h.session_id,
        title: h.title,
        snippet: h.snippet,
        highlights: h.highlights.into_iter().map(|(a, b)| [clamp(a), clamp(b)]).collect(),
        message_id: h.message_id,
        updated_at: h.updated_at,
    }
}

fn wire_usage(u: codado_store::UsageSummary) -> UsageSummary {
    use codado_core::protocol::{DayUsage, ProviderUsage};
    UsageSummary {
        total_usd: u.total_usd,
        by_provider: u
            .by_provider
            .into_iter()
            .map(|p| ProviderUsage {
                provider: p.provider,
                usd: p.usd,
                input_tokens: p.input_tokens,
                output_tokens: p.output_tokens,
                cache_read_tokens: p.cache_read_tokens,
            })
            .collect(),
        by_day: u.by_day.into_iter().map(|d| DayUsage { day: d.day, usd: d.usd }).collect(),
        sessions_finished: u.sessions_finished,
        sessions_failed: u.sessions_failed,
        estimated_usd: u.estimated_usd,
    }
}

/// The origin a message may claim when it arrives through the hub (and so from a client over the
/// wire): a user, another session, the orchestrator or the watchguard. `system` (codado's own
/// reminders), `assistant` and `subagent:<id>` (agents' reports) are reserved for the
/// daemon, and a free-form label must be plain: the model reads the origin as a `[from ...]` prefix
/// it trusts as coming from another agent.
fn checked_origin(origin: MessageOrigin) -> HubResult<MessageOrigin> {
    let plain = |s: &str| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    let prefix = session::SUBAGENT_ORIGIN_PREFIX;
    match origin {
        MessageOrigin::System | MessageOrigin::Assistant => {
            Err(HubError::Invalid("the message origin `system` or `assistant` is reserved for the daemon".into()))
        }
        MessageOrigin::Other(s) if s.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix)) => {
            Err(HubError::Invalid("the message origin `subagent:` is reserved for the daemon".into()))
        }
        MessageOrigin::Other(s) if !plain(&s) => Err(HubError::Invalid("the message origin is not a plain label".into())),
        MessageOrigin::Session(id) if !plain(id.as_str()) => Err(HubError::Invalid("the message origin names no valid session".into())),
        other => Ok(other),
    }
}

/// A `client_msg_id` is opaque to the daemon; it only has to be short and printable (it is
/// stored with the message and echoed to every client).
fn valid_client_msg_id(c: &str) -> bool {
    !c.is_empty() && c.len() <= 128 && c.bytes().all(|b| b.is_ascii_graphic())
}

fn clean_title(t: &str) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    match t.char_indices().nth(TITLE_MAX_CHARS) {
        Some((cut, _)) => t[..cut].to_owned(),
        None => t,
    }
}

/// Session working directories must be existing absolute local directories.
pub(crate) async fn validate_cwd(cwd: &str) -> HubResult<String> {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return Err(HubError::Invalid("cwd must not be empty".into()));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(HubError::Invalid(format!("cwd must be an absolute path, got {trimmed:?}")));
    }
    if codado_tools::is_network_path(path) {
        // Looking at it would already contact the remote machine, and every tool call would too.
        return Err(HubError::Invalid(format!("cwd must be a local directory, not a network or device path: {trimmed:?}")));
    }
    match tokio::fs::metadata(path).await {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(HubError::Invalid(format!("cwd is not a directory: {trimmed}"))),
        Err(e) => return Err(HubError::Invalid(format!("cwd {trimmed} is not accessible: {e}"))),
    }
    let normalized = codado_tools::resolve_path_as(Path::new(""), trimmed, false);
    Ok(normalized.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cwd_validation() {
        let dir = tempfile::tempdir().unwrap();
        let ok = validate_cwd(&dir.path().to_string_lossy()).await.unwrap();
        assert!(Path::new(&ok).is_dir());
        let with_dots = format!("{}{}.{}", dir.path().display(), std::path::MAIN_SEPARATOR, std::path::MAIN_SEPARATOR);
        assert_eq!(validate_cwd(&with_dots).await.unwrap(), ok);
        assert!(matches!(validate_cwd("").await, Err(HubError::Invalid(_))));
        assert!(matches!(validate_cwd("relative/dir").await, Err(HubError::Invalid(_))));
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(matches!(validate_cwd(&file.to_string_lossy()).await, Err(HubError::Invalid(m)) if m.contains("not a directory")));
        assert!(matches!(validate_cwd(&dir.path().join("missing").to_string_lossy()).await, Err(HubError::Invalid(_))));
    }

    #[test]
    fn tools_see_the_configured_git_trust_list() {
        let mut config = Config::default();
        config.git.trusted_dirs = vec!["C:\\work\\repo".into()];
        let dir = tempfile::tempdir().unwrap();
        let policy = build_policy(&config, dir.path(), dir.path());
        assert_eq!(policy.git.get().trusted_dirs, config.git.trusted_dirs, "the git tool reads [git] trusted_dirs from the policy");
        // Shared by every clone: a settings change reaches the sessions already running.
        let clone = policy.clone();
        policy.git.set(codado_core::config::GitConfig { trusted_dirs: vec!["D:\\other".into()] });
        assert_eq!(clone.git.get().trusted_dirs, vec!["D:\\other".to_owned()]);
    }

    #[test]
    fn clients_cannot_claim_the_daemons_own_origins() {
        use codado_core::SessionId;
        for ok in [
            MessageOrigin::User,
            MessageOrigin::Orchestrator,
            MessageOrigin::Watchguard,
            MessageOrigin::Session(SessionId::from("ses_01ABC")),
            MessageOrigin::Other("ci-bot_2".into()),
        ] {
            assert_eq!(checked_origin(ok.clone()).unwrap(), ok);
        }
        for reserved in [
            MessageOrigin::System,
            MessageOrigin::Assistant,
            MessageOrigin::Other("subagent:ses_01ABC".into()),
            MessageOrigin::Other("SubAgent:x".into()),
        ] {
            assert!(matches!(checked_origin(reserved), Err(HubError::Invalid(m)) if m.contains("reserved")));
        }
        // A free-form label is a plain word: the model reads it inside `[from ...]`.
        for odd in ["", "a b", "x]\n[from user", "<system-reminder>", &"x".repeat(65)] {
            assert!(checked_origin(MessageOrigin::Other(odd.to_owned())).is_err(), "{odd:?}");
        }
        assert!(checked_origin(MessageOrigin::Session(SessionId::from("ses x]"))).is_err());
    }

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(clean_title("  a \n b  "), "a b");
        assert_eq!(clean_title(&"x".repeat(500)).len(), TITLE_MAX_CHARS);
    }
}
