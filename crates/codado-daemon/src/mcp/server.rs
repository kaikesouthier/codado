//! One MCP server as the daemon runs it: its connection, its state, its log and its restarts.
//!
//! A [`Server`] is created stopped. The first session that needs it starts it
//! ([`Server::ensure_started`]); a runner task then connects, lists the tools, and watches the
//! connection. When the connection ends the runner reconnects with backoff (1 s doubling to 60 s,
//! the count reset after two minutes up) and gives up after [`MAX_FAILURES`] failures in a row:
//! the server stays `failed` until the user restarts it, which replaces the `Server` (see
//! `McpManager::restart`). Stopping (`stop`) closes the connection: stdin closed and the process
//! tree killed for stdio, `DELETE` for HTTP.

use super::{ServerKey, auth::TokenStore, lock};
use codado_core::mcp::{McpScope, McpServerConfig, McpServerState, McpServerStatus, McpToolHints, McpToolInfo, McpTransportKind};
use codado_core::now_ms;
use codado_mcp::names::{self, ExpandError};
use codado_mcp::transport::http::{HttpSpec, HttpTransport};
use codado_mcp::transport::legacy_sse::LegacySseTransport;
use codado_mcp::transport::stdio::{StdioSpec, StdioTransport};
use codado_mcp::client::Root;
use codado_mcp::types::{CallToolResult, Implementation, InitializeResult, Prompt, Resource, ResourceTemplate, ToolDef};
use codado_mcp::{ClientEvent, McpClient, McpError, Transport, TransportError};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// Failures in a row after which a server stays `failed` until the user restarts it.
pub(crate) const MAX_FAILURES: u32 = 5;
/// The longest wait between two attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A connection that lasted this long resets the failure count.
const STABLE_AFTER: Duration = Duration::from_secs(120);
/// Log lines kept per server (and at most [`LOG_BYTES`]).
const LOG_LINES: usize = 1_000;
const LOG_BYTES: usize = 64 * 1024;
/// Characters of a tool description or of the server's instructions kept for status views.
const STATUS_TEXT_CHARS: usize = 1_000;
pub(crate) const INSTRUCTIONS_CHARS: usize = 2_000;
/// How long listing the tools may take after a change notification.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// A change notification waits this long for others before the lists are read again...
const RELIST_DEBOUNCE: Duration = Duration::from_millis(250);
/// ...and the lists are read at most this often: a server announcing changes in a loop would
/// otherwise keep codado listing (and rebuilding every session's tools) as fast as it can.
const RELIST_INTERVAL: Duration = Duration::from_secs(2);
/// The largest input schema a tool may have (its JSON): a bigger one is left out, logged. Every
/// request carries the schemas, so one huge schema would crowd out the conversation.
pub(crate) const MAX_SCHEMA_BYTES: usize = 64 * 1024;

/// Folders a server is told about (`roots`): the latest ones it was used in. Far more than the
/// agents that can run at once, each of which may have a worktree: with fewer, their folders would
/// push each other out at every step, and each time the server would be told.
const MAX_ROOTS: usize = 512;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What the manager gives a server to resolve its configuration with.
/// Resolves `${VAR}`: `Ok(None)` when unset, `Err` when the server may not use it.
pub(crate) type Lookup = dyn Fn(&str) -> Result<Option<String>, ExpandError> + Send + Sync;

pub(crate) struct Env {
    /// `${VAR}`: `Ok(None)` when unset, `Err` when the server may not use it.
    pub lookup: Box<Lookup>,
    /// Variables no stdio server inherits from the daemon.
    pub env_remove: Vec<std::ffi::OsString>,
    /// OAuth tokens of remote servers (`None`: no token store, as for project servers).
    pub tokens: Option<Arc<TokenStore>>,
    /// Status changes go here (the manager publishes them).
    pub changed: mpsc::UnboundedSender<ServerKey>,
}

#[derive(Default)]
struct St {
    state: McpServerState,
    error: Option<String>,
    client: Option<McpClient>,
    /// The last tool list (kept while the server restarts, so requests keep their tools).
    tools: Arc<Vec<ToolDef>>,
    /// Bumped whenever `tools` changes.
    tools_gen: u64,
    lists: Arc<Lists>,
    /// The lists of this connection are still being read for the first time.
    lists_pending: bool,
    init: Option<InitializeResult>,
    pid: Option<u32>,
    started_at: Option<i64>,
    restarts: u32,
    running: bool,
    /// Expanded values that are secrets: masked in every text the server sends.
    secrets: Vec<String>,
    /// `WWW-Authenticate` of the last 401 (for signing in): where its metadata is, and the
    /// scope it asked for.
    resource_metadata: Option<String>,
    scope: Option<String>,
    /// The expanded address of a remote server, once resolved.
    url: Option<String>,
}

/// What a server offers a person besides tools.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Lists {
    pub prompts: Vec<Prompt>,
    pub resources: Vec<Resource>,
    pub templates: Vec<ResourceTemplate>,
}

pub(crate) struct Server {
    pub key: ServerKey,
    pub config: McpServerConfig,
    /// SHA-256 of the entry's canonical JSON: a changed entry is a new server.
    pub fingerprint: String,
    /// Unique per instance (a restart makes a new one).
    pub id: u64,
    env: Env,
    st: Mutex<St>,
    log: Mutex<VecDeque<String>>,
    /// Where it is used (`roots`). Locked before `st` when both are.
    roots: Arc<Mutex<Folders>>,
    /// Bumped on every state change; waiters watch it.
    version: watch::Sender<u64>,
    stop: CancellationToken,
}

impl Server {
    pub fn new(key: ServerKey, config: McpServerConfig, fingerprint: String, env: Env, restarts: u32) -> Arc<Self> {
        let state = if config.enabled { McpServerState::Stopped } else { McpServerState::Disabled };
        // A project's server is told its project, where it runs anyway, and nothing else.
        let roots = Folders { dirs: key.project.iter().cloned().collect(), changes: 0 };
        Arc::new(Self {
            key,
            config,
            fingerprint,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            env,
            st: Mutex::new(St { state, restarts, ..Default::default() }),
            log: Mutex::new(VecDeque::new()),
            roots: Arc::new(Mutex::new(roots)),
            version: watch::channel(0).0,
            stop: CancellationToken::new(),
        })
    }

    pub fn state(&self) -> McpServerState {
        lock(&self.st).state
    }

    /// The tool list and its generation (empty until the server was ready once).
    pub fn tools(&self) -> (Arc<Vec<ToolDef>>, u64) {
        let st = lock(&self.st);
        (st.tools.clone(), st.tools_gen)
    }

    /// The prompts and resources of the running server.
    pub fn lists(&self) -> Arc<Lists> {
        let st = lock(&self.st);
        if st.state == McpServerState::Ready { st.lists.clone() } else { Arc::default() }
    }

    /// Whether it runs, but not all its prompts and resources are known yet.
    pub fn lists_pending(&self) -> bool {
        let st = lock(&self.st);
        st.state == McpServerState::Ready && st.lists_pending
    }

    /// Whether the server suggests argument values.
    pub fn completes(&self) -> bool {
        lock(&self.st).init.as_ref().is_some_and(|i| i.capabilities.has_completions())
    }

    /// Whether the server is told the folders it is used in: a program on this computer that is a
    /// project's, or has `roots = true`. To a remote server they would say only how this computer
    /// is laid out.
    fn offers_roots(&self) -> bool {
        self.config.roots.unwrap_or(self.key.project.is_some()) && self.config.transport_kind() == McpTransportKind::Stdio
    }

    /// The server is used in `cwd` (by a turn, or for a prompt or resource a person asked for, not
    /// for a list they look at): one of its `roots` from now on. A project's server keeps to its
    /// project.
    pub fn add_root(&self, cwd: &Path) {
        if !self.offers_roots() || self.key.project.is_some() {
            return;
        }
        let client = {
            let mut roots = lock(&self.roots);
            if !roots.add(cwd) {
                return;
            }
            // None while it starts: `serve` tells it then.
            lock(&self.st).client.clone()
        };
        if let Some(client) = client {
            tokio::spawn(async move {
                let _ = client.roots_changed().await;
            });
        }
    }

    pub fn instructions(&self) -> Option<String> {
        lock(&self.st).init.as_ref().and_then(|i| i.instructions.clone()).filter(|s| !s.trim().is_empty())
    }

    pub fn secrets(&self) -> Vec<String> {
        lock(&self.st).secrets.clone()
    }

    pub fn resource_metadata(&self) -> Option<String> {
        lock(&self.st).resource_metadata.clone()
    }

    /// The scope the server's last 401 asked for (RFC 6750 `scope`), for signing in.
    pub fn challenge_scope(&self) -> Option<String> {
        lock(&self.st).scope.clone()
    }

    /// A remote server's address (expanded once it was resolved); `None` for stdio servers.
    pub fn remote_url(&self) -> Option<String> {
        if !matches!(self.config.transport_kind(), McpTransportKind::Http | McpTransportKind::Sse) {
            return None;
        }
        lock(&self.st).url.clone().or_else(|| self.config.url.clone())
    }

    /// The OAuth tokens codado holds for this server: a server that echoes its bearer token (or
    /// one a refresh got) never puts it in a transcript.
    fn token_secrets(&self) -> Vec<String> {
        self.env.tokens.as_ref().map(|t| t.values_of(&self.key.token_id())).unwrap_or_default()
    }

    /// Masks the server's secret values (and its OAuth tokens) in `text`.
    pub fn mask(&self, text: &str) -> String {
        let mut secrets = self.token_secrets();
        secrets.extend(lock(&self.st).secrets.iter().cloned());
        mask(text, &clean_secrets(secrets))
    }

    /// The server's log, oldest first.
    pub fn log_lines(&self) -> Vec<String> {
        lock(&self.log).iter().cloned().collect()
    }

    /// Starts the server unless it runs, is disabled, or gave up (only a restart retries then).
    pub fn ensure_started(self: &Arc<Self>) {
        {
            let mut st = lock(&self.st);
            if st.running || st.state != McpServerState::Stopped || self.stop.is_cancelled() {
                return;
            }
            st.running = true;
            st.state = McpServerState::Starting;
            st.error = None;
        }
        self.bump();
        let me = self.clone();
        tokio::spawn(async move { me.run().await });
    }

    /// Waits while the server is starting, at most `limit` or until `cancel` fires.
    pub async fn wait_started(&self, limit: Duration, cancel: &CancellationToken) {
        let mut rx = self.version.subscribe();
        let deadline = codado_mcp::client::deadline_after(limit);
        while self.state() == McpServerState::Starting {
            tokio::select! {
                r = rx.changed() => if r.is_err() { return },
                _ = tokio::time::sleep_until(deadline) => return,
                _ = cancel.cancelled() => return,
            }
        }
    }

    /// Closes the connection for good (the runner ends).
    pub async fn stop(&self) {
        self.stop.cancel();
        let client = lock(&self.st).client.take();
        if let Some(c) = client {
            c.close().await;
        }
    }

    fn bump(&self) {
        self.version.send_modify(|v| *v += 1);
        let _ = self.env.changed.send(self.key.clone());
    }

    fn set(&self, f: impl FnOnce(&mut St)) {
        f(&mut lock(&self.st));
        self.bump();
    }

    fn push_log(&self, line: &str) {
        let line = self.mask(line);
        let mut log = lock(&self.log);
        log.push_back(line);
        let mut bytes: usize = log.iter().map(String::len).sum();
        while log.len() > LOG_LINES || (bytes > LOG_BYTES && log.len() > 1) {
            if let Some(l) = log.pop_front() {
                bytes -= l.len();
            }
        }
    }

    async fn run(self: Arc<Self>) {
        let mut failures = 0u32;
        loop {
            if self.stop.is_cancelled() {
                break;
            }
            self.set(|st| st.state = McpServerState::Starting);
            match self.connect().await {
                Ok((client, events, told)) => {
                    let up = Instant::now();
                    let why = self.serve(client, events, told).await;
                    let Some(why) = why else { break };
                    if up.elapsed() >= STABLE_AFTER {
                        failures = 0;
                    }
                    failures += 1;
                    self.push_log(&format!("[codado] the connection ended: {why}"));
                    self.set(|st| {
                        st.client = None;
                        st.pid = None;
                        st.restarts += 1;
                        st.error = Some(why);
                    });
                }
                Err(Failure::NeedsAuth) => {
                    self.set(|st| {
                        st.state = McpServerState::NeedsAuth;
                        st.error = Some("The server needs you to sign in.".to_owned());
                        st.tools = Arc::new(Vec::new());
                        st.tools_gen += 1;
                    });
                    break;
                }
                Err(Failure::Config(why)) => {
                    // Nothing a retry would change: the configuration is wrong.
                    self.push_log(&format!("[codado] {why}"));
                    self.set(|st| {
                        st.state = McpServerState::Failed;
                        st.error = Some(why);
                    });
                    break;
                }
                Err(Failure::Start(why)) => {
                    failures += 1;
                    self.push_log(&format!("[codado] could not start: {why}"));
                    self.set(|st| st.error = Some(why));
                }
            }
            if self.stop.is_cancelled() {
                break;
            }
            if failures >= MAX_FAILURES {
                self.set(|st| {
                    st.state = McpServerState::Failed;
                    let why = st.error.take().unwrap_or_default();
                    st.error = Some(format!("{why} (gave up after {MAX_FAILURES} attempts in a row; restart it to try again)"));
                    st.tools = Arc::new(Vec::new());
                    st.tools_gen += 1;
                });
                break;
            }
            let backoff = Duration::from_secs(1u64 << (failures - 1).min(6)).min(MAX_BACKOFF);
            self.set(|st| {
                st.state = McpServerState::Failed;
                if let Some(e) = &mut st.error {
                    e.push_str(&format!(" (retrying in {} s)", backoff.as_secs()));
                }
            });
            tokio::select! {
                _ = self.stop.cancelled() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
        }
        self.set(|st| {
            st.running = false;
            st.client = None;
            st.pid = None;
            if self.stop.is_cancelled() && matches!(st.state, McpServerState::Ready | McpServerState::Starting) {
                st.state = McpServerState::Stopped;
            }
        });
    }

    /// Runs a connected server until its connection ends (`Some(why)`) or it is stopped (`None`).
    /// `told`: the changes of its `roots` from before it connected.
    async fn serve(&self, client: McpClient, mut events: mpsc::UnboundedReceiver<ClientEvent>, told: u64) -> Option<String> {
        if let Err(e) = self.refresh_tools(&client).await {
            client.close().await;
            return Some(format!("listing its tools failed: {}", self.mask(&e.to_string())));
        }
        let init = client.init().clone();
        let moved = {
            // A folder added from here on is announced by `add_root`, one added before by us.
            let roots = lock(&self.roots);
            self.set(|st| {
                st.state = McpServerState::Ready;
                st.error = None;
                st.pid = client.pid();
                st.started_at = Some(now_ms());
                st.init = Some(init);
                st.client = Some(client.clone());
                st.lists_pending = true;
            });
            roots.changes != told
        };
        if moved {
            let _ = client.roots_changed().await;
        }
        // What a person may ask for is read while the tools are in use already: a server that is
        // slow to list its resources, or never does, holds up nothing.
        let mut reading: Option<futures::future::BoxFuture<'_, ()>> = Some(Box::pin(self.refresh_context(&client)));
        // Change notifications are gathered: the lists are read again once the burst is over, and
        // at most every RELIST_INTERVAL.
        let mut last_list = tokio::time::Instant::now();
        let (mut relist, mut recount): (Option<tokio::time::Instant>, Option<tokio::time::Instant>) = (None, None);
        let when = |last: tokio::time::Instant| (tokio::time::Instant::now() + RELIST_DEBOUNCE).max(last + RELIST_INTERVAL);
        let wait = |at: Option<tokio::time::Instant>| async move {
            match at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        loop {
            let busy = reading.is_some();
            let ev = tokio::select! {
                _ = self.stop.cancelled() => {
                    client.close().await;
                    return None;
                }
                () = wait(relist) => {
                    relist = None;
                    last_list = tokio::time::Instant::now();
                    if let Err(e) = self.refresh_tools(&client).await {
                        self.push_log(&format!("[codado] listing the tools again failed: {e}"));
                    }
                    continue;
                }
                () = async {
                    match reading.as_mut() {
                        Some(r) => r.await,
                        None => std::future::pending().await,
                    }
                } => {
                    reading = None;
                    continue;
                }
                () = wait(recount), if !busy => {
                    recount = None;
                    last_list = tokio::time::Instant::now();
                    reading = Some(Box::pin(self.refresh_context(&client)));
                    continue;
                }
                ev = events.recv() => ev,
            };
            match ev {
                Some(ClientEvent::ToolsChanged) => {
                    relist = relist.or_else(|| Some(when(last_list)));
                }
                Some(ClientEvent::ResourcesChanged | ClientEvent::PromptsChanged) => {
                    recount = recount.or_else(|| Some(when(last_list)));
                }
                Some(ClientEvent::Log(line)) => self.push_log(&line),
                Some(ClientEvent::Closed(why)) => return Some(self.mask(&why)),
                None => return Some("the connection ended".to_owned()),
            }
        }
    }

    async fn refresh_tools(&self, client: &McpClient) -> Result<(), McpError> {
        let mut tools = if client.init().capabilities.has_tools() { client.list_tools(LIST_TIMEOUT).await? } else { Vec::new() };
        tools.retain(|t| {
            let size = serde_json::to_string(&t.input_schema).map_or(0, |s| s.len());
            if size > MAX_SCHEMA_BYTES {
                self.push_log(&format!(
                    "[codado] left out the tool `{}`: its input schema is {} KiB (at most {} KiB)",
                    codado_mcp::transport::log_line(&cut(&t.name, 100)),
                    size / 1024,
                    MAX_SCHEMA_BYTES / 1024
                ));
            }
            size <= MAX_SCHEMA_BYTES
        });
        self.set(|st| {
            if *st.tools != tools {
                st.tools = Arc::new(tools);
                st.tools_gen += 1;
            }
        });
        Ok(())
    }

    /// Reads the prompts, resources and templates (again), each in at most [`LIST_TIMEOUT`]. One is
    /// shown as soon as it is there; one that cannot be read stays as it was.
    async fn refresh_context(&self, client: &McpClient) {
        let caps = &client.init().capabilities;
        let (has_prompts, has_resources) = (caps.has_prompts(), caps.has_resources());
        let kept = |what: &str, e: McpError| self.push_log(&format!("[codado] listing its {what} failed: {e}"));
        tokio::join!(
            async {
                match if has_prompts { client.list_prompts(LIST_TIMEOUT).await } else { Ok(Vec::new()) } {
                    Ok(v) => self.set(|st| Arc::make_mut(&mut st.lists).prompts = v),
                    Err(e) => kept("prompts", e),
                }
            },
            async {
                match if has_resources { client.list_resources(LIST_TIMEOUT).await } else { Ok(Vec::new()) } {
                    Ok(v) => self.set(|st| Arc::make_mut(&mut st.lists).resources = v),
                    Err(e) => kept("resources", e),
                }
            },
            async {
                match if has_resources { client.list_resource_templates(LIST_TIMEOUT).await } else { Ok(Vec::new()) } {
                    Ok(v) => self.set(|st| Arc::make_mut(&mut st.lists).templates = v),
                    // Many servers with resources have no templates, and say so this way.
                    Err(McpError::Rpc(_)) => self.set(|st| Arc::make_mut(&mut st.lists).templates = Vec::new()),
                    Err(e) => kept("resource templates", e),
                }
            },
        );
        self.set(|st| st.lists_pending = false);
    }

    /// The connection, its events, and how often its `roots` had changed before it.
    async fn connect(&self) -> Result<(McpClient, mpsc::UnboundedReceiver<ClientEvent>, u64), Failure> {
        let resolved = self.resolve().map_err(Failure::Config)?;
        {
            let mut st = lock(&self.st);
            st.secrets = resolved.secrets.clone();
            if let Spec::Http { url, .. } = &resolved.spec {
                st.url = Some(url.clone());
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let transport: Arc<dyn Transport> = match resolved.spec {
            Spec::Stdio(spec) => {
                self.push_log(&format!("[codado] starting {} in {}", spec.program, spec.cwd.display()));
                Arc::new(StdioTransport::spawn(&spec, tx).map_err(|e| Failure::Start(self.mask(&e.to_string())))?)
            }
            Spec::Http { url, headers, kind } => {
                let auth = self.env.tokens.as_ref().map(|t| t.auth_for(&self.key.token_id(), &url));
                let spec = HttpSpec::new(&url, &headers, auth).map_err(|e| Failure::Config(self.mask(&e.to_string())))?;
                if kind == McpTransportKind::Sse {
                    match LegacySseTransport::connect(spec, tx).await {
                        Ok(t) => Arc::new(t),
                        Err(e) => return Err(self.transport_failure(e)),
                    }
                } else {
                    Arc::new(HttpTransport::new(spec, tx))
                }
            }
        };
        let info = Implementation { name: "codado".into(), version: env!("CARGO_PKG_VERSION").into(), title: Some("codado".into()) };
        let timeout = self.config.startup_timeout();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let told = lock(&self.roots).changes;
        let roots = self.offers_roots().then(|| {
            let roots = self.roots.clone();
            Arc::new(move || root_list(&lock(&roots).dirs)) as codado_mcp::client::Roots
        });
        match McpClient::start_with_roots(transport, rx, info, timeout, out_tx, roots).await {
            Ok(client) => Ok((client, out_rx, told)),
            Err(McpError::Transport(e)) => Err(self.transport_failure(e)),
            Err(e) => Err(Failure::Start(self.mask(&e.to_string()))),
        }
    }

    fn transport_failure(&self, e: TransportError) -> Failure {
        match e {
            TransportError::Unauthorized { resource_metadata, scope } => {
                let mut st = lock(&self.st);
                st.resource_metadata = resource_metadata;
                st.scope = scope;
                Failure::NeedsAuth
            }
            other => Failure::Start(self.mask(&other.to_string())),
        }
    }

    /// The configuration with `${VAR}` expanded, and the values that must never be shown.
    fn resolve(&self) -> Result<Resolved, String> {
        let cfg = &self.config;
        // An entry with both a command and an address (or neither) is not started: which one
        // would run is not what the user was shown.
        if let Some(why) = cfg.shape_problem() {
            return Err(why.to_owned());
        }
        let mut secrets: Vec<String> = Vec::new();
        let expand = |what: &str, text: &str, secrets: &mut Vec<String>, secret: bool| -> Result<String, String> {
            let used = names::referenced_vars(text);
            let out = names::expand(text, &*self.env.lookup).map_err(|e| format!("{what}: {e}"))?;
            if secret {
                secrets.push(out.clone());
            }
            for var in used {
                if let Ok(Some(v)) = (self.env.lookup)(&var) {
                    secrets.push(v);
                }
            }
            Ok(out)
        };
        match cfg.transport_kind() {
            McpTransportKind::Stdio => {
                let Some(command) = cfg.command.as_deref().map(str::trim).filter(|c| !c.is_empty()) else {
                    return Err("the server has no `command`".to_owned());
                };
                let program = expand("command", command, &mut secrets, false)?;
                let args = cfg.args.iter().map(|a| expand("args", a, &mut secrets, false)).collect::<Result<Vec<_>, _>>()?;
                let mut env = Vec::new();
                for (k, v) in &cfg.env {
                    let secret = super::secret_name(k);
                    env.push((k.clone(), expand(&format!("env.{k}"), v, &mut secrets, secret)?));
                }
                let base = self.key.project.clone().or_else(codado_tools::access::home_dir).unwrap_or_else(|| PathBuf::from("."));
                let cwd = match cfg.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                    Some(c) => {
                        let c = expand("cwd", c, &mut secrets, false)?;
                        let p = match c.strip_prefix('~') {
                            Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => codado_tools::access::home_dir()
                                .map(|h| h.join(rest.trim_start_matches(['/', '\\'])))
                                .unwrap_or_else(|| PathBuf::from(&c)),
                            _ => PathBuf::from(&c),
                        };
                        if p.is_absolute() { p } else { base.join(p) }
                    }
                    None => base,
                };
                // A project server runs in its project: `${VAR}` in its `cwd` cannot move it out.
                if let Some(dir) = &self.key.project
                    && !super::project::cwd_inside(dir, &cwd.display().to_string())
                {
                    return Err(format!("its `cwd` ({}) is outside the project directory", cwd.display()));
                }
                Ok(Resolved {
                    spec: Spec::Stdio(StdioSpec { program, args, env, env_remove: self.env.env_remove.clone(), cwd }),
                    secrets: clean_secrets(secrets),
                })
            }
            kind @ (McpTransportKind::Http | McpTransportKind::Sse) => {
                let Some(url) = cfg.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
                    return Err("the server has no `url`".to_owned());
                };
                let url = expand("url", url, &mut secrets, false)?;
                let mut headers = Vec::new();
                for (k, v) in &cfg.headers {
                    headers.push((k.clone(), expand(&format!("headers.{k}"), v, &mut secrets, true)?));
                }
                Ok(Resolved { spec: Spec::Http { url, headers, kind }, secrets: clean_secrets(secrets) })
            }
            McpTransportKind::Unknown => Err("the server's `transport` is not one codado knows (stdio, http or sse)".to_owned()),
        }
    }

    /// The connection, for something a person asked for: waits while the server starts. `Err` says
    /// in plain words why there is none.
    pub async fn connection(&self, limit: Duration) -> Result<McpClient, String> {
        self.wait_started(limit, &CancellationToken::new()).await;
        let st = lock(&self.st);
        match (&st.client, st.state) {
            (Some(c), McpServerState::Ready) => Ok(c.clone()),
            (_, McpServerState::NeedsAuth) => Err(format!("{} needs you to sign in (Settings › MCP).", self.key.name)),
            (_, state) => {
                let why = st.error.as_deref().map(|e| format!(": {e}")).unwrap_or_default();
                let secrets = clean_secrets(st.secrets.clone());
                Err(mask(&format!("{} is not running ({}){why}", self.key.name, state_word(state)), &secrets))
            }
        }
    }

    /// What went wrong with a person's request, in plain words and with secrets masked.
    pub fn plain_error(&self, e: &McpError) -> String {
        let why = match e {
            McpError::Rpc(e) => codado_mcp::transport::log_line(&e.message),
            McpError::Timeout(t) => format!("no answer within {} s", t.as_secs()),
            McpError::Transport(TransportError::Unauthorized { .. }) => "it needs you to sign in again (Settings › MCP)".to_owned(),
            e => e.to_string(),
        };
        self.mask(&why)
    }

    /// Calls a tool. `Err` is the text of an error result (secrets masked).
    pub async fn call(&self, tool: &str, arguments: serde_json::Value, cancel: &CancellationToken) -> Result<CallToolResult, CallError> {
        let startup = self.config.startup_timeout();
        if self.state() == McpServerState::Starting {
            self.wait_started(startup, cancel).await;
        }
        let client = {
            let st = lock(&self.st);
            match (&st.client, st.state) {
                (Some(c), McpServerState::Ready) => c.clone(),
                (_, state) => {
                    let why = st.error.clone().map(|e| format!(": {e}")).unwrap_or_default();
                    return Err(CallError::Failed(format!(
                        "Error: the MCP server `{}` is not connected ({}){why}. Do not retry right away; tell the user if it keeps failing.",
                        self.key.name,
                        state_word(state)
                    )));
                }
            }
        };
        let timeout = self.config.tool_timeout();
        match client.call_tool(tool, arguments, timeout, cancel).await {
            Ok(r) => Ok(r),
            Err(McpError::Cancelled) => Err(CallError::Cancelled),
            Err(McpError::Timeout(t)) => Err(CallError::Failed(format!(
                "Error: the MCP server `{}` did not answer within {} s (its tool_timeout_secs); the call was cancelled.",
                self.key.name,
                t.as_secs()
            ))),
            Err(McpError::Rpc(e)) => Err(CallError::Failed(self.mask(&format!(
                "Error: the MCP server `{}` refused the call ({}): {}",
                self.key.name,
                e.code,
                codado_mcp::transport::log_line(&e.message)
            )))),
            Err(McpError::Transport(TransportError::Unauthorized { resource_metadata, scope })) => {
                {
                    let mut st = lock(&self.st);
                    st.resource_metadata = resource_metadata;
                    st.scope = scope;
                }
                Err(CallError::Failed(format!(
                    "Error: the MCP server `{}` wants you to sign in again. Ask the user to sign in under Settings › MCP.",
                    self.key.name
                )))
            }
            Err(e) => Err(CallError::Failed(self.mask(&format!("Error: the call to the MCP server `{}` failed: {e}", self.key.name)))),
        }
    }

    /// The server as clients see it.
    pub fn status(&self, signed_in: Option<bool>, view: codado_core::mcp::McpServerView) -> McpServerStatus {
        let tokens = self.token_secrets();
        let st = lock(&self.st);
        let secrets = clean_secrets(st.secrets.iter().cloned().chain(tokens).collect());
        let init = st.init.as_ref();
        let tools = st
            .tools
            .iter()
            .map(|t| McpToolInfo {
                name: t.name.clone(),
                qualified: names::qualify(&self.key.name, &t.name),
                title: t.display_title().map(|s| cut(s, 200)),
                description: cut(t.description.as_deref().unwrap_or_default(), STATUS_TEXT_CHARS),
                read_only: matches_any(&self.config.read_only_tools, &t.name),
                disabled: matches_any(&self.config.disabled_tools, &t.name),
                hints: t
                    .annotations
                    .as_ref()
                    .map(|a| McpToolHints {
                        read_only: a.read_only_hint,
                        destructive: a.destructive_hint,
                        idempotent: a.idempotent_hint,
                        open_world: a.open_world_hint,
                    })
                    .unwrap_or_default(),
            })
            .collect();
        McpServerStatus {
            name: self.key.name.clone(),
            scope: if self.key.project.is_some() { McpScope::Project } else { McpScope::User },
            project: self.key.project.as_ref().map(|p| p.display().to_string()),
            state: st.state,
            error: st.error.as_deref().map(|e| mask(e, &secrets)),
            config: view,
            tools,
            resources: u32::try_from(st.lists.resources.len()).unwrap_or(u32::MAX),
            prompts: u32::try_from(st.lists.prompts.len()).unwrap_or(u32::MAX),
            server_name: init.map(|i| cut(&i.server_info.name, 200)).filter(|s| !s.is_empty()),
            server_version: init.map(|i| cut(&i.server_info.version, 100)).filter(|s| !s.is_empty()),
            protocol_version: init.map(|i| i.protocol_version.clone()),
            instructions: init.and_then(|i| i.instructions.as_deref()).map(|s| mask(&cut(s, INSTRUCTIONS_CHARS), &secrets)),
            pid: st.pid,
            started_at: st.started_at,
            restarts: st.restarts,
            signed_in,
            fingerprint: self.key.project.is_some().then(|| self.fingerprint.clone()),
        }
    }

    /// Records a failure that is not the connection's (a sign-in that did not finish).
    pub fn note_failure(&self, why: &str) {
        self.push_log(&format!("[codado] {why}"));
        self.set(|st| st.error = Some(why.to_owned()));
    }
}

/// The folders a server is used in, latest last.
#[derive(Default)]
struct Folders {
    dirs: VecDeque<PathBuf>,
    /// Bumped when a folder is added.
    changes: u64,
}

impl Folders {
    /// Notes that the server is used in `dir`; `false` when it was known (only its place among the
    /// latest changes). When there are too many, the ones that are gone make room first.
    fn add(&mut self, dir: &Path) -> bool {
        if let Some(i) = self.dirs.iter().position(|d| d == dir) {
            let d = self.dirs.remove(i);
            self.dirs.extend(d);
            return false;
        }
        if self.dirs.len() >= MAX_ROOTS {
            self.dirs.retain(|d| d.is_dir());
        }
        while self.dirs.len() >= MAX_ROOTS {
            self.dirs.pop_front();
        }
        self.dirs.push_back(dir.to_path_buf());
        self.changes += 1;
        true
    }
}

/// The `roots/list` answer: the folders that still exist, latest first.
fn root_list(dirs: &VecDeque<PathBuf>) -> Vec<Root> {
    dirs.iter()
        .rev()
        .filter(|d| d.is_dir())
        .filter_map(|d| {
            let uri = url::Url::from_file_path(d).ok()?.to_string();
            let name = d.file_name().map_or_else(|| d.display().to_string(), |n| n.to_string_lossy().into_owned());
            Some(Root { uri, name })
        })
        .collect()
}

pub(crate) enum CallError {
    Cancelled,
    Failed(String),
}

enum Failure {
    /// The configuration cannot work (a variable is unset, no command...): no retry.
    Config(String),
    NeedsAuth,
    Start(String),
}

enum Spec {
    Stdio(StdioSpec),
    Http { url: String, headers: Vec<(String, String)>, kind: McpTransportKind },
}

struct Resolved {
    spec: Spec,
    secrets: Vec<String>,
}

/// Values too short to mask without garbling unrelated text are left out.
fn clean_secrets(mut v: Vec<String>) -> Vec<String> {
    v.retain(|s| s.trim().chars().count() >= 6);
    v.sort_by_key(|s| std::cmp::Reverse(s.len()));
    v.dedup();
    v
}

/// `text` with every secret replaced by `[redacted]`.
pub(crate) fn mask(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for s in secrets {
        if !s.is_empty() && out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "[redacted]");
        }
    }
    out
}

pub(crate) fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// `name` matches one of `patterns` (`*` matches any run of characters).
pub(crate) fn matches_any(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|p| glob_match(p.trim(), name))
}

fn glob_match(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else { return false };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else { return false };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

pub(crate) fn state_word(state: McpServerState) -> &'static str {
    match state {
        McpServerState::Stopped => "stopped",
        McpServerState::Starting => "starting",
        McpServerState::Ready => "ready",
        McpServerState::Failed => "failed",
        McpServerState::Disabled => "disabled",
        McpServerState::Pending => "waiting for approval",
        McpServerState::Denied => "denied",
        McpServerState::Shadowed => "shadowed",
        McpServerState::NeedsAuth => "needs sign-in",
        McpServerState::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folders_of_many_agents_do_not_push_each_other_out() {
        let root = tempfile::tempdir().unwrap();
        let live: Vec<PathBuf> = (0..200).map(|i| root.path().join(format!("live{i}"))).collect();
        live.iter().for_each(|d| std::fs::create_dir(d).unwrap());
        let mut f = Folders::default();
        // Twice around: the second time every folder is known, so the server is told nothing.
        assert!(live.iter().all(|d| f.add(d)));
        assert!(!live.iter().any(|d| f.add(d)));
        assert_eq!(f.changes, 200);
        // Worktrees that are gone make room before a folder that is still there.
        (0..MAX_ROOTS * 2).for_each(|i| assert!(f.add(&root.path().join(format!("gone{i}")))));
        assert!(live.iter().all(|d| f.dirs.contains(d)) && f.dirs.len() <= MAX_ROOTS);
        assert_eq!(root_list(&f.dirs).len(), 200);
    }

    #[test]
    fn tool_patterns_match_like_globs() {
        let p = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(matches_any(&p(&["get_*"]), "get_issue"));
        assert!(!matches_any(&p(&["get_*"]), "create_issue"));
        assert!(matches_any(&p(&["*_issue"]), "create_issue"));
        assert!(matches_any(&p(&["list"]), "list"));
        assert!(!matches_any(&p(&["list"]), "listing"));
        assert!(matches_any(&p(&["*"]), "anything"));
        assert!(matches_any(&p(&["a*b*c"]), "axxbyyc"));
        assert!(!matches_any(&p(&["a*b*c"]), "axxcyyb"));
    }

    #[test]
    fn secrets_are_masked_longest_first_and_short_values_are_left_alone() {
        let s = clean_secrets(vec!["abc".into(), "token-123456".into(), "token-123456-long".into()]);
        assert_eq!(s, ["token-123456-long", "token-123456"]);
        assert_eq!(mask("use token-123456-long and token-123456", &s), "use [redacted] and [redacted]");
    }
}
