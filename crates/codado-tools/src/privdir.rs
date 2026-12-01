//! Owner-only directories and files, for everything codado keeps that other accounts on the
//! machine must not read or tamper with: the data directory (daemon token, sessions) and the
//! scratch directory of the shell tool (command scripts, saved outputs).
//!
//! On Unix a directory is created with mode 0700 and checked afterwards (a real directory, owned
//! by the current user, no group or other access); files are created exclusively (never through
//! an existing file or link) with mode 0600. A process-wide `umask` is deliberately not used:
//! children of the shell tool inherit it, and the files an agent creates in a project would become
//! owner-only. On Windows the per-user profile ACL protects the default locations; the helpers
//! only create the directories.

use std::io;
use std::path::{Path, PathBuf};

/// Creates the data directory `path` (and missing parents) for the current user only.
///
/// An existing directory is used (a symlink to a directory is followed: moving the data
/// directory to another disk is legitimate), but only when the current user owns it; one that
/// group or others can access is tightened to 0700 with a warning, so installs made by earlier
/// versions keep working. The work is [`codado_core::paths::ensure_private_dir`], shared with the
/// crates that create the log directory and the daemon's working directory; this adds the
/// Windows warning about a data directory outside the user's profile.
pub fn ensure_private_data_dir(path: &Path) -> io::Result<()> {
    codado_core::paths::ensure_private_dir(path)?;
    #[cfg(not(unix))]
    warn_if_outside_profile(path);
    Ok(())
}

/// Windows only protects what lies under the user's profile (its default ACL is per user): a data
/// directory elsewhere (a custom `CODADO_HOME`) may be readable by other accounts. codado does not
/// change ACLs; it says so.
#[cfg(not(unix))]
fn warn_if_outside_profile(path: &Path) {
    let Some(profile) = crate::access::home_dir() else { return };
    let real = crate::access::real_path(path);
    if !crate::access::is_within(&real, &profile) {
        tracing::warn!(
            path = %path.display(),
            "the codado data directory is outside your user profile; make sure only you can read it (it holds the daemon token and your sessions)"
        );
    }
}

/// Creates (or verifies) a scratch directory only the current user can use. Strict: on Unix an
/// existing path that is a symlink, belongs to someone else or is accessible to group or others
/// is refused instead of being trusted or repaired, because another account may have planted it.
pub fn ensure_private_scratch_dir(path: &Path) -> io::Result<()> {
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
        let meta = std::fs::symlink_metadata(path)?;
        let refuse = |why: &str| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} {why}; refusing to keep command scripts there. Remove it or set it to mode 0700 (chmod 700 {})",
                    path.display(),
                    path.display()
                ),
            ))
        };
        if !meta.file_type().is_dir() {
            return refuse("is not a real directory (a symlink or a file)");
        }
        // SAFETY: geteuid has no preconditions and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            return refuse("belongs to another user");
        }
        if meta.permissions().mode() & 0o077 != 0 {
            return refuse("is accessible to other users");
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

/// Creates a new file that only the current user can read. Never replaces or follows an existing
/// file or link: an existing path is an error (`AlreadyExists`).
pub fn create_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.flush()
}

/// Writes `contents` to `path`, replacing what was there. A file that does not exist yet is created
/// readable by the current user only (Unix: mode 0600).
pub fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.flush()
}

/// Whether `meta` describes a file or directory owned by the current user (always true where
/// ownership is not tracked).
pub fn owned_by_current_user(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        meta.uid() == unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

/// Where the shell tool keeps its command scripts and saved outputs.
///
/// Unix: `$XDG_RUNTIME_DIR/codado` when that directory exists and is ours, else `<data_dir>/tmp`
/// (honouring `CODADO_HOME`); never the shared system temp directory. Windows: `%TEMP%\codado`
/// (per user).
pub(crate) fn scratch_root() -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Some(run) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_absolute()) {
            // SAFETY: geteuid has no preconditions and cannot fail.
            if std::fs::metadata(&run).is_ok_and(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() }) {
                return run.join("codado");
            }
        }
        codado_core::paths::data_dir().join("tmp")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("codado")
    }
}

/// The scratch root, created and verified private.
pub(crate) fn scratch_dir() -> io::Result<PathBuf> {
    let root = scratch_root();
    ensure_private_scratch_dir(&root)?;
    Ok(root)
}

/// `<scratch root>/output`, created and verified private.
pub(crate) fn output_dir() -> io::Result<PathBuf> {
    let dir = scratch_root().join("output");
    ensure_private_scratch_dir(&dir)?;
    Ok(dir)
}

/// Whether `session` can be one path component: ids are `ses_<ulid>`, so letters, digits, `_` and
/// `-` only. Anything else (a separator, `..`, a drive letter) is never used to build a path.
fn is_safe_component(session: &str) -> bool {
    !session.is_empty() && session.len() <= 128 && session.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `<outputs root>/<session id>`, the directory that holds one session's saved shell outputs
/// (`<job id>.log`); `None` when the session id is not a plain name.
pub fn session_outputs_dir(outputs_root: &Path, session: &str) -> Option<PathBuf> {
    is_safe_component(session).then(|| outputs_root.join(session))
}

/// Creates (or verifies) the private directory for one session's saved shell outputs: both the
/// root and the session directory are owner-only, and neither may be a link or belong to someone
/// else (see [`ensure_private_scratch_dir`]).
pub fn ensure_session_outputs_dir(outputs_root: &Path, session: &str) -> io::Result<PathBuf> {
    let dir = session_outputs_dir(outputs_root, session)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the session id is not a plain name"))?;
    ensure_private_scratch_dir(outputs_root)?;
    ensure_private_scratch_dir(&dir)?;
    Ok(dir)
}

/// Removes everything saved for `session` (its output directory); no error when there is none.
/// Called after the session was deleted from the store: the store owns the database and the
/// blobs, this directory is the one other place a session's data lives.
pub fn remove_session_outputs(outputs_root: &Path, session: &str) -> io::Result<()> {
    let Some(dir) = session_outputs_dir(outputs_root, session) else { return Ok(()) };
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Deletes saved shell outputs older than `max_age` (own regular files only, directly inside the
/// session directories of `outputs_root`) and the session directories that this leaves empty.
/// Returns how many files were removed. Never follows links: a symlink is neither a directory
/// nor a regular file here.
pub fn sweep_saved_outputs(outputs_root: &Path, max_age: std::time::Duration) -> usize {
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    let Ok(sessions) = std::fs::read_dir(outputs_root) else { return 0 };
    for session in sessions.flatten() {
        let dir = session.path();
        let Ok(meta) = std::fs::symlink_metadata(&dir) else { continue };
        if !meta.file_type().is_dir() || !owned_by_current_user(&meta) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&dir) else { continue };
        for file in files.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(file.path()) else { continue };
            if !is_own_regular_file(&meta) {
                continue;
            }
            let old = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age > max_age);
            if old && std::fs::remove_file(file.path()).is_ok() {
                removed += 1;
            }
        }
        // Fails (and so keeps the directory) unless it is empty.
        let _ = std::fs::remove_dir(&dir);
    }
    removed
}

/// Whether `meta` describes a regular file the current user owns (the only kind the sweep of old
/// scratch files may delete).
pub(crate) fn is_own_regular_file(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_file() && owned_by_current_user(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_is_created_with_parents() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("a").join("b").join("data");
        ensure_private_data_dir(&dir).unwrap();
        assert!(dir.is_dir());
        ensure_private_data_dir(&dir).unwrap();
    }

    #[test]
    fn only_plain_session_ids_make_a_directory_name() {
        let root = Path::new("outputs");
        for ok in ["ses_01J9ZX0A1B2C3D4E5F6G7H8J9K", "a-b_c", "S1"] {
            assert_eq!(session_outputs_dir(root, ok), Some(root.join(ok)), "{ok}");
        }
        for bad in ["", "..", ".", "a/b", "a\\b", "../x", "C:evil", "a b", "ses\u{0}x", &"x".repeat(129)] {
            assert_eq!(session_outputs_dir(root, bad), None, "{bad:?}");
        }
        let base = tempfile::tempdir().unwrap();
        assert!(ensure_session_outputs_dir(base.path(), "../evil").is_err());
        assert!(!base.path().join("..").join("evil").exists());
    }

    #[test]
    fn a_sessions_saved_outputs_are_removed_with_it_and_only_its_own() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("outputs");
        let mine = ensure_session_outputs_dir(&root, "ses_a").unwrap();
        let other = ensure_session_outputs_dir(&root, "ses_b").unwrap();
        create_private_file(&mine.join("job1.log"), b"one").unwrap();
        create_private_file(&mine.join("job2.log"), b"two").unwrap();
        create_private_file(&other.join("job3.log"), b"three").unwrap();
        remove_session_outputs(&root, "ses_a").unwrap();
        assert!(!mine.exists());
        assert!(other.join("job3.log").is_file(), "another session's output is untouched");
        // Nothing saved, an unknown session and an id that is no plain name are all fine.
        remove_session_outputs(&root, "ses_a").unwrap();
        remove_session_outputs(&root, "ses_missing").unwrap();
        remove_session_outputs(&root, "..").unwrap();
        assert!(root.is_dir() && other.is_dir());
    }

    #[test]
    fn the_sweep_removes_old_outputs_and_empty_session_dirs_only() {
        use std::time::{Duration, SystemTime};
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("outputs");
        let dir = ensure_session_outputs_dir(&root, "ses_a").unwrap();
        let old = dir.join("old.log");
        let new = dir.join("new.log");
        create_private_file(&old, b"old").unwrap();
        create_private_file(&new, b"new").unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(10 * 24 * 3600)).unwrap();
        drop(f);
        let empty = ensure_session_outputs_dir(&root, "ses_empty").unwrap();
        // A file directly in the root and a nested directory are not saved outputs: left alone.
        std::fs::write(root.join("stray.log"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        assert_eq!(sweep_saved_outputs(&root, Duration::from_secs(24 * 3600)), 1);
        assert!(!old.exists() && new.exists() && dir.exists());
        assert!(!empty.exists());
        assert!(root.join("stray.log").is_file() && dir.join("nested").is_dir());
        assert_eq!(sweep_saved_outputs(&root.join("missing"), Duration::ZERO), 0);
    }

    #[test]
    fn private_files_are_exclusive() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("script.sh");
        create_private_file(&path, b"echo hi\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"echo hi\n");
        let again = create_private_file(&path, b"other").unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"echo hi\n", "an existing file is never replaced");
    }

    #[cfg(unix)]
    #[test]
    fn unix_modes_and_refusals() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // A new data directory is 0700; a loose one of ours is tightened.
        let data = base.path().join("data");
        ensure_private_data_dir(&data).unwrap();
        assert_eq!(mode(&data), 0o700);
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_data_dir(&data).unwrap();
        assert_eq!(mode(&data), 0o700);
        // Scratch directories are strict.
        let scratch = base.path().join("scratch");
        ensure_private_scratch_dir(&scratch).unwrap();
        assert_eq!(mode(&scratch), 0o700);
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_private_scratch_dir(&scratch).is_err(), "a loose existing scratch dir is refused, not repaired");
        assert_eq!(mode(&scratch), 0o755);
        let target = base.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(ensure_private_scratch_dir(&link).is_err(), "a symlinked scratch dir is refused");
        // Files: 0600, never through a link.
        let file = base.path().join("f");
        create_private_file(&file, b"x").unwrap();
        assert_eq!(mode(&file), 0o600);
        let through = base.path().join("through");
        std::os::unix::fs::symlink(base.path().join("victim"), &through).unwrap();
        assert!(create_private_file(&through, b"x").is_err());
        assert!(!base.path().join("victim").exists());
    }
}
