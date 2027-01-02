//! Daemon lifecycle and management commands: `daemon`, `sessions`, `stop`, `upgrade`.

use crate::cli::{DaemonArgs, ForkArgs, SessionsArgs, StopArgs};
use crate::fmt;
use anyhow::Context;
use codado_client::{Client, ClientError, ConnectOptions, read_daemon_info};
use codado_core::paths;
use codado_core::protocol::{DaemonInfo, ShutdownMode};
use codado_core::{Session, SessionStatus};
use codado_daemon::{Daemon, DaemonOptions};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;
use tokio::time::Instant;

/// A replacing daemon waits for the old one to hand off (up to its 20 s grace period).
const REPLACE_TIMEOUT: Duration = Duration::from_secs(90);
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// The daemon's single-instance lock in the data directory.
const DAEMON_LOCK: &str = "daemon.lock";

fn probe_options(name: &str) -> ConnectOptions {
    ConnectOptions {
        client_name: name.into(),
        spawn_exe: None,
        request_timeout: Duration::from_secs(10),
        auto_reconnect: false,
        ..ConnectOptions::default()
    }
}

/// What answers (or does not) for the daemon of this data directory.
enum Probe {
    Running(Client),
    NotRunning,
    /// A daemon holds the single-instance lock but did not answer: hung, suspended, or still
    /// starting (the lock is taken before daemon.json is written).
    Unresponsive { info: Option<DaemonInfo>, why: String },
}

/// Connects to the running daemon without starting one.
async fn probe(name: &str) -> anyhow::Result<Probe> {
    match Client::connect(probe_options(name)).await {
        Ok((client, _events)) => Ok(Probe::Running(client)),
        Err(ClientError::Connect(why)) if daemon_lock_held(&paths::data_dir()) => {
            Ok(Probe::Unresponsive { info: read_daemon_info(&paths::daemon_info_path()).ok(), why })
        }
        Err(ClientError::Connect(_)) => Ok(Probe::NotRunning),
        Err(e) => Err(e).context("connecting to the daemon"),
    }
}

/// Whether a daemon holds `<data_dir>/daemon.lock`, which every daemon keeps locked for its
/// whole life. Finding out takes the lock when it is free; dropping the file releases it again.
fn daemon_lock_held(data_dir: &Path) -> bool {
    let path = data_dir.join(DAEMON_LOCK);
    let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(&path) else { return false };
    matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

/// The daemon's version string for display: it comes from `daemon.json` or the daemon's reply,
/// so control characters in it are shown instead of acted on by the terminal.
fn version(info: &DaemonInfo) -> std::borrow::Cow<'_, str> {
    fmt::sanitize_line(&info.version)
}

fn unresponsive_error(info: Option<&DaemonInfo>, why: &str) -> anyhow::Error {
    match info {
        Some(info) => anyhow::anyhow!(
            "a codado daemon (pid {}) holds the lock but does not answer ({why}); `codado stop --now` terminates it",
            info.pid
        ),
        None => anyhow::anyhow!(
            "a codado daemon holds the lock but has not written daemon.json yet ({why}); it may still be starting, try again in a moment"
        ),
    }
}

/// `stop --now` for a daemon that does not answer: terminates the process daemon.json names once
/// it is confirmed to be a codado process, then waits for the lock to be released.
async fn terminate_unresponsive(info: Option<DaemonInfo>, why: &str) -> anyhow::Result<ExitCode> {
    let Some(info) = info else { return Err(unresponsive_error(None, why)) };
    let pid = info.pid;
    let image = process::image_name(pid);
    let is_codado = image.as_deref().is_some_and(|n| n.to_ascii_lowercase().starts_with("codado"));
    if pid == std::process::id() || !is_codado {
        anyhow::bail!(
            "a codado daemon holds the lock but does not answer ({why}), and daemon.json names pid {pid}, which is not a running codado process ({}); not terminating it",
            image.as_deref().unwrap_or("no such process")
        );
    }
    process::terminate(pid).with_context(|| format!("terminating the unresponsive daemon (pid {pid})"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while daemon_lock_held(&paths::data_dir()) {
        if Instant::now() >= deadline {
            anyhow::bail!("the daemon (pid {pid}) still holds the lock 10s after it was terminated");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let info_path = paths::daemon_info_path();
    if read_daemon_info(&info_path).is_ok_and(|current| current.pid == pid) {
        let _ = std::fs::remove_file(&info_path);
    }
    println!("daemon (pid {pid}) did not answer; terminated it");
    Ok(ExitCode::SUCCESS)
}

/// Process lookup and termination for `stop --now` on an unresponsive daemon.
#[cfg(windows)]
mod process {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        QueryFullProcessImageNameW, TerminateProcess,
    };

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a process handle opened by `open` and closed only here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    fn open(pid: u32, access: u32) -> Option<Handle> {
        // SAFETY: plain FFI call; a null handle means no such process or no access.
        let h = unsafe { OpenProcess(access, 0, pid) };
        (!h.is_null()).then_some(Handle(h))
    }

    /// The executable's file name, while the process runs.
    pub fn image_name(pid: u32) -> Option<String> {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut code = 0u32;
        // SAFETY: `h` has query access and `code` is a valid out pointer.
        if unsafe { GetExitCodeProcess(h.0, &mut code) } == 0 || code != STILL_ACTIVE as u32 {
            return None;
        }
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` UTF-16 units and the call writes at most that many.
        if unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned())
    }

    pub fn terminate(pid: u32) -> std::io::Result<()> {
        let h = open(pid, PROCESS_TERMINATE).ok_or_else(std::io::Error::last_os_error)?;
        // SAFETY: `h` was opened with PROCESS_TERMINATE access.
        if unsafe { TerminateProcess(h.0, 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(unix)]
mod process {
    use std::process::Command;

    /// The executable's file name, while the process runs.
    pub fn image_name(pid: u32) -> Option<String> {
        // Linux: the full name from the executable link. `ps -o comm=` gives the kernel's comm,
        // cut to 15 characters (`codado-22dea00-18ed…` would read `codado-22dea00-`).
        #[cfg(target_os = "linux")]
        if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
            let name = exe.file_name()?.to_string_lossy().into_owned();
            // A binary replaced since it started (an upgrade) reads "<name> (deleted)".
            return Some(name.strip_suffix(" (deleted)").unwrap_or(&name).to_owned());
        }
        let out = Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let comm = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let name = std::path::Path::new(&comm).file_name()?.to_string_lossy().into_owned();
        (!name.is_empty()).then_some(name)
    }

    pub fn terminate(pid: u32) -> std::io::Result<()> {
        let status = Command::new("kill").args(["-KILL", &pid.to_string()]).status()?;
        if status.success() { Ok(()) } else { Err(std::io::Error::other(format!("kill exited with {status}"))) }
    }
}

#[cfg(not(any(windows, unix)))]
mod process {
    pub fn image_name(_pid: u32) -> Option<String> {
        None
    }

    pub fn terminate(_pid: u32) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

async fn port_open(port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(1), tokio::net::TcpStream::connect(("127.0.0.1", port))).await,
        Ok(Ok(_))
    )
}

/// Spawns `exe args` detached and waits until it has written daemon.json with its own pid and
/// accepts connections.
async fn start_detached(exe: &Path, args: &[String], timeout: Duration) -> anyhow::Result<DaemonInfo> {
    let info_path = paths::daemon_info_path();
    let (spawn_exe, spawn_args) = (exe.to_path_buf(), args.to_vec());
    let mut child = tokio::task::spawn_blocking(move || codado_client::spawn::spawn_daemon(&spawn_exe, &spawn_args))
        .await
        .context("daemon spawn task failed")?
        .with_context(|| format!("cannot start `{} {}`", exe.display(), args.join(" ")))?;
    let pid = child.id();
    let deadline = Instant::now() + timeout;
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(info) = read_daemon_info(&info_path)
            && info.pid == pid
            && port_open(info.port).await
        {
            return Ok(info);
        }
        if let Ok(Some(status)) = child.try_wait() {
            anyhow::bail!(
                "the daemon exited ({status}) before it was ready; see the logs in {}",
                paths::log_dir().display()
            );
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "the daemon (pid {pid}) was not ready after {}s; see the logs in {}",
                timeout.as_secs(),
                paths::log_dir().display()
            );
        }
    }
}

/// True once the daemon described by `info` no longer runs (or was replaced).
async fn daemon_gone(info: &DaemonInfo) -> bool {
    match read_daemon_info(&paths::daemon_info_path()) {
        Ok(current) if current.pid == info.pid => !port_open(info.port).await,
        _ => true,
    }
}

async fn wait_gone(info: &DaemonInfo, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if daemon_gone(info).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    daemon_gone(info).await
}

pub async fn daemon_detach(args: &DaemonArgs) -> anyhow::Result<ExitCode> {
    let exe = std::env::current_exe().context("cannot locate the codado executable")?;
    match probe("codado-daemon-detach").await? {
        Probe::Running(client) if !args.replace => {
            let info = client.daemon_info();
            println!("daemon already running (pid {}, port {}, v{})", info.pid, info.port, version(&info));
            return Ok(ExitCode::SUCCESS);
        }
        // A new daemon could neither take the lock nor ask this one to hand off.
        Probe::Unresponsive { info, why } => return Err(unresponsive_error(info.as_ref(), &why)),
        Probe::Running(_) | Probe::NotRunning => {}
    }
    let mut spawn_args = vec!["daemon".to_owned()];
    if let Some(port) = args.port {
        spawn_args.push("--port".into());
        spawn_args.push(port.to_string());
    }
    if args.replace {
        spawn_args.push("--replace".into());
    }
    let timeout = if args.replace { REPLACE_TIMEOUT } else { START_TIMEOUT };
    let info = start_detached(&exe, &spawn_args, timeout).await?;
    println!("daemon running (pid {}, port {}, v{})", info.pid, info.port, version(&info));
    Ok(ExitCode::SUCCESS)
}

/// Runs the daemon in this process until it shuts down.
pub async fn daemon_foreground(args: &DaemonArgs) -> anyhow::Result<ExitCode> {
    let config_dir = paths::config_dir();
    let config = codado_daemon::config_load::load(&config_dir)
        .with_context(|| format!("loading the configuration from {}", config_dir.display()))?;
    let mut opts = DaemonOptions::new(config, paths::data_dir());
    opts.port = args.port.unwrap_or(0);
    opts.replace = args.replace;
    opts.build = Some(crate::buildinfo::current());
    // On Windows this is the daemon's private copy (`spawn_daemon`): restarting from it keeps the build.
    opts.exe = std::env::current_exe().ok();
    // Logged at start and reported in `hello` (Settings › Daemon shows it).
    opts.app_container = paths::app_container();
    opts.modules.push(std::sync::Arc::new(crate::ssh::SharedSsh { data_dir: opts.data_dir.clone() }));
    let daemon = Daemon::start(opts).await.context("starting the daemon")?;
    let info = daemon.info().clone();
    tracing::info!(pid = info.pid, port = info.port, version = %version(&info), "daemon ready");

    let wait = daemon.wait();
    tokio::pin!(wait);
    tokio::select! {
        result = &mut wait => result?,
        _ = shutdown_signal() => {
            tracing::info!("signal received: handing off running sessions and shutting down");
            request_shutdown(&info).await;
            tokio::select! {
                result = &mut wait => result?,
                _ = shutdown_signal() => tracing::warn!("second signal: exiting immediately"),
            }
        }
    }
    tracing::info!("daemon stopped");
    Ok(ExitCode::SUCCESS)
}

/// Resolves on Ctrl+C (and SIGTERM on Unix). Never resolves when no handler can be installed,
/// e.g. in a detached daemon without a console.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => ctrl_c().await,
        }
    }
    #[cfg(not(unix))]
    ctrl_c().await;
}

/// Ctrl+C; pending forever if the handler cannot be registered (a failed registration must not
/// look like a signal).
pub async fn ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Asks our own daemon to stop through its protocol, so it persists state and marks running
/// sessions for resumption exactly like a handoff.
async fn request_shutdown(info: &DaemonInfo) {
    match Client::connect_to(info.clone(), probe_options("codado-daemon-signal")).await {
        Ok((client, _events)) => {
            if let Err(e) = client.shutdown(ShutdownMode::Handoff).await {
                tracing::warn!("shutdown request failed: {e}");
            }
        }
        Err(e) => tracing::warn!("could not reach the daemon to shut it down: {e}"),
    }
}

pub async fn sessions(args: &SessionsArgs) -> anyhow::Result<ExitCode> {
    let exe = std::env::current_exe().context("cannot locate the codado executable")?;
    let (client, _events) = Client::connect(ConnectOptions {
        client_name: "codado-sessions".into(),
        spawn_exe: Some(exe),
        auto_reconnect: false,
        ..ConnectOptions::default()
    })
    .await
    .context("connecting to the codado daemon")?;
    let sessions = client.list_sessions().await.context("listing sessions")?;
    if args.json {
        // Value-exact, but a title with a C1 or bidirectional control cannot act on a terminal.
        println!("{}", fmt::json_terminal_safe(&serde_json::to_string_pretty(&sessions)?));
    } else {
        print!("{}", format_sessions(&sessions, codado_core::now_ms()));
    }
    Ok(ExitCode::SUCCESS)
}

/// `codado fork`: prints the new session's id.
pub async fn fork(args: &ForkArgs) -> anyhow::Result<ExitCode> {
    use codado_core::protocol::ForkPosition;
    use codado_core::{MessageId, Role, SessionId};
    let exe = std::env::current_exe().context("cannot locate the codado executable")?;
    let (client, _events) = Client::connect(ConnectOptions {
        client_name: "codado-fork".into(),
        spawn_exe: Some(exe),
        auto_reconnect: false,
        ..ConnectOptions::default()
    })
    .await
    .context("connecting to the codado daemon")?;
    let id = SessionId::from(args.session.as_str());
    let message = match &args.message {
        Some(m) => MessageId::from(m.as_str()),
        None => {
            let snap = client.get_session(&id).await.context("reading the session")?;
            let last = snap.messages.iter().rev().find(|m| !m.discarded && (m.role == Role::User || m.finish.is_some()));
            last.map(|m| m.id.clone()).context("the session has nothing to fork yet")?
        }
    };
    let position = if args.before { ForkPosition::Before } else { ForkPosition::After };
    let forked = client.fork_session(&id, &message, position, args.title.clone()).await.context("forking the session")?;
    println!("{}", forked.session.id);
    for file in &forked.changed_files {
        eprintln!("changed later in the original: {file}");
    }
    Ok(ExitCode::SUCCESS)
}

fn status_word(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "idle",
        SessionStatus::Running => "running",
        SessionStatus::AwaitingPermission => "waiting",
        SessionStatus::Error => "error",
        SessionStatus::Interrupted => "interrupted",
        SessionStatus::Unknown => "unknown",
    }
}

/// The `codado sessions` table, most recently updated first.
pub fn format_sessions(sessions: &[Session], now_ms: i64) -> String {
    if sessions.is_empty() {
        return "no sessions\n".into();
    }
    let mut sorted: Vec<&Session> = sessions.iter().collect();
    sorted.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
    let header = ["ID", "TITLE", "MODEL", "STATUS", "MSGS", "UPDATED"].map(String::from);
    let rows: Vec<[String; 6]> = sorted
        .iter()
        .map(|s| {
            let title = if s.title.trim().is_empty() { "(untitled)".to_owned() } else { fmt::one_line(&s.title, 200) };
            [
                fmt::sanitize_line(s.id.as_ref()).into_owned(),
                fmt::truncate_width(&title, 40),
                fmt::sanitize_line(&s.model.to_string()).into_owned(),
                status_word(s.status).to_owned(),
                s.message_count.to_string(),
                fmt::relative_time(s.updated_at, now_ms),
            ]
        })
        .collect();
    let mut widths = header.clone().map(|h| unicode_width::UnicodeWidthStr::width(h.as_str()));
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(unicode_width::UnicodeWidthStr::width(cell.as_str()));
        }
    }
    let mut out = String::new();
    for row in std::iter::once(&header).chain(rows.iter()) {
        let cells: Vec<String> = row
            .iter()
            .zip(widths)
            .enumerate()
            .map(|(i, (cell, w))| if i + 1 == row.len() { cell.clone() } else { fmt::pad(cell, w) })
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
    }
    out
}

pub async fn stop(args: &StopArgs) -> anyhow::Result<ExitCode> {
    let client = match probe("codado-stop").await? {
        Probe::Running(client) => client,
        Probe::NotRunning => {
            println!("no daemon is running");
            return Ok(ExitCode::SUCCESS);
        }
        Probe::Unresponsive { info, why } if args.now => return terminate_unresponsive(info, &why).await,
        Probe::Unresponsive { info, why } => return Err(unresponsive_error(info.as_ref(), &why)),
    };
    let info = client.daemon_info();
    let mode = if args.now { ShutdownMode::Now } else { ShutdownMode::Graceful };
    client.shutdown(mode).await.context("asking the daemon to stop")?;
    drop(client);
    let wait = if args.now { Duration::from_secs(10) } else { Duration::from_secs(5) };
    if wait_gone(&info, wait).await {
        println!("daemon stopped (pid {})", info.pid);
    } else if args.now {
        anyhow::bail!("the daemon (pid {}) is still running after {}s", info.pid, wait.as_secs());
    } else {
        println!("daemon (pid {}) is finishing its running turns and will exit when they are done", info.pid);
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn upgrade() -> anyhow::Result<ExitCode> {
    let exe = std::env::current_exe().context("cannot locate the codado executable")?;
    let old = match probe("codado-upgrade").await? {
        Probe::Running(client) => Some(client.daemon_info()),
        Probe::NotRunning => None,
        Probe::Unresponsive { info, why } => return Err(unresponsive_error(info.as_ref(), &why)),
    };
    let new = start_detached(&exe, &["daemon".to_owned(), "--replace".to_owned()], REPLACE_TIMEOUT).await?;
    match old {
        Some(old) => println!(
            "daemon upgraded: pid {} (v{}) → pid {} (v{}), port {}",
            old.pid,
            version(&old),
            new.pid,
            version(&new),
            new.port
        ),
        None => println!("no daemon was running; started pid {} (v{}), port {}", new.pid, version(&new), new.port),
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::{ModelRef, SessionId};

    fn session(id: &str, title: &str, status: SessionStatus, messages: u64, updated_at: i64) -> Session {
        Session {
            id: SessionId::from(id),
            title: title.into(),
            cwd: "C:\\proj".into(),
            model: ModelRef::new("deepseek", "deepseek-flash"),
            effort: Default::default(),
            permission_mode: Default::default(),
            status,
            created_at: 0,
            updated_at,
            parent_id: None,
            group_id: None,
            tags: vec![],
            meta: serde_json::Value::Null,
            usage: Default::default(),
            message_count: messages,
            queued: vec![],
            todos: vec![],
            last_user_at: None,
            archived_at: None,
        }
    }

    #[test]
    fn lock_probe_tells_a_held_lock_from_a_free_or_missing_one() {
        let dir = std::env::temp_dir().join(format!("codado-lock-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!daemon_lock_held(&dir), "no lock file: no daemon");
        let path = dir.join(DAEMON_LOCK);
        let holder = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).unwrap();
        assert!(!daemon_lock_held(&dir), "a lock file nobody holds (daemon gone)");
        holder.try_lock().unwrap();
        assert!(daemon_lock_held(&dir), "held by a live daemon");
        assert!(daemon_lock_held(&dir), "probing does not steal it");
        drop(holder);
        assert!(!daemon_lock_held(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unresponsive_daemon_message_says_how_to_stop_it() {
        let info = DaemonInfo { pid: 4242, port: 1, token: "t".into(), version: "0".into(), protocol_version: 1, started_at: 0 };
        let e = unresponsive_error(Some(&info), "did not answer hello").to_string();
        assert!(e.contains("pid 4242") && e.contains("does not answer") && e.contains("stop --now"), "{e}");
        let e = unresponsive_error(None, "x").to_string();
        assert!(e.contains("still be starting"), "{e}");
    }

    #[test]
    fn this_process_is_found_by_name() {
        let name = process::image_name(std::process::id()).expect("own process");
        let exe = std::env::current_exe().unwrap();
        assert_eq!(name.to_ascii_lowercase(), exe.file_name().unwrap().to_string_lossy().to_ascii_lowercase());
        assert!(process::image_name(u32::MAX - 1).is_none(), "no such process");
    }

    #[test]
    fn empty_session_list() {
        assert_eq!(format_sessions(&[], 0), "no sessions\n");
    }

    #[test]
    fn session_table_is_sorted_aligned_and_truncated() {
        let now = 1_000_000_000;
        let sessions = vec![
            session("ses_old", "Fix the parser", SessionStatus::Idle, 12, now - 3 * 86_400_000),
            session("ses_new", "日本語のタイトル", SessionStatus::Running, 3, now - 120_000),
            session(
                "ses_mid",
                "A very long title that keeps going well past forty columns\nwith a newline",
                SessionStatus::AwaitingPermission,
                140,
                now - 2 * 3_600_000,
            ),
            session("ses_blank", "  ", SessionStatus::Error, 0, now),
        ];
        let table = format_sessions(&sessions, now);
        let expected = "\
ID         TITLE                                     MODEL                    STATUS   MSGS  UPDATED
ses_blank  (untitled)                                deepseek/deepseek-flash  error    0     now
ses_new    日本語のタイトル                          deepseek/deepseek-flash  running  3     2m ago
ses_mid    A very long title that keeps going well…  deepseek/deepseek-flash  waiting  140   2h ago
ses_old    Fix the parser                            deepseek/deepseek-flash  idle     12    3d ago
";
        assert_eq!(table, expected);
    }
}
