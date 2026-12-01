//! Single-instance lock and the live-upgrade handoff from a running daemon.

use anyhow::{Context, bail};
use codado_client::{Client, ConnectOptions};
use codado_core::protocol::{DaemonInfo, ShutdownMode};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) const LOCK_FILE: &str = "daemon.lock";
pub(crate) const INFO_FILE: &str = "daemon.json";
const POLL: Duration = Duration::from_millis(50);

pub(crate) fn open_lock(data_dir: &Path) -> anyhow::Result<File> {
    let path = data_dir.join(LOCK_FILE);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    // Owner-only: whoever can open the file can hold the lock and keep the daemon from starting.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).with_context(|| format!("cannot open {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = file.metadata().with_context(|| format!("cannot inspect {}", path.display()))?;
        if !codado_tools::privdir::owned_by_current_user(&meta) {
            bail!("{} belongs to another user", path.display());
        }
        if meta.permissions().mode() & 0o077 != 0 {
            // Made by an older version (or a looser umask): tighten it.
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("cannot restrict {}", path.display()))?;
        }
    }
    Ok(file)
}

/// Ok(true) when this handle now holds the exclusive lock.
pub(crate) fn try_lock(file: &File) -> anyhow::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e).context("cannot lock daemon.lock"),
    }
}

pub(crate) fn read_info(data_dir: &Path) -> Option<DaemonInfo> {
    let bytes = std::fs::read(data_dir.join(INFO_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn already_running_error(data_dir: &Path) -> anyhow::Error {
    match read_info(data_dir) {
        Some(info) => anyhow::anyhow!(
            "a codado daemon is already running (pid {}, port {}); use --replace to take over",
            info.pid,
            info.port
        ),
        None => anyhow::anyhow!(
            "a codado daemon is already running or starting (lock held on {}); use --replace to take over",
            data_dir.join(LOCK_FILE).display()
        ),
    }
}

/// Asks the running daemon to hand off and waits until it released the lock.
pub(crate) async fn take_over(data_dir: &Path, lock: &File, grace: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + grace + Duration::from_secs(10);
    let mut asked = false;
    loop {
        if try_lock(lock)? {
            return Ok(());
        }
        if !asked && let Some(info) = read_info(data_dir) {
            let pid = info.pid;
            let opts = ConnectOptions {
                client_name: "codado-daemon-handoff".into(),
                spawn_exe: None,
                auto_reconnect: false,
                request_timeout: Duration::from_secs(10),
                ..ConnectOptions::default()
            };
            match Client::connect_to(info, opts).await {
                Ok((client, _events)) => {
                    client
                        .shutdown(ShutdownMode::Handoff)
                        .await
                        .with_context(|| format!("asking the running daemon (pid {pid}) to hand off"))?;
                    tracing::info!(pid, "asked the running daemon to hand off");
                    asked = true;
                }
                Err(e) => tracing::debug!("cannot reach the running daemon yet: {e}"),
            }
        }
        if Instant::now() >= deadline {
            match read_info(data_dir) {
                Some(info) => bail!(
                    "the running daemon (pid {}) did not exit within {}s of the handoff request",
                    info.pid,
                    (grace + Duration::from_secs(10)).as_secs()
                ),
                None => bail!("the daemon lock was not released within {}s", (grace + Duration::from_secs(10)).as_secs()),
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_per_handle() {
        let dir = tempfile::tempdir().unwrap();
        let a = open_lock(dir.path()).unwrap();
        let b = open_lock(dir.path()).unwrap();
        assert!(try_lock(&a).unwrap());
        assert!(!try_lock(&b).unwrap());
        drop(a);
        assert!(try_lock(&b).unwrap());
    }

    #[test]
    fn already_running_message_names_the_pid() {
        let dir = tempfile::tempdir().unwrap();
        assert!(already_running_error(dir.path()).to_string().contains("already running"));
        let info = DaemonInfo { pid: 4242, port: 1, token: "t".into(), version: "0".into(), protocol_version: 1, started_at: 0 };
        std::fs::write(dir.path().join(INFO_FILE), serde_json::to_vec(&info).unwrap()).unwrap();
        assert!(already_running_error(dir.path()).to_string().contains("pid 4242"));
    }
}
