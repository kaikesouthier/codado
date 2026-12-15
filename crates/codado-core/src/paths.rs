//! Where codado keeps its files. `CODADO_HOME` overrides everything (tests, benches, portable
//! installs): config, data and logs then all live under that one directory.

use std::env;
use std::io;
use std::path::{Path, PathBuf};

fn home_override() -> Option<PathBuf> {
    env::var_os("CODADO_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn user_home() -> PathBuf {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Database, blobs, daemon.json.
pub fn data_dir() -> PathBuf {
    if let Some(h) = home_override() {
        return h.join("data");
    }
    if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join("AppData").join("Local"))
            .join("codado")
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join(".local").join("share"))
            .join("codado")
    }
}

/// config.toml and .env.
pub fn config_dir() -> PathBuf {
    if let Some(h) = home_override() {
        return h.join("config");
    }
    if cfg!(windows) {
        env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join("AppData").join("Roaming"))
            .join("codado")
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join(".config"))
            .join("codado")
    }
}

/// The full name of the packaged (MSIX) Windows app codado runs inside, if it does: started from
/// such an app's terminal (a Store app, a packaged editor), it inherits the app's container, and
/// Windows then redirects its writes under `%APPDATA%` and `%LOCALAPPDATA%` to the app's private
/// copy. That codado reads and writes another config.toml and other sessions than one started from
/// an ordinary terminal. `None` outside a package, and on other systems.
pub fn app_container() -> Option<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
        use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
        let mut len: u32 = 0;
        // SAFETY: with a length of 0 the function writes nothing to the (null) buffer and only
        // reports the length it needs.
        let rc = unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) };
        if rc == APPMODEL_ERROR_NO_PACKAGE {
            return None;
        }
        if rc != ERROR_INSUFFICIENT_BUFFER || len == 0 || len > 4096 {
            // In a package, but its name could not be read.
            return (rc != ERROR_SUCCESS).then(|| "an unnamed package".to_owned());
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` holds `len` UTF-16 units, the length the first call asked for.
        let rc = unsafe { GetCurrentPackageFullName(&mut len, buf.as_mut_ptr()) };
        if rc != ERROR_SUCCESS {
            return Some("an unnamed package".to_owned());
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// What codado says when it runs inside a packaged app's container ([`app_container`]).
pub fn app_container_note(package: &str) -> String {
    format!(
        "codado is running inside a packaged Windows app ({package}). Windows gives such apps their own copy of %APPDATA% and \
         %LOCALAPPDATA%, so this codado uses another config.toml, other keys and other sessions than codado started from an \
         ordinary terminal (Windows Terminal, PowerShell, cmd). Start codado from one of those instead."
    )
}

pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn daemon_info_path() -> PathBuf {
    data_dir().join("daemon.json")
}

pub fn db_path() -> PathBuf {
    data_dir().join("codado.db")
}

pub fn blobs_dir() -> PathBuf {
    data_dir().join("blobs")
}

/// Saved shell output, one directory per session (`<session id>/<job id>.log`), removed with the
/// session.
pub fn outputs_dir() -> PathBuf {
    data_dir().join("outputs")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Creates the directory `path` (and missing parents) for the current user only, or checks that an
/// existing one still is.
///
/// This is the one place that decides how codado's private directories (the data directory with
/// the daemon token and the sessions, its log directory, the directory a spawned daemon starts in)
/// are made, so every crate that has to create one calls it instead of `create_dir_all`.
///
/// On Unix a new directory is created with mode 0700. An existing directory is used (a symlink to
/// a directory is followed: moving the data directory to another disk is legitimate), but only when
/// the current user owns it; one that group or others can access is tightened to 0700 with a
/// warning, so installs made by earlier versions keep working. A directory of another user is an
/// error. Missing parents are created with the default mode: the helper protects `path`, not the
/// directories that lead to it.
///
/// Where Unix permission bits do not exist (Windows) it only creates the directory: the default
/// locations lie under the per-user profile, whose ACL already keeps other accounts out. Callers
/// that know more (the daemon warns about a custom `CODADO_HOME` outside the profile) say so
/// themselves.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let meta = std::fs::metadata(path)?;
        if !meta.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a directory", path.display())));
        }
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} belongs to another user (uid {}); codado keeps private data there", path.display(), meta.uid()),
            ));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("{} is accessible to other users (mode {mode:03o}) and could not be restricted: {e}", path.display()),
                )
            })?;
            tracing::warn!(path = %path.display(), mode = %format!("{mode:03o}"), "tightened the permissions of a private directory to 0700");
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The check answers without failing (inside a package or not: a test may run from a packaged
    /// app's terminal), and the note says what is wrong and what to do.
    #[test]
    fn app_container_is_detected_without_failing() {
        if let Some(name) = app_container() {
            assert!(!name.is_empty() && !name.contains('\0'), "{name:?}");
        }
        if !cfg!(windows) {
            assert_eq!(app_container(), None);
        }
        let note = app_container_note("Example.App_1.0.0.0_x64__abc");
        assert!(note.contains("Example.App_1.0.0.0_x64__abc") && note.contains("%APPDATA%") && note.contains("ordinary terminal"), "{note}");
    }

    #[test]
    fn private_dir_is_created_with_parents_and_reused() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("a").join("b").join("data");
        ensure_private_dir(&dir).unwrap();
        assert!(dir.is_dir());
        ensure_private_dir(&dir).unwrap();
        assert!(dir.is_dir());
    }

    #[test]
    fn a_file_is_not_a_private_dir() {
        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(ensure_private_dir(&file).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_dirs_are_0700_and_loose_ones_of_ours_are_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("data");
        ensure_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn outputs_live_under_the_data_dir() {
        assert_eq!(outputs_dir(), data_dir().join("outputs"));
    }
}
