//! The codado daemon: session hub, agent loop, permissions, history conversion, HTTP/WS server.
//! PUBLIC API CONTRACT — the `codado` binary, benches and tests compile against these.

mod activity;
mod actor;
mod agent_models;
mod agent_types;
mod agents;
mod catalog;
mod checkpoints;
mod compact;
pub mod config_load;
mod config_watch;
mod converter;
mod documents;
mod events;
mod files;
mod forks;
mod handoff;
mod gate;
mod health;
pub mod hub;
mod jobs;
mod lsp;
mod maintenance;
mod mcp;
mod mcp_guard;
pub mod module;
mod permissions;
mod prompt;
mod prompt_helper;
mod quick_reply;
mod resume;
mod safety;
mod server;
mod session;
mod settings;
mod situation;
mod turn;
mod util;
pub mod watchguard;
mod workspace;
mod worktree;

pub use hub::{HubError, HubResult, NewSession, RewindRequest, SessionHub};
pub use module::{DaemonModule, ModuleCtx};
pub use watchguard::{Watchguard, WatchguardOptions};

use anyhow::Context;
use codado_core::config::Config;
use codado_core::protocol::{DaemonInfo, PROTOCOL_VERSION, ShutdownMode};
use codado_provider::ProviderRegistry;
use codado_store::Store;
use codado_tools::ToolRegistry;
use hub::{HubInner, HubParts};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Default time running model streams get to reach a step boundary during a live upgrade.
pub const DEFAULT_HANDOFF_GRACE: Duration = Duration::from_secs(20);
const DEFAULT_ACTOR_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// A merge into somebody's checkout gets this long to end before the daemon does.
const MERGE_TIMEOUT: Duration = Duration::from_secs(20);

pub struct DaemonOptions {
    pub config: Config,
    /// Directory for codado.db, blobs/ and daemon.json.
    pub data_dir: PathBuf,
    /// Directory of config.toml and `.env`, which `update_config` and `set_api_key` write
    /// (default: `codado_core::paths::config_dir()`; tests point it at a temporary directory).
    pub config_dir: PathBuf,
    /// 0 = let the OS pick.
    pub port: u16,
    /// Write `<data_dir>/daemon.json` (false for in-process tests that pass DaemonInfo directly).
    pub write_info_file: bool,
    /// Take over from a running daemon (live upgrade handoff) instead of refusing to start.
    pub replace: bool,
    /// Override providers (tests register mock providers). `None` = from config.
    pub providers: Option<ProviderRegistry>,
    /// Override tools. `None` = `ToolRegistry::builtin()`.
    pub tools: Option<ToolRegistry>,
    /// Modules started with the daemon: the watchguard by default (orchestrator... in later
    /// phases). Tests replace the list (e.g. a watchguard with shorter timing).
    pub modules: Vec<Arc<dyn DaemonModule>>,
    /// Grace period running streams get to reach a step boundary on `shutdown { handoff }`.
    pub handoff_grace: Duration,
    /// How long an idle session stays loaded in memory.
    #[doc(hidden)]
    pub actor_idle_timeout: Duration,
    /// The build this daemon runs, reported in `hello` (the `codado` binary passes its own).
    pub build: Option<codado_core::protocol::BuildInfo>,
    /// The executable this daemon runs from, reported in `hello` so a client can restart it on
    /// the same build (the `codado` binary passes its own; in-process daemons have none).
    pub exe: Option<PathBuf>,
    /// Where agents' git worktrees go (default: `<data_dir>-worktrees`, a sibling of the data
    /// directory; see docs/AGENT_WORKTREES_PLAN.md). Tests point it at a temporary directory.
    pub worktrees_dir: Option<PathBuf>,
    /// The SSH folder whose `known_hosts` and `config` name the hosts the user already uses
    /// (default `~/.ssh`): the safety limits let project files be copied to them over SSH without
    /// a stop (docs/security/HARD_LIMITS_PLAN.md §2.2). Read once, at start. `None`: no host is
    /// known (tests).
    pub ssh_dir: Option<PathBuf>,
    /// The packaged Windows app whose container this daemon runs in
    /// (`codado_core::paths::app_container`; the `codado` binary passes it): logged at start
    /// and reported in `hello`, since such a daemon reads another config.toml and keeps other
    /// sessions than one started from an ordinary terminal.
    pub app_container: Option<String>,
}

impl DaemonOptions {
    pub fn new(config: Config, data_dir: PathBuf) -> Self {
        Self {
            config,
            data_dir,
            config_dir: codado_core::paths::config_dir(),
            port: 0,
            write_info_file: true,
            replace: false,
            providers: None,
            tools: None,
            modules: vec![Arc::new(Watchguard::new())],
            handoff_grace: DEFAULT_HANDOFF_GRACE,
            actor_idle_timeout: DEFAULT_ACTOR_IDLE_TIMEOUT,
            build: None,
            exe: None,
            worktrees_dir: None,
            ssh_dir: codado_tools::access::home_dir().map(|h| h.join(".ssh")),
            app_container: None,
        }
    }
}

/// A running daemon. Dropping it does NOT stop it; call `shutdown` or `wait`.
pub struct Daemon {
    info: DaemonInfo,
    hub: SessionHub,
    shutdown_tx: mpsc::UnboundedSender<ShutdownMode>,
    done: JoinHandle<anyhow::Result<()>>,
}

struct Supervisor {
    inner: Arc<HubInner>,
    shutdown_rx: mpsc::UnboundedReceiver<ShutdownMode>,
    closing: CancellationToken,
    server: JoinHandle<std::io::Result<()>>,
    stop_background: CancellationToken,
    modules: Vec<(&'static str, JoinHandle<()>)>,
    refresh: JoinHandle<()>,
    lock: std::fs::File,
    data_dir: PathBuf,
    info: DaemonInfo,
    write_info_file: bool,
}

impl Daemon {
    /// Opens the store, resumes interrupted sessions, binds `127.0.0.1:<port>`, starts modules,
    /// writes daemon.json, and returns once it accepts connections.
    pub async fn start(opts: DaemonOptions) -> anyhow::Result<Daemon> {
        let DaemonOptions {
            config,
            data_dir,
            config_dir,
            port,
            write_info_file,
            replace,
            providers,
            tools,
            modules,
            handoff_grace,
            actor_idle_timeout,
            build,
            exe,
            worktrees_dir,
            ssh_dir,
            app_container,
        } = opts;
        if let Some(package) = &app_container {
            tracing::warn!("{}", codado_core::paths::app_container_note(package));
        }
        let worktrees_dir = worktrees_dir.unwrap_or_else(|| worktree::default_root(&data_dir));
        // The hosts in ~/.ssh as they are now: one the agent adds later counts from the next start.
        let known_ssh_hosts = Arc::new(ssh_dir.as_deref().map(codado_tools::safety::KnownHosts::load).unwrap_or_default());
        tracing::info!(hosts = known_ssh_hosts.len(), "read the known SSH hosts");
        // Owner-only on Unix (mode 0700, verified); the files below are created owner-only too.
        codado_tools::privdir::ensure_private_data_dir(&data_dir)
            .with_context(|| format!("cannot create a private data directory at {}", data_dir.display()))?;

        let lock = handoff::open_lock(&data_dir)?;
        if !handoff::try_lock(&lock)? {
            if !replace {
                return Err(handoff::already_running_error(&data_dir));
            }
            handoff::take_over(&data_dir, &lock, handoff_grace).await?;
        }

        // Every configured provider key variable is kept out of the environment of every child
        // process, whatever the variable is called (see `codado_tools::childenv`).
        let mut config = config;
        let key_vars: Vec<String> = config
            .providers
            .values()
            .filter_map(|p| p.api_key_env.as_deref())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .collect();
        for var in key_vars {
            if !config.shell.env_deny.iter().any(|d| d.eq_ignore_ascii_case(&var)) {
                config.shell.env_deny.push(var);
            }
        }
        let config = Arc::new(config);
        // The lock is ours, so no earlier daemon is alive: background jobs it left running (a crash
        // skips its cleanup) are stopped now.
        let reaped = codado_tools::jobjournal::reap_leftovers(&data_dir.join("jobs.json"));
        if reaped > 0 {
            tracing::warn!(reaped, "stopped background jobs left behind by a previous daemon");
        }
        let store = Store::open(&data_dir)
            .await
            .with_context(|| format!("cannot open the session store in {}", data_dir.display()))?;
        let providers_from_config = providers.is_none();
        let (providers, provider_failures): (ProviderRegistry, _) = match providers {
            Some(p) => (p, Default::default()),
            // Each provider gets its key resolved by the daemon (see `settings::resolve_key`).
            None => settings::build_registry(&config, &settings::Secrets::default()),
        };
        if let Some(models) = catalog::load_cache(&catalog::cache_path(&data_dir)) {
            providers.seed_models(models);
        }
        let tools = tools.unwrap_or_else(|| ToolRegistry::builtin_with_shell(&config.shell));
        let install_id = util::install_id(&data_dir);
        let context_base = hub::context_base(prompt::SYSTEM_PROMPT, &prompt::canonical_specs(tools.specs()));
        // Prompt helpers a crash left behind: nobody will close them.
        let stored = store.list_sessions().await.context("listing the stored sessions")?;
        for id in prompt_helper::stale(&stored, codado_core::now_ms()) {
            if let Err(e) = store.delete_session(id).await {
                tracing::warn!(session = %id, "cannot delete a leftover prompt helper: {e}");
            }
        }
        let (continuations, session_count) = resume::recover(&store, config.resume_on_start, &providers, context_base)
            .await
            .context("recovering sessions interrupted by the previous daemon")?;

        let inner = HubInner::new(HubParts {
            store: store.clone(),
            config: config.clone(),
            providers,
            providers_from_config,
            provider_failures,
            tools,
            install_id,
            data_dir: data_dir.clone(),
            config_dir,
            worktrees_dir,
            handoff_grace,
            idle_timeout: actor_idle_timeout,
            session_count,
            known_ssh_hosts,
        });
        // Hand edits of config.toml: made while no daemon ran (compared with the stored record), and
        // from now on while this one runs (`config_watch`).
        inner.init_config_guard().await;
        let hub = SessionHub::new(inner.clone());
        // Who is whose agent: agents are sessions, so the store knows them all.
        let sessions = store.list_sessions().await.context("listing the stored sessions")?;
        inner.agents.rebuild(&sessions);

        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .with_context(|| format!("cannot listen on 127.0.0.1:{port}"))?;
        let actual_port = listener.local_addr().context("cannot read the listening address")?.port();
        // The `browser` tool never opens codado's own address.
        inner.policy.browser.set_daemon_port(actual_port);
        let info = DaemonInfo {
            pid: std::process::id(),
            port: actual_port,
            token: util::random_hex(32),
            version: codado_core::VERSION.to_owned(),
            protocol_version: PROTOCOL_VERSION,
            started_at: codado_core::now_ms(),
        };
        let (shutdown_tx, shutdown_rx) = mpsc::unbounded_channel();
        let closing = CancellationToken::new();
        let state = server::ServerState {
            hub: hub.clone(),
            info: Arc::new(info.clone()),
            shutdown: shutdown_tx.clone(),
            closing: closing.clone(),
            build,
            exe: exe.map(|p| p.to_string_lossy().into_owned()),
            app_container,
        };
        let app = server::router(state);

        // Interrupted turns get their `Resume` before any client can reach the server: a message
        // that arrived first would start a fresh turn, and the interrupted step would never be
        // finished (its pending calls left pending forever, the model never told about the restart).
        let mut going_on: Vec<_> = continuations.into_iter().map(|c| (c.id, c.note)).collect();
        agents::resume_order(&inner, &sessions, &mut going_on);
        for (id, note) in going_on {
            if let Err(e) = hub.resume(&id, note).await {
                tracing::warn!(session = %id, "cannot resume session: {e}");
            }
        }
        // Agents that finished while the previous daemon was stopping report now, and agents of a
        // session it deleted without deleting them are deleted.
        agents::report_pending(&inner, &sessions).await;
        let orphans = agents::orphans(&sessions);
        if !orphans.is_empty() {
            tracing::info!(count = orphans.len(), "deleting the agents of deleted sessions");
            inner.spawn_background(agents::delete_agents(inner.clone(), orphans));
        }
        // Agents' git worktrees: folders of active ones that went missing come back, and folders
        // no agent claims (their agent deleted while no daemon ran) go.
        inner.spawn_background(agents::tidy_worktrees(inner.clone()));

        let server = tokio::spawn({
            let closing = closing.clone();
            // The daemon's own accept loop: header-read and write-stall timeouts, a connection cap.
            async move { server::serve(listener, app, closing).await }
        });

        if write_info_file {
            let path = data_dir.join(handoff::INFO_FILE);
            let json = serde_json::to_vec_pretty(&info)?;
            if let Err(e) = util::write_atomic(&path, &json) {
                closing.cancel();
                // The resumed turns stop here and resume with the next daemon.
                inner.shutdown(ShutdownMode::Now).await;
                return Err(e).with_context(|| format!("cannot write {}", path.display()));
            }
            // The token is on disk: make sure the directory holding it is still ours and private.
            if let Err(e) = codado_tools::privdir::ensure_private_data_dir(&data_dir) {
                closing.cancel();
                inner.shutdown(ShutdownMode::Now).await;
                let _ = std::fs::remove_file(&path);
                return Err(e).with_context(|| format!("the data directory {} is not private", data_dir.display()));
            }
        }

        let stop_background = CancellationToken::new();
        tokio::spawn(inner.clone().watch_config_file(stop_background.clone()));
        // Orphaned blobs, stale saved shell output and old file history are collected once a day
        // while the daemon runs (`Store::open` covers the start for blobs).
        let settings = inner.clone();
        tokio::spawn(maintenance::run(
            store.clone(),
            data_dir.join(hub::OUTPUTS_DIR),
            maintenance::SWEEP_INTERVAL,
            stop_background.clone(),
            move || maintenance::file_history_age(&settings.config()),
        ));
        let ctx = ModuleCtx { hub: hub.clone(), config: config.clone(), shutdown: stop_background.clone(), store };
        let modules = modules
            .into_iter()
            .map(|m| {
                let name = m.name();
                let ctx = ctx.clone();
                let task = tokio::spawn(async move {
                    match m.run(ctx).await {
                        Ok(()) => tracing::info!(module = name, "module stopped"),
                        Err(e) => tracing::error!(module = name, "module failed: {e:#}"),
                    }
                });
                (name, task)
            })
            .collect();
        let refresh = catalog::spawn_refresh_loop(inner.clone(), stop_background.clone());
        tokio::spawn(inner.clone().watch_jobs(stop_background.clone()));

        let done = tokio::spawn(supervise(Supervisor {
            inner,
            shutdown_rx,
            closing,
            server,
            stop_background,
            modules,
            refresh,
            lock,
            data_dir,
            info: info.clone(),
            write_info_file,
        }));
        tracing::info!(pid = info.pid, port = info.port, "daemon listening");
        Ok(Daemon { info, hub, shutdown_tx, done })
    }

    pub fn info(&self) -> &DaemonInfo {
        &self.info
    }

    pub fn hub(&self) -> SessionHub {
        self.hub.clone()
    }

    /// Resolves when the daemon has shut down (via `shutdown` command, signal, or handoff).
    pub async fn wait(self) -> anyhow::Result<()> {
        self.done.await.context("daemon supervisor task failed")?
    }

    pub async fn shutdown(self, mode: ShutdownMode) -> anyhow::Result<()> {
        let _ = self.shutdown_tx.send(mode);
        self.wait().await
    }
}

async fn supervise(s: Supervisor) -> anyhow::Result<()> {
    let Supervisor {
        inner,
        mut shutdown_rx,
        closing,
        server,
        stop_background,
        modules,
        refresh,
        lock,
        data_dir,
        info,
        write_info_file,
    } = s;
    let mode = shutdown_rx.recv().await.unwrap_or(ShutdownMode::Graceful);
    tracing::info!(?mode, "daemon shutting down");
    stop_background.cancel();
    {
        let stop = inner.shutdown(mode);
        tokio::pin!(stop);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                Some(m) = shutdown_rx.recv() => inner.escalate(m),
            }
        }
    }
    for (name, task) in modules {
        if tokio::time::timeout(STOP_TIMEOUT, task).await.is_err() {
            tracing::warn!(module = name, "module did not stop in time");
        }
    }
    refresh.abort();
    inner.agents.settle_merges(MERGE_TIMEOUT).await;
    inner.jobs.kill_all().await;
    inner.lsp.shutdown().await;
    if let Err(e) = inner.store.flush().await {
        tracing::error!("store flush failed: {e}");
    }
    closing.cancel();
    match tokio::time::timeout(STOP_TIMEOUT, server).await {
        Ok(Ok(Err(e))) => tracing::warn!("http server error: {e}"),
        Ok(Err(e)) => tracing::warn!("http server task failed: {e}"),
        Err(_) => tracing::warn!("http server did not stop in time"),
        Ok(Ok(Ok(()))) => {}
    }
    // Sessions loaded while we were stopping (snapshots requested by clients) stop now too.
    inner.shutdown(ShutdownMode::Now).await;
    inner.wait_actors(Duration::from_secs(2)).await;
    if let Err(e) = inner.store.flush().await {
        tracing::error!("store flush failed: {e}");
    }
    if write_info_file {
        remove_info_if_ours(&data_dir, &info);
    }
    drop(lock);
    tracing::info!("daemon stopped");
    Ok(())
}

fn remove_info_if_ours(data_dir: &Path, info: &DaemonInfo) {
    let path = data_dir.join(handoff::INFO_FILE);
    if let Some(current) = handoff::read_info(data_dir)
        && current.pid == info.pid
        && current.token == info.token
        && let Err(e) = std::fs::remove_file(&path)
    {
        tracing::warn!("cannot remove {}: {e}", path.display());
    }
}
