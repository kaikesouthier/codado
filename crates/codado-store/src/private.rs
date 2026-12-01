//! Owner-only modes for everything the store puts on disk (hardening finding NET-01, store part).
//!
//! The store keeps conversations and tool output, so on Unix every file and directory it creates
//! gets its mode at creation time: 0600 for files, 0700 for directories. There is deliberately no
//! process-wide `umask`: the shell tool's child processes would inherit it and the files the agent
//! writes into the user's project would turn owner-only too. Entries that earlier builds created
//! with the default umask are tightened when the store opens.
//!
//! On Windows the per-user profile ACL protects the default data directory, so none of this
//! applies there. A custom `CODADO_HOME` outside the profile is the daemon's concern.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;

/// `create_dir_all` whose new directories are owner-only on Unix (every component it creates,
/// not just the leaf).
pub(crate) fn create_dir_all(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Makes the files `opts` creates owner-only on Unix. A file that already exists keeps its mode.
pub(crate) fn owner_only(opts: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts
}

/// Removes group and other access from a directory that earlier builds created with the default
/// umask. Best effort: a failure is logged and the store still opens, because refusing to start
/// would lock a user out of their history (a filesystem without Unix modes cannot be tightened).
pub(crate) fn tighten_dir(path: &Path) {
    tighten(path, 0o700);
}

/// Like [`tighten_dir`] for a file.
pub(crate) fn tighten_file(path: &Path) {
    tighten(path, 0o600);
}

#[cfg(unix)]
fn tighten(path: &Path, owner_only: u32) {
    use std::os::unix::fs::PermissionsExt;
    // A missing entry has nothing to tighten, and a symlink's target is not ours to change.
    let Ok(meta) = fs::symlink_metadata(path) else { return };
    if meta.file_type().is_symlink() {
        return;
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 == 0 {
        return;
    }
    match fs::set_permissions(path, fs::Permissions::from_mode(owner_only)) {
        Ok(()) => tracing::warn!(
            path = %path.display(),
            from = format_args!("{mode:03o}"),
            to = format_args!("{owner_only:03o}"),
            "restricted a store path that other users could access"
        ),
        Err(e) => tracing::warn!(
            path = %path.display(),
            mode = format_args!("{mode:03o}"),
            error = %e,
            "store path is accessible to other users and its permissions cannot be changed"
        ),
    }
}

#[cfg(not(unix))]
fn tighten(_path: &Path, _owner_only: u32) {}

/// Prepares the database files before SQLite opens them. SQLite gives `-wal` and `-shm` the mode
/// of the main database file, so creating `codado.db` owner-only here makes all three owner-only.
/// Files left by an earlier build (or a crash) are tightened.
pub(crate) fn prepare_database_files(db_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    owner_only(OpenOptions::new().write(true).create(true))
        .open(db_path)
        .map_err(|e| io::Error::new(e.kind(), format!("create {}: {e}", db_path.display())))?;
    tighten_file(db_path);
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = db_path.as_os_str().to_owned();
        sidecar.push(suffix);
        tighten_file(Path::new(&sidecar));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn new_directories_and_files_are_owner_only_whatever_the_umask() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("a").join("b").join("c");
        create_dir_all(&nested).unwrap();
        for dir in [tmp.path().join("a"), tmp.path().join("a").join("b"), nested.clone()] {
            assert_eq!(mode(&dir) & 0o077, 0, "{}", dir.display());
        }
        let file = nested.join("f");
        owner_only(OpenOptions::new().write(true).create_new(true)).open(&file).unwrap();
        assert_eq!(mode(&file) & 0o077, 0);
    }

    #[test]
    fn older_loose_entries_are_tightened_and_missing_ones_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("blobs");
        let file = tmp.path().join("codado.db");
        fs::create_dir(&dir).unwrap();
        fs::write(&file, b"x").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        tighten_dir(&dir);
        tighten_file(&file);
        tighten_dir(&tmp.path().join("missing"));
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&file), 0o600);
    }

    #[test]
    fn database_files_are_prepared_owner_only_and_never_truncated() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("codado.db");
        prepare_database_files(&db).unwrap();
        assert_eq!(mode(&db), 0o600);

        fs::write(&db, b"existing data").unwrap();
        let wal = tmp.path().join("codado.db-wal");
        fs::write(&wal, b"wal").unwrap();
        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&wal, fs::Permissions::from_mode(0o664)).unwrap();
        prepare_database_files(&db).unwrap();
        assert_eq!(fs::read(&db).unwrap(), b"existing data");
        assert_eq!((mode(&db), mode(&wal)), (0o600, 0o600));
    }

    #[test]
    fn symlinks_are_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        fs::write(&target, b"x").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        tighten_file(&link);
        assert_eq!(mode(&target), 0o644);
    }
}
