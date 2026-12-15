//! Every language server of the daemon, keyed by (language, workspace root) and shared by every
//! session working there: lazy start, idle stop, a cap on running servers, crash backoff and
//! settings changes (see docs/LSP_PLAN.md, "Lifecycle").

use super::langs::{Lang, find_program, trust_folder};
use super::report::{Report, Status};
use super::server::{CheckOpts, Process, Server, key_of, lock, read_small};
use crate::access::{is_within, real_path};
use codado_core::config::{LspConfig, ShellConfig};
use codado_core::protocol::{LspLanguageStatus, LspServerStatus, LspStatusResult};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How long a warm-up waits for its server to start before giving up on opening the file.
const WARM_START: Duration = Duration::from_secs(120);
/// The least a check gets once its server is up, however long the start took.
const MIN_CHECK_WAIT: Duration = Duration::from_millis(250);
/// Crashes within this window count towards the backoff; this many keep the server off.
const CRASH_WINDOW: Duration = Duration::from_secs(600);
const MAX_CRASHES: usize = 5;
const FIRST_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// stderr lines kept per server.
const STDERR_LINES: usize = 20;

/// One check after an edit.
pub struct CheckRequest<'a> {
    /// The file the tool changed (absolute).
    pub path: &'a Path,
    /// The session's folder (paths in the report are relative to it).
    pub cwd: &'a Path,
    /// The session runs in `auto` mode: every workspace is trusted.
    pub trust_all: bool,
    /// The file did not exist before.
    pub created: bool,
    /// Ends the wait (the turn was stopped or steered).
    pub cancel: CancellationToken,
}

/// The program a language's server runs as.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Resolved {
    name: String,
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

enum SlotState {
    Idle,
    Starting { since: Instant, name: String },
    Running(Arc<Server>),
    /// `retry_at: None`: off until the settings change.
    Failed { reason: String, retry_at: Option<Instant> },
}

struct Slot {
    lang: Lang,
    root: PathBuf,
    state: Mutex<SlotState>,
    /// Bumped whenever `state` changes.
    changed: watch::Sender<u64>,
    last_used: Mutex<Instant>,
    /// Checks waiting on this slot's server: never idle while one runs, however long it takes.
    checks: AtomicUsize,
    crashes: Mutex<VecDeque<Instant>>,
    /// The program it was started with (a settings change to it stops the server).
    resolved: Mutex<Option<Resolved>>,
    started_wall: Mutex<Option<SystemTime>>,
}

/// A check in progress on a slot (`Slot::busy`).
struct Busy(Arc<Slot>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.touch();
        self.0.checks.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Slot {
    fn set(&self, state: SlotState) {
        *lock(&self.state) = state;
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn touch(&self) {
        *lock(&self.last_used) = Instant::now();
    }

    /// Marks a check in progress until the guard drops (then the slot counts as just used).
    fn busy(self: &Arc<Self>) -> Busy {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.touch();
        Busy(self.clone())
    }

    fn idle_for(&self, idle: Duration) -> bool {
        self.checks.load(Ordering::SeqCst) == 0 && lock(&self.last_used).elapsed() >= idle
    }

    fn running(&self) -> Option<Arc<Server>> {
        match &*lock(&self.state) {
            SlotState::Running(s) => Some(s.clone()),
            _ => None,
        }
    }

    /// Counts a crash and says when to try again (`None`: not before the settings change).
    fn crashed(&self) -> Option<Instant> {
        let now = Instant::now();
        let mut c = lock(&self.crashes);
        c.push_back(now);
        while c.front().is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW) {
            c.pop_front();
        }
        if c.len() >= MAX_CRASHES {
            return None;
        }
        let factor = 1u32 << (c.len().saturating_sub(1)).min(16);
        Some(now + (FIRST_BACKOFF * factor).min(MAX_BACKOFF))
    }
}

enum Wait {
    Loading { since: Instant, name: String },
    Unavailable(String),
    Cancelled,
}

struct Inner {
    config: Mutex<LspConfig>,
    shell: Mutex<ShellConfig>,
    slots: Mutex<HashMap<(Lang, PathBuf), Arc<Slot>>>,
    /// Overrides `idle_minutes` (tests).
    idle_override: Mutex<Option<Duration>>,
    reaper: AtomicBool,
    /// Wakes the idle reaper early (the idle time changed).
    reaper_wake: Arc<tokio::sync::Notify>,
    stop: CancellationToken,
    /// One [`LspManager::make_room`] at a time: two starts must not both count the other.
    room: Mutex<()>,
}

/// The daemon's language servers. Cheap to clone.
#[derive(Clone)]
pub struct LspManager {
    inner: Arc<Inner>,
}

impl LspManager {
    pub fn new(config: LspConfig, shell: ShellConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: Mutex::new(config),
                shell: Mutex::new(shell),
                slots: Mutex::default(),
                idle_override: Mutex::new(None),
                reaper: AtomicBool::new(false),
                reaper_wake: Arc::new(tokio::sync::Notify::new()),
                stop: CancellationToken::new(),
                room: Mutex::new(()),
            }),
        }
    }

    pub fn config(&self) -> LspConfig {
        lock(&self.inner.config).clone()
    }

    /// Stops idle servers after `idle` instead of `[lsp] idle_minutes`.
    pub fn set_idle_timeout(&self, idle: Duration) {
        *lock(&self.inner.idle_override) = Some(idle);
        self.inner.reaper_wake.notify_one();
    }

    /// New settings: servers whose program changed, whose language was switched off, or whose
    /// folder is no longer trusted stop (and every server when LSP was switched off); servers that
    /// failed may start again.
    pub fn set_config(&self, config: LspConfig, shell: ShellConfig) {
        *lock(&self.inner.shell) = shell;
        let old = std::mem::replace(&mut *lock(&self.inner.config), config.clone());
        if old == config {
            return;
        }
        self.inner.reaper_wake.notify_one();
        let slots: Vec<Arc<Slot>> = lock(&self.inner.slots).values().cloned().collect();
        for slot in slots {
            let resolved = resolve(slot.lang, &config);
            let keep = config.enabled
                && resolved.is_some()
                && *lock(&slot.resolved) == resolved
                && (old.trusted_dirs == config.trusted_dirs || trusted(&slot.root, &config));
            if keep {
                if matches!(&*lock(&slot.state), SlotState::Failed { .. }) {
                    lock(&slot.crashes).clear();
                    slot.set(SlotState::Idle);
                }
                continue;
            }
            lock(&slot.crashes).clear();
            self.stop_slot(&slot);
        }
    }

    /// A session that does not trust every folder (not in `auto` mode) works in the untrusted
    /// workspace of `slot`: a server there was started for an `auto` session, and must not go on
    /// running the project's code (build scripts on its file watcher's changes) for this one. It
    /// stops; the next `auto` session's edit starts it again.
    fn stop_untrusted(&self, slot: &Arc<Slot>) {
        if matches!(&*lock(&slot.state), SlotState::Running(_) | SlotState::Starting { .. }) {
            tracing::info!(language = slot.lang.key(), root = %slot.root.display(), "stopping a language server in an untrusted folder");
            self.stop_slot(slot);
        }
    }

    /// Stops the slot's server in the background and leaves it idle.
    fn stop_slot(&self, slot: &Arc<Slot>) {
        let server = slot.running();
        slot.set(SlotState::Idle);
        if let Some(server) = server {
            tokio::spawn(async move { server.stop().await });
        }
    }

    /// Stops every server (daemon shutdown, `codado upgrade`).
    pub async fn shutdown(&self) {
        self.inner.stop.cancel();
        let slots: Vec<Arc<Slot>> = lock(&self.inner.slots).drain().map(|(_, s)| s).collect();
        let servers: Vec<Arc<Server>> = slots.iter().filter_map(|s| s.running()).collect();
        for s in &slots {
            s.set(SlotState::Idle);
        }
        futures::future::join_all(servers.iter().map(|s| s.stop())).await;
    }

    /// Checks `req.path` after an edit. `None` when there is nothing to say: LSP is off, the file's
    /// language has no server here, or the wait was cancelled.
    pub async fn check(&self, req: CheckRequest<'_>) -> Option<Report> {
        let config = self.config();
        let (lang, slot, resolved, language_id) = self.prepare(req.path, req.cwd, &config)?;
        if !(req.trust_all || trusted(&slot.root, &config)) {
            self.stop_untrusted(&slot);
            let mut r = Report::bare(&resolved.name, lang, &slot.root, req.path, Status::Untrusted, None);
            r.trust = trust_folder(&slot.root);
            if r.trust.is_none() {
                r.detail = Some(format!(
                    "its folder {} is your home folder, a folder above it or a drive root, which codado does not offer to trust",
                    slot.root.display()
                ));
            }
            return Some(r);
        }
        let text = read_small(req.path)?;
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_millis(config.wait_ms);
        self.start_reaper();
        let _busy = slot.busy();
        let bare = |status, detail| Report::bare(&resolved.name, lang, &slot.root, req.path, status, detail);
        let server = match self.ensure(&slot, &resolved, deadline, &req.cancel).await {
            Ok(s) => s,
            Err(Wait::Cancelled) => return None,
            Err(Wait::Unavailable(reason)) => return Some(bare(Status::Unavailable, Some(reason))),
            Err(Wait::Loading { since, name }) => {
                let mut r = Report::bare(&name, lang, &slot.root, req.path, Status::Loading, Some("starting".to_owned()));
                r.loading_secs = since.elapsed().as_secs();
                r.elapsed_ms = t0.elapsed().as_millis() as u64;
                return Some(r);
            }
        };
        let wait = deadline.saturating_duration_since(Instant::now()).max(MIN_CHECK_WAIT);
        let opts = CheckOpts { wait, created: req.created, cancel: req.cancel.clone() };
        let outcome = server.check(req.path, &text, language_id, &opts).await?;
        slot.touch();
        let mut report = bare(outcome.status, outcome.detail);
        report.server = server.name.clone();
        report.items = outcome.items;
        report.others = outcome.others;
        report.elapsed_ms = t0.elapsed().as_millis() as u64;
        report.loading_secs = server.started_at.elapsed().as_secs();
        Some(report)
    }

    /// Warm-up after a read: starts the file's server in the background (if it is not running)
    /// and opens the file on it. Does nothing where a check would do nothing.
    pub fn warm(&self, path: &Path, cwd: &Path, trust_all: bool) {
        let config = self.config();
        let Some((_, slot, resolved, language_id)) = self.prepare(path, cwd, &config) else { return };
        if !(trust_all || trusted(&slot.root, &config)) {
            self.stop_untrusted(&slot);
            return;
        }
        self.start_reaper();
        slot.touch();
        let this = self.clone();
        let path = path.to_path_buf();
        tokio::spawn(async move {
            let cancel = this.inner.stop.child_token();
            let Ok(server) = this.ensure(&slot, &resolved, Instant::now() + WARM_START, &cancel).await else { return };
            let Some(text) = tokio::task::spawn_blocking({
                let p = path.clone();
                move || read_small(&p)
            })
            .await
            .ok()
            .flatten() else {
                return;
            };
            server.open(&path, &text, language_id).await;
        });
    }

    /// The language, slot and program for `path`, when LSP applies to it.
    fn prepare(&self, path: &Path, cwd: &Path, config: &LspConfig) -> Option<(Lang, Arc<Slot>, Resolved, &'static str)> {
        if !config.enabled {
            return None;
        }
        let (lang, language_id) = Lang::of_path(path)?;
        let resolved = resolve(lang, config)?;
        let root = lang.find_root(path, cwd);
        let slot = {
            let mut slots = lock(&self.inner.slots);
            slots
                .entry((lang, key_of(&root)))
                .or_insert_with(|| {
                    Arc::new(Slot {
                        lang,
                        root: root.clone(),
                        state: Mutex::new(SlotState::Idle),
                        changed: watch::channel(0).0,
                        last_used: Mutex::new(Instant::now()),
                        checks: AtomicUsize::new(0),
                        crashes: Mutex::default(),
                        resolved: Mutex::new(None),
                        started_wall: Mutex::new(None),
                    })
                })
                .clone()
        };
        Some((lang, slot, resolved, language_id))
    }

    /// The slot's running server, starting it if need be, waiting for it until `deadline`.
    async fn ensure(&self, slot: &Arc<Slot>, resolved: &Resolved, deadline: Instant, cancel: &CancellationToken) -> Result<Arc<Server>, Wait> {
        let mut rx = slot.changed.subscribe();
        // A start this wait saw stopped (to stay within `max_servers`, a settings change) is not
        // made again: two waits would take each other's place in turn.
        let mut started = false;
        loop {
            rx.borrow_and_update();
            {
                let mut state = lock(&slot.state);
                match &*state {
                    SlotState::Running(s) if !s.is_closed() => return Ok(s.clone()),
                    SlotState::Running(s) => {
                        // It died and the monitor has not noticed yet.
                        let reason = s.end_reason();
                        let retry_at = slot.crashed();
                        *state = SlotState::Failed { reason, retry_at };
                        continue;
                    }
                    SlotState::Starting { .. } => started = true,
                    SlotState::Failed { retry_at: Some(t), .. } if Instant::now() >= *t => {
                        *state = SlotState::Starting { since: Instant::now(), name: resolved.name.clone() };
                        drop(state);
                        started = true;
                        self.spawn_start(slot.clone(), resolved.clone());
                    }
                    SlotState::Failed { reason, .. } => return Err(Wait::Unavailable(reason.clone())),
                    SlotState::Idle if started => {
                        return Err(Wait::Unavailable(format!(
                            "{} was stopped while it started (more language servers were wanted at once than [lsp] max_servers allows, or the settings or the folder's trust changed)",
                            resolved.name
                        )));
                    }
                    SlotState::Idle => {
                        *state = SlotState::Starting { since: Instant::now(), name: resolved.name.clone() };
                        drop(state);
                        started = true;
                        self.spawn_start(slot.clone(), resolved.clone());
                    }
                }
            }
            tokio::select! {
                _ = rx.changed() => {}
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                    return match &*lock(&slot.state) {
                        SlotState::Running(s) if !s.is_closed() => Ok(s.clone()),
                        SlotState::Starting { since, name } => Err(Wait::Loading { since: *since, name: name.clone() }),
                        SlotState::Failed { reason, .. } => Err(Wait::Unavailable(reason.clone())),
                        _ => Err(Wait::Loading { since: Instant::now(), name: resolved.name.clone() }),
                    };
                }
                _ = cancel.cancelled() => return Err(Wait::Cancelled),
            }
        }
    }

    fn spawn_start(&self, slot: Arc<Slot>, resolved: Resolved) {
        let this = self.clone();
        tokio::spawn(async move {
            this.make_room(&slot);
            if !matches!(&*lock(&slot.state), SlotState::Starting { .. }) {
                // Another start took its place meanwhile (or it was stopped): nothing to launch.
                return;
            }
            *lock(&slot.resolved) = Some(resolved.clone());
            match this.launch(&slot, &resolved).await {
                Ok(server) => {
                    let server = Arc::new(server);
                    *lock(&slot.started_wall) = Some(SystemTime::now());
                    // A stop (settings change, shutdown) while it started wins.
                    let still_wanted = matches!(&*lock(&slot.state), SlotState::Starting { .. }) && !this.inner.stop.is_cancelled();
                    if !still_wanted {
                        server.stop().await;
                        return;
                    }
                    slot.set(SlotState::Running(server.clone()));
                    this.monitor(slot.clone(), server);
                    // Within the cap again, should it have changed while this one started.
                    this.make_room(&slot);
                }
                Err(reason) => {
                    tracing::warn!(language = slot.lang.key(), root = %slot.root.display(), "language server did not start: {reason}");
                    let retry_at = slot.crashed();
                    if matches!(&*lock(&slot.state), SlotState::Starting { .. }) {
                        slot.set(SlotState::Failed { reason, retry_at });
                    }
                }
            }
        });
    }

    /// Notices a server that ended without being asked to.
    fn monitor(&self, slot: Arc<Slot>, server: Arc<Server>) {
        tokio::spawn(async move {
            server.closed().await;
            let mut state = lock(&slot.state);
            if let SlotState::Running(s) = &*state
                && Arc::ptr_eq(s, &server)
            {
                let reason = server.end_reason();
                tracing::warn!(language = slot.lang.key(), root = %slot.root.display(), "language server stopped: {reason}");
                let retry_at = slot.crashed();
                *state = SlotState::Failed { reason, retry_at };
                drop(state);
                slot.changed.send_modify(|n| *n = n.wrapping_add(1));
            }
        });
    }

    /// Below the cap on servers, counting those still starting (their processes run already): the
    /// least recently used other one stops if need be.
    fn make_room(&self, starting: &Arc<Slot>) {
        let _one = lock(&self.inner.room);
        let max = lock(&self.inner.config).max_servers.max(1);
        let slots: Vec<Arc<Slot>> = lock(&self.inner.slots).values().cloned().collect();
        let mut running: Vec<(Instant, Arc<Slot>)> = slots
            .into_iter()
            .filter(|s| !Arc::ptr_eq(s, starting) && matches!(&*lock(&s.state), SlotState::Running(_) | SlotState::Starting { .. }))
            .map(|s| {
                let used = *lock(&s.last_used);
                (used, s)
            })
            .collect();
        // A server a check is waiting on goes last.
        running.sort_by_key(|(t, s)| (s.checks.load(Ordering::SeqCst) > 0, *t));
        let excess = (running.len() + 1).saturating_sub(max);
        for (_, slot) in running.into_iter().take(excess) {
            tracing::info!(language = slot.lang.key(), root = %slot.root.display(), "stopping the least recently used language server");
            self.stop_slot(&slot);
        }
    }

    /// Spawns the program and runs `initialize`.
    async fn launch(&self, slot: &Slot, r: &Resolved) -> Result<Server, String> {
        let shell = lock(&self.inner.shell).clone();
        let removals = crate::childenv::removals(&shell);
        let crate::process::Piped { mut child, tree } =
            crate::process::spawn_piped(&r.program, &r.args, &slot.root, &removals, &server_env(r)).map_err(|e| format!("{}: {e}", r.name))?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            tree.kill();
            return Err(format!("{}: no pipes to the server", r.name));
        };
        let pid = tree.pid();
        let lines: Arc<Mutex<VecDeque<String>>> = Arc::default();
        tokio::spawn({
            let lines = lines.clone();
            async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let mut l = lock(&lines);
                    if l.len() == STDERR_LINES {
                        l.pop_front();
                    }
                    l.push_back(line.chars().take(300).collect());
                }
            }
        });
        let exited = CancellationToken::new();
        let exit_status: Arc<Mutex<Option<String>>> = Arc::default();
        tokio::spawn({
            let (exited, exit_status) = (exited.clone(), exit_status.clone());
            async move {
                let text = match child.wait().await {
                    Ok(s) => match s.code() {
                        Some(code) => format!("exited with code {code}"),
                        None => "was killed".to_owned(),
                    },
                    Err(e) => format!("could not be waited for ({e})"),
                };
                *lock(&exit_status) = Some(text);
                exited.cancel();
            }
        });
        let process = Process { tree, pid, stderr: lines, exited, exit_status };
        Server::start(slot.lang, &r.name, &slot.root, BufReader::new(stdout), stdin, Some(process)).await
    }

    fn start_reaper(&self) {
        if self.inner.reaper.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(&self.inner);
        let stop = self.inner.stop.clone();
        let wake = self.inner.reaper_wake.clone();
        tokio::spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else { return };
                let idle = lock(&inner.idle_override)
                    .unwrap_or_else(|| Duration::from_secs(lock(&inner.config).idle_minutes.max(1) * 60));
                let period = (idle / 2).clamp(Duration::from_millis(50), Duration::from_secs(30));
                let this = LspManager { inner };
                let slots: Vec<Arc<Slot>> = lock(&this.inner.slots).values().cloned().collect();
                for slot in slots {
                    if slot.running().is_some() && slot.idle_for(idle) {
                        tracing::info!(language = slot.lang.key(), root = %slot.root.display(), "stopping an idle language server");
                        this.stop_slot(&slot);
                    }
                }
                drop(this);
                tokio::select! {
                    _ = tokio::time::sleep(period) => {}
                    _ = wake.notified() => {}
                    _ = stop.cancelled() => return,
                }
            }
        });
    }

    /// For Settings › Language servers (`lsp_status`).
    pub fn status(&self) -> LspStatusResult {
        let config = self.config();
        let slots: Vec<Arc<Slot>> = lock(&self.inner.slots).values().cloned().collect();
        let languages = Lang::ALL
            .into_iter()
            .map(|lang| {
                let entry = config.servers.get(lang.key()).cloned().unwrap_or_default();
                let found = resolve(lang, &LspConfig { enabled: true, ..config.clone() });
                let (server, command) = match &found {
                    Some(r) => (r.name.clone(), std::iter::once(r.program.display().to_string()).chain(r.args.iter().cloned()).collect()),
                    None if !entry.command.is_empty() => (program_name(&entry.command[0]), entry.command.clone()),
                    None => {
                        let c = lang.candidates()[0];
                        (c.name.to_owned(), std::iter::once(c.program.to_owned()).chain(c.args.iter().map(|a| (*a).to_owned())).collect())
                    }
                };
                let mut servers: Vec<LspServerStatus> = slots
                    .iter()
                    .filter(|s| s.lang == lang)
                    .filter_map(|s| {
                        let started_at = lock(&s.started_wall).and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
                        let (state, pid, detail, open_files) = match &*lock(&s.state) {
                            SlotState::Idle => return None,
                            SlotState::Starting { .. } => ("starting", None, None, 0),
                            SlotState::Running(srv) => {
                                let busy = srv.busy_detail();
                                let state = if !srv.is_ready() || busy.is_some() { "loading" } else { "running" };
                                (state, srv.pid(), busy, srv.open_docs())
                            }
                            SlotState::Failed { reason, .. } => ("failed", None, Some(reason.clone()), 0),
                        };
                        Some(LspServerStatus { root: s.root.display().to_string(), state: state.to_owned(), pid, started_at, detail, open_files })
                    })
                    .collect();
                servers.sort_by(|a, b| a.root.cmp(&b.root));
                LspLanguageStatus {
                    language: lang.key().to_owned(),
                    label: lang.label().to_owned(),
                    enabled: entry.enabled,
                    server,
                    command,
                    path: found.map(|r| r.program.display().to_string()),
                    install_hint: lang.install_hint().to_owned(),
                    servers,
                }
            })
            .collect();
        LspStatusResult { enabled: config.enabled, languages }
    }
}

fn program_name(program: &str) -> String {
    Path::new(program).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| program.to_owned())
}

/// The program `lang`'s server runs as: the configured command, else the first built-in
/// candidate found on PATH. `None` when the language is off or nothing is installed.
fn resolve(lang: Lang, config: &LspConfig) -> Option<Resolved> {
    let entry = config.servers.get(lang.key());
    if entry.is_some_and(|e| !e.enabled) {
        return None;
    }
    let env: Vec<(String, String)> = entry.map(|e| e.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    if let Some(cmd) = entry.map(|e| &e.command).filter(|c| !c.is_empty()) {
        let program = find_program(&cmd[0])?;
        return Some(Resolved { name: program_name(&cmd[0]), program, args: cmd[1..].to_vec(), env });
    }
    lang.candidates().iter().find_map(|c| {
        Some(Resolved {
            name: c.name.to_owned(),
            program: find_program(c.program)?,
            args: c.args.iter().map(|a| (*a).to_owned()).collect(),
            env: env.clone(),
        })
    })
}

/// The variables added to a server's environment: the configured ones, then (Windows) codado's
/// own, last so they win. `NoDefaultCurrentDirectoryInExePath` keeps Windows from looking for a
/// program named without a path in the current folder first: a server runs in the project's
/// folder, and a `cargo.exe` or `node.exe` placed there would otherwise run instead of the real one
/// when the server (or `cmd.exe` under it) starts a tool by name.
fn server_env(r: &Resolved) -> Vec<(String, String)> {
    let mut env = r.env.clone();
    if cfg!(windows) {
        env.retain(|(k, _)| !k.eq_ignore_ascii_case("NoDefaultCurrentDirectoryInExePath"));
        env.push(("NoDefaultCurrentDirectoryInExePath".to_owned(), "1".to_owned()));
    }
    env
}

/// Whether `root` lies inside one of the trusted folders. An entry naming the home folder, a
/// folder above it or a drive root (set by hand: settings refuse one) trusts nothing.
fn trusted(root: &Path, config: &LspConfig) -> bool {
    let root = real_path(root);
    config
        .trusted_dirs
        .iter()
        .map(|d| Path::new(d.trim()))
        .filter(|d| !d.as_os_str().is_empty() && !crate::gitcmd::is_home_or_above(d))
        .any(|d| is_within(&root, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_is_by_folder() {
        let t = tempfile::tempdir().unwrap();
        let ws = t.path().join("ws");
        std::fs::create_dir_all(ws.join("inner")).unwrap();
        let mut c = LspConfig::default();
        assert!(!trusted(&ws, &c));
        c.trusted_dirs = vec![ws.display().to_string()];
        assert!(trusted(&ws, &c));
        assert!(trusted(&ws.join("inner"), &c));
        assert!(!trusted(t.path(), &c), "a parent of a trusted folder is not trusted");
        c.trusted_dirs = vec![format!("{}2", ws.display())];
        assert!(!trusted(&ws, &c), "a sibling whose name starts the same is not trusted");
        // A drive root or the home folder trusts nothing, even set by hand.
        let root = ws.ancestors().last().unwrap().display().to_string();
        c.trusted_dirs = vec![root];
        assert!(!trusted(&ws, &c));
        if let Some(home) = crate::access::home_dir() {
            c.trusted_dirs = vec![home.display().to_string()];
            assert!(!trusted(&home.join("projects").join("app"), &c));
        }
    }

    fn slot(root: &str, state: SlotState, used: Instant) -> Arc<Slot> {
        Arc::new(Slot {
            lang: Lang::Rust,
            root: PathBuf::from(root),
            state: Mutex::new(state),
            changed: watch::channel(0).0,
            last_used: Mutex::new(used),
            checks: AtomicUsize::new(0),
            crashes: Mutex::default(),
            resolved: Mutex::new(None),
            started_wall: Mutex::new(None),
        })
    }

    #[test]
    fn servers_still_starting_count_toward_the_cap() {
        let m = LspManager::new(LspConfig { max_servers: 2, ..LspConfig::default() }, ShellConfig::default());
        let now = Instant::now();
        let starting = |name: &str| SlotState::Starting { since: now, name: name.into() };
        // Three starting at once, oldest use first; a fourth wants to start.
        let slots: Vec<Arc<Slot>> = (0..3).map(|i| slot(&format!("r{i}"), starting("ra"), now - Duration::from_secs(10 - i))).collect();
        for s in &slots {
            lock(&m.inner.slots).insert((s.lang, s.root.clone()), s.clone());
        }
        let fourth = slot("r3", starting("ra"), now);
        lock(&m.inner.slots).insert((fourth.lang, fourth.root.clone()), fourth.clone());
        m.make_room(&fourth);
        let states: Vec<bool> = slots.iter().map(|s| matches!(&*lock(&s.state), SlotState::Idle)).collect();
        assert_eq!(states, [true, true, false], "the two least recently used starts stop");
        assert!(matches!(&*lock(&fourth.state), SlotState::Starting { .. }));
        // A check waiting on a server keeps it, even when it is the oldest.
        *lock(&slots[0].state) = starting("ra");
        slots[0].checks.store(1, Ordering::SeqCst);
        m.make_room(&fourth);
        assert!(matches!(&*lock(&slots[0].state), SlotState::Starting { .. }));
        assert!(matches!(&*lock(&slots[2].state), SlotState::Idle));
    }

    #[test]
    fn backoff_doubles_and_gives_up() {
        let slot = slot("x", SlotState::Idle, Instant::now());
        let now = Instant::now();
        let waits: Vec<Option<Duration>> = (0..5).map(|_| slot.crashed().map(|t| t.duration_since(now))).collect();
        assert!(waits[0].unwrap() >= FIRST_BACKOFF && waits[0].unwrap() < FIRST_BACKOFF * 2);
        assert!(waits[1].unwrap() >= FIRST_BACKOFF * 2);
        assert!(waits[3].unwrap() >= FIRST_BACKOFF * 8);
        assert_eq!(waits[4], None, "the fifth crash in ten minutes keeps it off");
    }

    #[test]
    fn on_windows_a_server_never_finds_programs_in_the_projects_folder_first() {
        let r = Resolved {
            name: "ra".into(),
            program: PathBuf::from("ra"),
            args: Vec::new(),
            env: vec![("RA_LOG".into(), "error".into()), ("nodefaultcurrentdirectoryinexepath".into(), "".into())],
        };
        let env = server_env(&r);
        assert_eq!(env[0], ("RA_LOG".to_owned(), "error".to_owned()));
        if cfg!(windows) {
            assert_eq!(env.len(), 2, "{env:?}");
            assert_eq!(env[1], ("NoDefaultCurrentDirectoryInExePath".to_owned(), "1".to_owned()), "set last, over a configured one");
        } else {
            assert_eq!(env, r.env);
        }
    }

    #[test]
    fn a_language_switched_off_or_missing_resolves_to_nothing() {
        let mut c = LspConfig::default();
        c.servers.insert("rust".into(), codado_core::config::LspServerConfig { enabled: false, ..Default::default() });
        assert!(resolve(Lang::Rust, &c).is_none());
        c.servers.insert(
            "go".into(),
            codado_core::config::LspServerConfig { command: vec!["no-such-gopls-xyz".into()], ..Default::default() },
        );
        assert!(resolve(Lang::Go, &c).is_none());
    }
}
