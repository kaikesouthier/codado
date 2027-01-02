//! MCP servers in the daemon (see `docs/MCP_PLAN.md`).
//!
//! [`McpManager`] knows every server: the user's (`[mcp.servers]` in `config.toml`) and those of
//! the projects sessions run in (`.mcp.json`, each one approved by the user first). Servers are
//! shared by every session that sees them and start the first time one needs them. Each step of
//! a turn asks the manager for the session's tool set ([`McpManager::session_profile`]): the
//! built-in profile plus the servers' tools, or `mcp_search` when they would take too much of the
//! context window. The profiles are cached, so the request stays byte-identical (and the
//! provider's prefix cache warm) until a server's tools change.
//!
//! - `server`: one server's connection, state, log and restarts;
//! - `tool`: the tools the model sees, and how results are rendered;
//! - `project`: `.mcp.json` and the user's trust decisions;
//! - `auth`: OAuth tokens and sign-in;
//! - `context`: what a person puts into a message (prompts, resources);
//! - `commands`: what Settings › MCP and the TUI call (`list_mcp_servers`...).

mod auth;
mod commands;
mod context;
pub(crate) mod project;
pub(crate) mod server;
pub(crate) mod tool;

use crate::agents::ToolProfile;
use crate::events::EventBus;
use codado_core::config::Config;
use codado_core::mcp::{
    MCP_META_KEY, McpScope, McpServerConfig, McpServerState, McpServerStatus, McpServerView, McpSessionMeta, McpTransportKind, McpValueView,
    ToolSearchMode,
};
use codado_core::protocol::Event;
use codado_mcp::names::ExpandError;
use server::Server;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub(crate) use tool::SEARCH_TOOL;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The longest a request waits for servers that are still starting.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// Profiles kept in the cache before it is cleared.
const PROFILE_CACHE: usize = 128;

/// Which server: a user server (`project: None`) or one of a project's `.mcp.json`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ServerKey {
    pub project: Option<PathBuf>,
    pub name: String,
}

impl ServerKey {
    pub fn user(name: &str) -> Self {
        Self { project: None, name: name.to_owned() }
    }

    /// The name of the server's token file.
    pub fn token_id(&self) -> String {
        match &self.project {
            None => format!("user-{}", self.name),
            Some(p) => format!("project-{}-{}", &hex::encode(Sha256::digest(p.display().to_string().as_bytes()))[..12], self.name),
        }
    }
}

/// Which MCP tools a profile gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Access {
    None,
    /// Only the tools the user marked read-only (`explore` agents).
    ReadOnly,
    All,
}

/// SHA-256 (hex) of a user server's entry.
fn config_fingerprint(cfg: &McpServerConfig) -> String {
    project::fingerprint(&serde_json::to_value(cfg).unwrap_or(Value::Null))
}

/// Whether an `env` or header name holds a credential. The shell's rule wants the suffix after a
/// `_` (`GITHUB_TOKEN`), so a bare `TOKEN`, `API_KEY`, `PASSWORD` or an `api-key` header would
/// pass as plain text: here the name itself may be the suffix.
pub(crate) fn secret_name(name: &str) -> bool {
    let name = name.replace('-', "_");
    codado_tools::childenv::looks_like_secret(&name) || codado_tools::childenv::looks_like_secret(&format!("_{name}"))
}

/// A user server's address as clients see it: without credentials, query or fragment (an API key
/// in `?key=` is still a key).
pub(crate) fn shown_url(url: &str) -> String {
    if url.contains(['?', '#', '@']) { codado_provider::redact_url(url) } else { url.to_owned() }
}

/// Every `${VAR}` an entry names (command, arguments, working directory, env, address,
/// headers), sorted: what a server is given from the user's environment.
fn variables_of(cfg: &McpServerConfig) -> Vec<String> {
    let texts = cfg.command.iter().chain(&cfg.args).chain(cfg.cwd.iter()).chain(cfg.env.values()).chain(cfg.url.iter()).chain(cfg.headers.values());
    let set: BTreeSet<String> = texts.flat_map(|t| codado_mcp::names::referenced_vars(t)).collect();
    set.into_iter().collect()
}

/// The tools built for one server instance, tools generation and access.
type ToolSet = Arc<Vec<Arc<tool::McpTool>>>;

pub(crate) struct McpManager {
    me: Weak<McpManager>,
    bus: EventBus,
    config: RwLock<Arc<Config>>,
    servers: Mutex<BTreeMap<ServerKey, Arc<Server>>>,
    files: project::Files,
    trust: project::Trust,
    tokens: Arc<auth::TokenStore>,
    /// `CODADO_MCP_*` values set (or removed) in Settings while the daemon runs: never put in
    /// the process environment.
    overrides: Mutex<HashMap<String, Option<String>>>,
    profiles: Mutex<HashMap<u64, Arc<ToolProfile>>>,
    /// Built tools per (server instance, tools generation, access).
    tools: Mutex<HashMap<(u64, u64, Access), ToolSet>>,
    changed: mpsc::UnboundedSender<ServerKey>,
    shutting_down: AtomicBool,
    /// Sign-ins waiting for the browser, by token id.
    sign_ins: Mutex<HashMap<String, CancellationToken>>,
}

impl McpManager {
    pub fn new(data_dir: &Path, bus: EventBus, config: Arc<Config>) -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mgr = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            bus,
            config: RwLock::new(config),
            servers: Mutex::new(BTreeMap::new()),
            files: project::Files::default(),
            trust: project::Trust::new(data_dir.join("mcp").join("trust.json")),
            tokens: auth::TokenStore::new(data_dir.join("mcp").join("oauth")),
            overrides: Mutex::new(HashMap::new()),
            profiles: Mutex::new(HashMap::new()),
            tools: Mutex::new(HashMap::new()),
            changed: tx,
            shutting_down: AtomicBool::new(false),
            sign_ins: Mutex::new(HashMap::new()),
        });
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(publish(Arc::downgrade(&mgr), rx));
        }
        mgr
    }

    fn config(&self) -> Arc<Config> {
        self.config.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// A new configuration: user servers whose entry changed (or went away) are closed; they
    /// start again, with the new entry, when a session needs them.
    pub fn set_config(&self, config: &Config) {
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(config.clone());
        let mut gone = Vec::new();
        {
            let mut servers = lock(&self.servers);
            servers.retain(|key, s| {
                // A project server's entry comes from its file, but a user server of the same name
                // may now shadow it.
                let keep = match &key.project {
                    None => config.mcp.servers.get(&key.name).is_some_and(|c| config_fingerprint(c) == s.fingerprint),
                    Some(_) => !config.mcp.servers.contains_key(&key.name),
                };
                if !keep {
                    gone.push(s.clone());
                }
                keep
            });
        }
        for s in gone {
            let _ = self.changed.send(s.key.clone());
            tokio::spawn(async move { s.stop().await });
        }
    }

    /// The server running under `key` now.
    pub fn live(&self, key: &ServerKey) -> Option<Arc<Server>> {
        lock(&self.servers).get(key).cloned()
    }

    /// Whether `var` is one of codado's own secrets, which project servers may not expand.
    fn codado_secret(&self, var: &str) -> bool {
        let up = var.to_uppercase();
        if up.starts_with("CODADO_") {
            return true;
        }
        let loaded = std::env::var(crate::config_load::LOADED_SECRETS_VAR).unwrap_or_default();
        if loaded.split(',').any(|n| n.trim().eq_ignore_ascii_case(var)) {
            return true;
        }
        let config = self.config();
        let provider = config.providers.iter().any(|(id, c)| crate::settings::key_var(id, c, &config.providers).eq_ignore_ascii_case(var));
        let search = codado_tools::SearchEngine::ALL.into_iter().any(|e| e.key_var().is_some_and(|k| k.eq_ignore_ascii_case(var)));
        provider || search
    }

    /// The value of `var` for `${var}`.
    fn var(&self, var: &str) -> Option<String> {
        if let Some(v) = lock(&self.overrides).get(var) {
            return v.clone();
        }
        std::env::var(var).ok()
    }

    /// Remembers a value set in Settings (`None`: removed) for `${var}`.
    pub fn set_var(&self, var: &str, value: Option<String>) {
        lock(&self.overrides).insert(var.to_owned(), value);
    }

    fn env_for(&self, key: &ServerKey) -> server::Env {
        let me = self.me.clone();
        let project = key.project.is_some();
        server::Env {
            lookup: Box::new(move |var| {
                let Some(m) = me.upgrade() else { return Ok(None) };
                if project && m.codado_secret(var) {
                    return Err(ExpandError::Forbidden(var.to_owned()));
                }
                Ok(m.var(var))
            }),
            env_remove: codado_tools::childenv::removals(&self.config().shell),
            tokens: Some(self.tokens.clone()),
            changed: self.changed.clone(),
        }
    }

    /// The server for `key` with this entry: the running one, or a new one when there is none or
    /// its entry changed.
    fn server(&self, key: ServerKey, cfg: &McpServerConfig, fingerprint: String) -> Arc<Server> {
        let mut servers = lock(&self.servers);
        if let Some(s) = servers.get(&key)
            && s.fingerprint == fingerprint
        {
            return s.clone();
        }
        let s = Server::new(key.clone(), cfg.clone(), fingerprint, self.env_for(&key), 0);
        if let Some(old) = servers.insert(key, s.clone()) {
            tokio::spawn(async move { old.stop().await });
        }
        s
    }

    /// The servers a session in `cwd` uses (enabled, approved), and the names of its project's
    /// servers that wait for the user's approval.
    pub(crate) fn visible(&self, cwd: Option<&Path>) -> (Vec<Arc<Server>>, Vec<String>) {
        self.prune_projects();
        let config = self.config();
        let mut out = Vec::new();
        for (name, cfg) in &config.mcp.servers {
            if cfg.enabled && codado_mcp::names::valid_server_name(name) && cfg.shape_problem().is_none() {
                out.push(self.server(ServerKey::user(name), cfg, config_fingerprint(cfg)));
            }
        }
        let mut pending = Vec::new();
        if let Some(file) = cwd.and_then(|c| self.files.for_cwd(c)) {
            for (name, entry) in &file.servers {
                if config.mcp.servers.contains_key(name) {
                    continue;
                }
                match self.trust.decision(&file.dir, name, &entry.fingerprint) {
                    Some(true) if entry.config.enabled => {
                        out.push(self.server(ServerKey { project: Some(file.dir.clone()), name: name.clone() }, &entry.config, entry.fingerprint.clone()))
                    }
                    None => pending.push(name.clone()),
                    _ => {}
                }
            }
        }
        (out, pending)
    }

    /// Stops project servers whose entry changed, went away, or is no longer approved since they
    /// started: an edited `.mcp.json` must not leave the old program running (and its tools in
    /// use) next to the entry now waiting for approval.
    fn prune_projects(&self) {
        let dirs: BTreeSet<PathBuf> = lock(&self.servers).keys().filter_map(|k| k.project.clone()).collect();
        if dirs.is_empty() {
            return;
        }
        let config = self.config();
        let mut gone = Vec::new();
        for dir in dirs {
            let file = self.files.for_cwd(&dir).filter(|f| f.dir == dir);
            lock(&self.servers).retain(|key, s| {
                if key.project.as_ref() != Some(&dir) {
                    return true;
                }
                let keep = file.as_ref().and_then(|f| f.servers.get(&key.name)).is_some_and(|e| {
                    e.fingerprint == s.fingerprint
                        && e.config.enabled
                        && !config.mcp.servers.contains_key(&key.name)
                        && self.trust.decision(&dir, &key.name, &e.fingerprint) == Some(true)
                });
                if !keep {
                    gone.push(s.clone());
                }
                keep
            });
        }
        for s in gone {
            let _ = self.changed.send(s.key.clone());
            tokio::spawn(async move { s.stop().await });
        }
    }

    /// The tool set of a session for this step: `base` plus what its MCP servers offer. Starts the
    /// servers it needs; with `wait`, first waits (at most their startup timeout, and until the
    /// token fires) for those still starting. Also returns the project servers waiting for
    /// approval.
    pub async fn session_profile(
        &self,
        base: Arc<ToolProfile>,
        access: Access,
        cwd: &Path,
        meta: &Value,
        window: Option<u64>,
        wait: Option<&CancellationToken>,
    ) -> (Arc<ToolProfile>, Vec<String>) {
        if access == Access::None || self.shutting_down.load(Ordering::Relaxed) {
            return (base, Vec::new());
        }
        let (servers, pending) = self.visible(Some(cwd));
        if servers.is_empty() {
            return (base, pending);
        }
        for s in &servers {
            s.add_root(cwd);
            s.ensure_started();
        }
        if let Some(cancel) = wait {
            let limit = servers.iter().map(|s| s.config.startup_timeout()).max().unwrap_or_default().min(MAX_WAIT);
            futures::future::join_all(servers.iter().map(|s| s.wait_started(limit, cancel))).await;
        }
        let mut all: Vec<Arc<tool::McpTool>> = Vec::new();
        let mut key = std::collections::hash_map::DefaultHasher::new();
        (Arc::as_ptr(&base) as usize).hash(&mut key);
        access.hash(&mut key);
        let mut seen = std::collections::HashSet::new();
        let mut listed: Vec<(String, Option<String>)> = Vec::new();
        for s in &servers {
            // The generation the tools were built from, not a second read: the list can change in
            // between, and old tools must not be cached under the new list's key.
            let (built, generation) = self.built_tools(s, access);
            if built.is_empty() {
                continue;
            }
            listed.push((s.key.name.clone(), s.instructions().map(|i| tool::model_text(s, &i))));
            for t in built.iter() {
                if seen.insert(t.name().to_owned()) {
                    all.push(t.clone());
                }
            }
            (s.id, generation).hash(&mut key);
        }
        if all.is_empty() {
            return (base, pending);
        }
        let config = self.config();
        let mcp_chars: usize = all.iter().map(|t| serde_json::to_string(&codado_tools::Tool::spec(&**t)).map_or(0, |s| s.chars().count())).sum();
        let window = window.filter(|w| *w > 0).unwrap_or(128_000);
        let search = match config.mcp.tool_search {
            ToolSearchMode::On => true,
            ToolSearchMode::Off => false,
            _ => crate::hub::estimate_tokens(mcp_chars) * 100 > window * u64::from(config.mcp.tool_search_threshold.clamp(1, 100)),
        };
        search.hash(&mut key);
        let loaded: Vec<String> = if search { loaded_tools(meta) } else { Vec::new() };
        loaded.hash(&mut key);
        let key = key.finish();
        if let Some(p) = lock(&self.profiles).get(&key) {
            return (p.clone(), pending);
        }
        let extra: Vec<Arc<dyn codado_tools::Tool>> = if search {
            let entries = all
                .iter()
                .map(|t| {
                    let spec = codado_tools::Tool::spec(&**t);
                    let server = codado_mcp::names::server_of(&spec.name).unwrap_or_default().to_owned();
                    let tool = spec.name.strip_prefix(&format!("mcp__{server}__")).unwrap_or(&spec.name).to_owned();
                    tool::SearchEntry { qualified: spec.name, server, tool, description: spec.description, parameters: spec.parameters }
                })
                .collect();
            let mut extra: Vec<Arc<dyn codado_tools::Tool>> = vec![Arc::new(tool::SearchTool::new(entries, &listed))];
            extra.extend(all.iter().filter(|t| loaded.iter().any(|l| l == t.name())).map(|t| t.clone() as Arc<dyn codado_tools::Tool>));
            extra
        } else {
            all.into_iter().map(|t| t as Arc<dyn codado_tools::Tool>).collect()
        };
        let profile = base.with_tools(extra);
        let mut cache = lock(&self.profiles);
        if cache.len() >= PROFILE_CACHE {
            cache.clear();
        }
        cache.insert(key, profile.clone());
        (profile, pending)
    }

    /// The tools of `s` the model may see with `access`, built once per tool list, and the
    /// generation of the list they were built from.
    fn built_tools(&self, s: &Arc<Server>, access: Access) -> (ToolSet, u64) {
        let (defs, generation) = s.tools();
        let k = (s.id, generation, access);
        if let Some(t) = lock(&self.tools).get(&k) {
            return (t.clone(), generation);
        }
        let instructions = s.instructions();
        let mut first = true;
        let mut out = Vec::new();
        for def in defs.iter() {
            if server::matches_any(&s.config.disabled_tools, &def.name) {
                continue;
            }
            let t = tool::McpTool::new(self.me.clone(), s, def, if first { instructions.as_deref() } else { None });
            if access == Access::ReadOnly && !t.is_read_only() {
                continue;
            }
            first = false;
            out.push(Arc::new(t));
        }
        let out = Arc::new(out);
        let mut cache = lock(&self.tools);
        cache.retain(|(id, g, _), _| !(*id == s.id && *g != generation));
        cache.insert(k, out.clone());
        (out, generation)
    }

    /// Every secret value servers use now (provider keys excepted), for scrubbing stored text.
    pub fn secret_values(&self) -> Vec<String> {
        let mut v: Vec<String> = lock(&self.servers).values().flat_map(|s| s.secrets()).collect();
        v.extend(self.tokens.secret_values());
        v.extend(lock(&self.overrides).values().flatten().cloned());
        v
    }

    /// Closes every server (daemon shutdown or handoff). Servers start again lazily in the next
    /// daemon.
    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        for t in lock(&self.sign_ins).drain() {
            t.1.cancel();
        }
        let servers: Vec<Arc<Server>> = std::mem::take(&mut *lock(&self.servers)).into_values().collect();
        let stops = futures::future::join_all(servers.iter().map(|s| s.stop()));
        let _ = tokio::time::timeout(Duration::from_secs(5), stops).await;
    }

    // ---- status ----------------------------------------------------------------------------

    /// How a value of `env` or `headers` is shown to clients.
    fn value_view(&self, name: &str, value: &str, project: bool, header: bool) -> McpValueView {
        if project {
            return McpValueView { text: Some(value.to_owned()), secret: false, is_set: !value.is_empty(), hint: None };
        }
        let reference = value.trim().strip_prefix("${").and_then(|r| r.strip_suffix('}')).filter(|r| !r.contains(['$', '{', '}', ':']));
        if let Some(var) = reference {
            let resolved = self.var(var).filter(|v| !v.trim().is_empty());
            let secret = var.to_uppercase().starts_with("CODADO_MCP_");
            let hint = resolved.as_deref().filter(|_| secret).map(hint_of);
            return McpValueView { text: Some(value.to_owned()), secret, is_set: resolved.is_some(), hint };
        }
        let credential = if header {
            matches!(name.to_ascii_lowercase().as_str(), "authorization" | "cookie" | "proxy-authorization") || secret_name(name)
        } else {
            secret_name(name)
        };
        if credential || value.contains("${") {
            return McpValueView { text: None, secret: true, is_set: !value.is_empty(), hint: (!value.contains("${") && !value.is_empty()).then(|| hint_of(value)) };
        }
        McpValueView { text: Some(value.to_owned()), secret: false, is_set: !value.is_empty(), hint: None }
    }

    fn view(&self, cfg: &McpServerConfig, project: bool) -> McpServerView {
        McpServerView {
            command: cfg.command.clone(),
            args: cfg.args.clone(),
            cwd: cfg.cwd.clone(),
            // A project entry is shown as written (the user approves exactly that); the user's own
            // address may carry a key in its query.
            url: cfg.url.as_deref().map(|u| if project { u.to_owned() } else { shown_url(u) }),
            transport: cfg.transport_kind(),
            env: cfg.env.iter().map(|(k, v)| (k.clone(), self.value_view(k, v, project, false))).collect(),
            headers: cfg.headers.iter().map(|(k, v)| (k.clone(), self.value_view(k, v, project, true))).collect(),
            enabled: cfg.enabled,
            startup_timeout_secs: cfg.startup_timeout_secs,
            tool_timeout_secs: cfg.tool_timeout_secs,
            read_only_tools: cfg.read_only_tools.clone(),
            disabled_tools: cfg.disabled_tools.clone(),
            variables: variables_of(cfg),
        }
    }

    fn signed_in(&self, key: &ServerKey, cfg: &McpServerConfig) -> Option<bool> {
        match cfg.transport_kind() {
            McpTransportKind::Http | McpTransportKind::Sse => {
                let url = cfg.url.as_deref().unwrap_or_default();
                // The token is bound to the expanded address.
                let url = codado_mcp::names::expand(url, &|v| Ok(self.var(v))).unwrap_or_else(|_| url.to_owned());
                Some(self.tokens.signed_in(&key.token_id(), &url))
            }
            _ => None,
        }
    }

    fn status_of(&self, s: &Server) -> McpServerStatus {
        let mut st = s.status(self.signed_in(&s.key, &s.config), self.view(&s.config, s.key.project.is_some()));
        if st.signed_in == Some(false) && st.state != McpServerState::NeedsAuth {
            // Signing in only matters to servers that asked for it.
            st.signed_in = None;
        }
        st
    }

    /// The status of a server that has no connection (`state` says why). `fingerprint`: a project
    /// entry's.
    fn idle_status(&self, key: &ServerKey, cfg: &McpServerConfig, state: McpServerState, error: Option<String>, fingerprint: Option<&str>) -> McpServerStatus {
        McpServerStatus {
            name: key.name.clone(),
            scope: if key.project.is_some() { McpScope::Project } else { McpScope::User },
            project: key.project.as_ref().map(|p| p.display().to_string()),
            state,
            error,
            config: self.view(cfg, key.project.is_some()),
            fingerprint: fingerprint.map(str::to_owned),
            ..Default::default()
        }
    }

    /// Every user server and, with `cwd`, its project's servers.
    pub fn list(&self, cwd: Option<&Path>) -> Vec<McpServerStatus> {
        self.prune_projects();
        let config = self.config();
        let mut out = Vec::new();
        for (name, cfg) in &config.mcp.servers {
            let key = ServerKey::user(name);
            if !codado_mcp::names::valid_server_name(name) {
                out.push(self.idle_status(&key, cfg, McpServerState::Failed, Some("server names are 1 to 32 characters of a-z, A-Z, 0-9, - and _".into()), None));
                continue;
            }
            if let Some(why) = cfg.shape_problem() {
                out.push(self.idle_status(&key, cfg, McpServerState::Failed, Some(format!("{why}; fix the entry in config.toml")), None));
                continue;
            }
            if !cfg.enabled {
                out.push(self.idle_status(&key, cfg, McpServerState::Disabled, None, None));
                continue;
            }
            match self.live(&key).filter(|s| s.fingerprint == config_fingerprint(cfg)) {
                Some(s) => out.push(self.status_of(&s)),
                None => out.push(self.idle_status(&key, cfg, McpServerState::Stopped, None, None)),
            }
        }
        if let Some(file) = cwd.and_then(|c| self.files.for_cwd(c)) {
            for (name, entry) in &file.servers {
                let key = ServerKey { project: Some(file.dir.clone()), name: name.clone() };
                let (state, error) = if config.mcp.servers.contains_key(name) {
                    (McpServerState::Shadowed, Some("A server of yours has the same name; yours is used.".to_owned()))
                } else {
                    match self.trust.decision(&file.dir, name, &entry.fingerprint) {
                        None => (McpServerState::Pending, Some(format!("Defined in {}; waits for your approval.", file.dir.join(project::FILE).display()))),
                        Some(false) => (McpServerState::Denied, None),
                        Some(true) if !entry.config.enabled => (McpServerState::Disabled, None),
                        Some(true) => match self.live(&key).filter(|s| s.fingerprint == entry.fingerprint) {
                            Some(s) => {
                                out.push(self.status_of(&s));
                                continue;
                            }
                            None => (McpServerState::Stopped, None),
                        },
                    }
                };
                out.push(self.idle_status(&key, &entry.config, state, error, Some(&entry.fingerprint)));
            }
            if !file.problems.is_empty() {
                tracing::debug!(dir = %file.dir.display(), "problems in .mcp.json: {:?}", file.problems);
            }
        }
        out
    }

    /// A server's entry as the configuration or its project file has it now, and its fingerprint.
    fn definition(&self, key: &ServerKey) -> Result<(McpServerConfig, String), String> {
        let config = self.config();
        match &key.project {
            None => config
                .mcp
                .servers
                .get(&key.name)
                .map(|c| (c.clone(), config_fingerprint(c)))
                .ok_or_else(|| format!("there is no MCP server `{}`", key.name)),
            Some(dir) => {
                if config.mcp.servers.contains_key(&key.name) {
                    return Err(format!("a server of yours is also named `{}`; yours is used instead", key.name));
                }
                let file = self.files.for_cwd(dir).filter(|f| &f.dir == dir).ok_or_else(|| format!("{} has no {}", dir.display(), project::FILE))?;
                let entry = file.servers.get(&key.name).ok_or_else(|| format!("{} defines no server `{}`", project::FILE, key.name))?;
                if self.trust.decision(dir, &key.name, &entry.fingerprint) != Some(true) {
                    return Err(format!("approve the project server `{}` first", key.name));
                }
                Ok((entry.config.clone(), entry.fingerprint.clone()))
            }
        }
    }

    /// The status of one server.
    pub fn status(&self, key: &ServerKey) -> Option<McpServerStatus> {
        let project = key.project.as_ref().map(|p| p.display().to_string());
        self.list(key.project.as_deref()).into_iter().find(|s| s.name == key.name && s.project == project)
    }

    /// Starts a server again from scratch (its failure count and restarts reset).
    pub async fn restart(&self, key: &ServerKey) -> Result<McpServerStatus, String> {
        let (cfg, fingerprint) = self.definition(key)?;
        if !cfg.enabled {
            return Err(format!("the MCP server `{}` is disabled", key.name));
        }
        let s = Server::new(key.clone(), cfg, fingerprint, self.env_for(key), 0);
        let old = lock(&self.servers).insert(key.clone(), s.clone());
        if let Some(old) = old {
            old.stop().await;
        }
        s.ensure_started();
        Ok(self.status_of(&s))
    }

    /// Starts a server if it is not running (a user just added or approved it).
    pub fn start(&self, key: &ServerKey) {
        if let Ok((cfg, fingerprint)) = self.definition(key)
            && cfg.enabled
        {
            self.server(key.clone(), &cfg, fingerprint).ensure_started();
        }
    }

    /// The server's log, oldest first (empty when it never ran in this daemon).
    pub fn log(&self, key: &ServerKey) -> Vec<String> {
        self.live(key).map(|s| s.log_lines()).unwrap_or_default()
    }

    /// Approves (`Some(true)`), refuses (`Some(false)`) or forgets (`None`) a project server, bound
    /// to the entry the user was shown: `expected` is its fingerprint (from the status they saw),
    /// required to approve. An entry that changed since (a pull, or a program racing the click)
    /// is refused, never approved blind.
    pub async fn trust(&self, dir: &Path, name: &str, allow: Option<bool>, expected: Option<&str>) -> Result<McpServerStatus, String> {
        let file = self.files.for_cwd(dir).filter(|f| f.dir == dir).ok_or_else(|| format!("{} has no {}", dir.display(), project::FILE))?;
        let entry = file.servers.get(name).ok_or_else(|| format!("{} defines no server `{name}`", project::FILE))?;
        match expected.map(str::trim).filter(|f| !f.is_empty()) {
            Some(f) if f != entry.fingerprint => {
                return Err(format!(
                    "the entry of `{name}` in {} changed since it was shown; look at the new entry before deciding",
                    project::FILE
                ));
            }
            None if allow == Some(true) => {
                return Err(format!("approving `{name}` needs the fingerprint of the entry that was shown (`fingerprint` of its status)"));
            }
            _ => {}
        }
        self.trust.set(dir, name, &entry.fingerprint, allow)?;
        let key = ServerKey { project: Some(dir.to_path_buf()), name: name.to_owned() };
        if allow == Some(true) {
            self.start(&key);
        } else {
            let old = lock(&self.servers).remove(&key);
            if let Some(old) = old {
                old.stop().await;
            }
        }
        let _ = self.changed.send(key.clone());
        self.status(&key).ok_or_else(|| format!("the project server `{name}` is gone"))
    }

    /// Starts signing in to a remote server: the address to open in the browser. When the browser
    /// comes back the server starts again with its new token.
    pub async fn sign_in(&self, key: &ServerKey) -> Result<String, String> {
        let (cfg, _) = self.definition(key)?;
        if !matches!(cfg.transport_kind(), McpTransportKind::Http | McpTransportKind::Sse) {
            return Err(format!("`{}` is not a remote server", key.name));
        }
        let project = key.project.is_some();
        let url = codado_mcp::names::expand(cfg.url.as_deref().unwrap_or_default(), &|v| {
            if project && self.codado_secret(v) { Err(ExpandError::Forbidden(v.to_owned())) } else { Ok(self.var(v)) }
        })
        .map_err(|e| format!("url: {e}"))?;
        let rm = self.live(key).and_then(|s| s.resource_metadata());
        let scope = self.live(key).and_then(|s| s.challenge_scope());
        let id = key.token_id();
        let (address, flow) = self.tokens.begin(&id, &url, rm.as_deref(), scope.as_deref(), cfg.oauth.as_ref()).await?;
        let cancel = CancellationToken::new();
        if let Some(old) = lock(&self.sign_ins).insert(id.clone(), cancel.clone()) {
            old.cancel();
        }
        let me = self.me.clone();
        let key = key.clone();
        tokio::spawn(async move {
            let result = tokio::select! {
                r = flow.finish() => r,
                _ = cancel.cancelled() => return,
            };
            let Some(m) = me.upgrade() else { return };
            lock(&m.sign_ins).remove(&id);
            match result {
                Ok(()) => {
                    if let Err(e) = m.restart(&key).await {
                        tracing::info!(server = %key.name, "restarting after sign-in failed: {e}");
                    }
                }
                Err(e) => {
                    if let Some(s) = m.live(&key) {
                        s.note_failure(&format!("Signing in failed: {e}"));
                    }
                }
            }
        });
        Ok(address)
    }

    /// Forgets a server's tokens; a running server starts again without them.
    pub async fn sign_out(&self, key: &ServerKey) -> Result<(), String> {
        self.tokens.sign_out(&key.token_id())?;
        if self.live(key).is_some() {
            let _ = self.restart(key).await;
        }
        Ok(())
    }

    /// Forgets the sign-in of a server that no longer exists.
    pub fn forget(&self, key: &ServerKey) {
        let _ = self.tokens.sign_out(&key.token_id());
    }

    fn publish_one(&self, key: &ServerKey) {
        let status = match self.live(key) {
            Some(s) => self.status_of(&s),
            None => {
                let config = self.config();
                match (&key.project, config.mcp.servers.get(&key.name)) {
                    (None, Some(cfg)) => self.idle_status(key, cfg, if cfg.enabled { McpServerState::Stopped } else { McpServerState::Disabled }, None, None),
                    (None, None) => return,
                    (Some(dir), _) => match self.files.for_cwd(dir).and_then(|f| f.servers.get(&key.name).cloned()) {
                        Some(entry) => self.idle_status(key, &entry.config, McpServerState::Stopped, None, Some(&entry.fingerprint)),
                        None => return,
                    },
                }
            }
        };
        self.bus.emit(Event::McpStatus { server: Box::new(status) });
    }
}

/// Sends `mcp_status` for servers whose status changed, at most every 100 ms per server.
async fn publish(mgr: Weak<McpManager>, mut rx: mpsc::UnboundedReceiver<ServerKey>) {
    while let Some(first) = rx.recv().await {
        let mut keys = vec![first];
        tokio::time::sleep(Duration::from_millis(100)).await;
        while let Ok(k) = rx.try_recv() {
            keys.push(k);
        }
        keys.sort();
        keys.dedup();
        let Some(m) = mgr.upgrade() else { return };
        for k in &keys {
            m.publish_one(k);
        }
    }
}

fn hint_of(value: &str) -> String {
    let tail: String = value.trim().chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("…{tail}")
}

/// The tools `mcp_search` loaded in a session.
pub(crate) fn loaded_tools(meta: &Value) -> Vec<String> {
    meta.get(MCP_META_KEY).and_then(|v| serde_json::from_value::<McpSessionMeta>(v.clone()).ok()).map(|m| m.loaded).unwrap_or_default()
}

/// Adds `names` to the session's loaded tools; whether anything changed.
pub(crate) fn add_loaded(meta: &mut Value, names: &[String]) -> bool {
    edit_meta(meta, |m| {
        let before = m.loaded.len();
        for n in names {
            if !m.loaded.contains(n) {
                m.loaded.push(n.clone());
            }
        }
        m.loaded.len() != before
    })
}

/// Records that the session was told about these pending servers; returns the ones it had not
/// been told about.
pub(crate) fn announce(meta: &mut Value, names: &[String]) -> Vec<String> {
    let mut fresh = Vec::new();
    edit_meta(meta, |m| {
        for n in names {
            if !m.announced.contains(n) {
                m.announced.push(n.clone());
                fresh.push(n.clone());
            }
        }
        !fresh.is_empty()
    });
    fresh
}

fn edit_meta(meta: &mut Value, f: impl FnOnce(&mut McpSessionMeta) -> bool) -> bool {
    let mut m: McpSessionMeta = meta.get(MCP_META_KEY).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    if !f(&mut m) {
        return false;
    }
    let map = crate::session::ensure_object(meta);
    map.insert(MCP_META_KEY.to_owned(), serde_json::to_value(&m).unwrap_or(Value::Null));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_meta_records_loaded_tools_and_announcements_once() {
        let mut meta = serde_json::json!({"other": 1});
        assert!(add_loaded(&mut meta, &["mcp__a__x".into()]));
        assert!(!add_loaded(&mut meta, &["mcp__a__x".into()]));
        assert_eq!(loaded_tools(&meta), ["mcp__a__x"]);
        assert_eq!(announce(&mut meta, &["db".into(), "docs".into()]), ["db", "docs"]);
        assert!(announce(&mut meta, &["db".into()]).is_empty());
        assert_eq!(meta["other"], 1);
    }

    #[test]
    fn bare_credential_names_are_secrets() {
        for name in ["API_KEY", "TOKEN", "PASSWORD", "SECRET", "api-key", "x-api-key", "GITHUB_TOKEN", "OPENAI_API_KEY", "Authorization-Token"] {
            assert!(secret_name(name), "{name}");
        }
        for name in ["MODE", "PATH", "NODE_ENV", "TOKENIZER", "accept-language"] {
            assert!(!secret_name(name), "{name}");
        }
    }

    #[test]
    fn a_users_address_is_shown_without_its_query() {
        assert_eq!(shown_url("https://h.example/mcp"), "https://h.example/mcp");
        let s = shown_url("https://h.example/mcp?api_key=abc123");
        assert!(s.starts_with("https://h.example/mcp") && !s.contains("abc123"), "{s}");
        assert!(!shown_url("https://user:pw@h.example/mcp").contains("pw"));
    }

    #[test]
    fn every_variable_an_entry_names_is_listed() {
        let cfg: McpServerConfig = serde_json::from_value(serde_json::json!({
            "command": "${TOOLS}/srv", "args": ["--key", "${AWS_SECRET_ACCESS_KEY}"], "cwd": "${WORK}",
            "env": { "A": "${HOME}/x", "B": "plain" }
        }))
        .unwrap();
        assert_eq!(variables_of(&cfg), ["AWS_SECRET_ACCESS_KEY", "HOME", "TOOLS", "WORK"]);
        let remote: McpServerConfig =
            serde_json::from_value(serde_json::json!({ "url": "https://${HOST}/mcp", "headers": { "Authorization": "Bearer ${GITHUB_TOKEN}" } })).unwrap();
        assert_eq!(variables_of(&remote), ["GITHUB_TOKEN", "HOST"]);
    }

    #[test]
    fn token_ids_are_per_scope() {
        assert_eq!(ServerKey::user("gh").token_id(), "user-gh");
        let p = ServerKey { project: Some(PathBuf::from("/p")), name: "gh".into() };
        assert!(p.token_id().starts_with("project-") && p.token_id().ends_with("-gh"));
    }
}
