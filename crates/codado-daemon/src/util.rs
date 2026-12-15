//! Small filesystem and crypto helpers.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How many symbolic links [`write_settings_file`] follows before it gives up (a loop).
const MAX_LINKS: usize = 40;

/// Where a write to `path` lands: `path` itself, or, when it is a symbolic link (config.toml linked
/// from a dotfiles folder), the file it finally points to, link by link. A link whose file does not
/// exist yet points at where that file will be.
fn link_target(path: &Path) -> std::io::Result<PathBuf> {
    let mut at = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => {
                let next = std::fs::read_link(&at)?;
                at = if next.is_absolute() { next } else { at.parent().unwrap_or(Path::new(".")).join(next) };
            }
            _ => return Ok(at),
        }
    }
    Err(std::io::Error::other(format!("{} is a chain of more than {MAX_LINKS} symbolic links", path.display())))
}

/// [`write_atomic`] for config.toml: when `path` is a symbolic link (kept in a dotfiles folder,
/// say), the file it points to is written that way, in that file's own folder, and the link stays;
/// renaming over the link would replace it with a plain file. Owner-only (0600) on Unix either way.
/// Everything else (`.env` with the keys, daemon.json, tokens) keeps [`write_atomic`], which
/// replaces a link instead of writing where it points: a key must never land wherever a link says.
pub(crate) fn write_settings_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic(&link_target(path)?, bytes)
}

/// Writes `bytes` to `path` atomically: a temp file in the same directory, flushed, then
/// renamed over the target (retried briefly on Windows, where readers can block a rename).
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let tmp = dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), random_hex(4)));
    let result = (|| {
        // Created exclusively and owner-only from the first byte: the file may hold a token.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        let mut attempt = 0;
        loop {
            match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 20 => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(e),
            }
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// `n` random bytes as lowercase hex.
pub(crate) fn random_hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    rand::fill(&mut buf[..]);
    hex::encode(buf)
}

/// Length-independent-time equality for secrets of public length.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The stable per-install id sent to providers that namespace their prompt cache by user
/// (`<data_dir>/install_id`, created on first use).
pub(crate) fn install_id(data_dir: &Path) -> String {
    let path = data_dir.join("install_id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let id = existing.trim();
        if !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return id.to_owned();
        }
    }
    let id = format!("codado-{}", random_hex(16));
    if let Err(e) = write_atomic(&path, id.as_bytes()) {
        tracing::warn!("cannot save {}: {e}", path.display());
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub dir").join("daemon.json");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        let leftovers: Vec<_> = std::fs::read_dir(p.parent().unwrap()).unwrap().collect();
        assert_eq!(leftovers.len(), 1);
    }

    /// A symlinked config.toml stays a link: the file it points to gets the new content, written
    /// atomically in its own folder, owner-only.
    #[cfg(unix)]
    #[test]
    fn atomic_write_through_a_symlink_keeps_the_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        let real = dotfiles.join("codado.toml");
        std::fs::write(&real, b"old").unwrap();
        let conf = dir.path().join("conf");
        std::fs::create_dir_all(&conf).unwrap();
        let link = conf.join("config.toml");
        // A relative link, and a link to that link.
        std::os::unix::fs::symlink("../dotfiles/codado.toml", &link).unwrap();
        let link2 = conf.join("second.toml");
        std::os::unix::fs::symlink(&link, &link2).unwrap();
        write_settings_file(&link, b"new").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays a link");
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
        write_settings_file(&link2, b"newer").unwrap();
        assert!(std::fs::symlink_metadata(&link2).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"newer");
        // No temp files left beside either.
        assert_eq!(std::fs::read_dir(&dotfiles).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&conf).unwrap().count(), 2);
        // A link to a file that does not exist yet creates that file.
        let dangling = conf.join("third.toml");
        std::os::unix::fs::symlink(dotfiles.join("new.toml"), &dangling).unwrap();
        write_settings_file(&dangling, b"x = 1").unwrap();
        assert!(std::fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(dotfiles.join("new.toml")).unwrap(), b"x = 1");
        // Files codado alone owns: the link is replaced, never written through.
        let token = conf.join("daemon.json");
        std::os::unix::fs::symlink(dotfiles.join("elsewhere.json"), &token).unwrap();
        write_atomic(&token, b"{}").unwrap();
        assert!(!std::fs::symlink_metadata(&token).unwrap().file_type().is_symlink());
        assert!(!dotfiles.join("elsewhere.json").exists());
        std::fs::remove_file(&token).unwrap();
        // A loop is an error, not a hang.
        let a = conf.join("a");
        let b = conf.join("b");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        assert!(write_settings_file(&a, b"x").is_err());
    }

    /// The same on Windows, where creating a symbolic link needs a privilege (or developer mode):
    /// without it the test has nothing to check.
    #[cfg(windows)]
    #[test]
    fn atomic_write_through_a_symlink_keeps_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.toml");
        std::fs::write(&real, b"old").unwrap();
        let link = dir.path().join("config.toml");
        if let Err(e) = std::os::windows::fs::symlink_file(&real, &link) {
            eprintln!("skipped: cannot create a symbolic link here ({e})");
            return;
        }
        write_settings_file(&link, b"new").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays a link");
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn random_and_constant_time() {
        let a = random_hex(32);
        assert_eq!(a.len(), 64);
        assert_ne!(a, random_hex(32));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn install_id_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let a = install_id(dir.path());
        assert!(a.starts_with("codado-") && a.len() == 39, "{a}");
        assert_eq!(install_id(dir.path()), a);
        std::fs::write(dir.path().join("install_id"), "bad id with spaces").unwrap();
        let b = install_id(dir.path());
        assert_ne!(b, a);
        assert_eq!(install_id(dir.path()), b);
    }
}
