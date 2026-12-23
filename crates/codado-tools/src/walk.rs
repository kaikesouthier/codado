//! A listing of a directory tree for clients (the daemon's `list_files`, behind `@` mentions):
//! the same walk the search tools use, so it honours `.gitignore` and the protected-location
//! policy in exactly the same way (secret-named files and protected directories never appear,
//! `.git` is skipped).

use crate::access::WalkFilter;
use crate::grep::{walk_builder, walk_share};
use ignore::WalkState;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;
use tokio_util::sync::CancellationToken;

/// One file or directory below the walked root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    /// Relative to the root, `/`-separated.
    pub rel: String,
    pub is_dir: bool,
    /// Bytes (0 for directories).
    pub size: u64,
    /// Last modification, ms since the epoch (0 when unknown).
    pub modified_ms: i64,
}

/// What [`list_tree`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeListing {
    /// Sorted by `rel`.
    pub entries: Vec<TreeEntry>,
    /// The walk stopped at `cap` entries (or was cancelled): entries are missing.
    pub truncated: bool,
}

/// Lists everything below `root` (not `root` itself) that `.gitignore`, `.ignore` and the global
/// git excludes keep, hidden files included, `.git` and everything `filter` refuses (secret-named
/// files, protected directories) left out. Symbolic links are listed, never followed. Stops after
/// `cap` entries. Blocking: run it on a blocking thread.
pub fn list_tree(root: &Path, filter: WalkFilter, cap: usize, cancel: &CancellationToken) -> TreeListing {
    let entries: Mutex<Vec<TreeEntry>> = Mutex::new(Vec::new());
    let count = AtomicUsize::new(0);
    let truncated = AtomicBool::new(false);
    let mut wb = walk_builder(root, true, false, filter);
    let share = walk_share();
    wb.threads(share.threads);
    wb.build_parallel().run(|| {
        let (entries, count, truncated) = (&entries, &count, &truncated);
        Box::new(move |entry| {
            if cancel.is_cancelled() {
                truncated.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            let Ok(entry) = entry else { return WalkState::Continue };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            let Ok(rel) = entry.path().strip_prefix(root) else { return WalkState::Continue };
            if count.fetch_add(1, Ordering::Relaxed) >= cap {
                truncated.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            let meta = entry.metadata().ok();
            let size = if is_dir { 0 } else { meta.as_ref().map_or(0, |m| m.len()) };
            let modified_ms = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            entries.lock().unwrap_or_else(|p| p.into_inner()).push(TreeEntry { rel, is_dir, size, modified_ms });
            WalkState::Continue
        })
    });
    let mut entries = entries.into_inner().unwrap_or_else(|p| p.into_inner());
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    entries.truncate(cap);
    TreeListing { entries, truncated: truncated.into_inner() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::ToolPolicy;

    #[test]
    fn listing_honours_gitignore_and_the_protected_location_policy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("src/nested/deep.rs"), "").unwrap();
        std::fs::write(root.join("target/debug/out.bin"), "x").unwrap();
        std::fs::write(root.join("build.log"), "x").unwrap();
        std::fs::write(root.join(".git/config"), "x").unwrap();
        std::fs::write(root.join(".github/workflows/ci.yml"), "x").unwrap();
        std::fs::write(root.join(".env"), "SECRET=1").unwrap();
        std::fs::write(root.join("id_ed25519"), "key").unwrap();
        std::fs::write(root.join("server.pem"), "key").unwrap();
        let protected = root.join("vault");
        std::fs::create_dir_all(&protected).unwrap();
        std::fs::write(protected.join("notes.txt"), "x").unwrap();

        let policy = ToolPolicy::new([protected.clone()], Default::default());
        let listing = list_tree(root, policy.walk_filter(), 1000, &CancellationToken::new());
        let paths: Vec<&str> = listing.entries.iter().map(|e| e.rel.as_str()).collect();
        assert!(!listing.truncated);
        for expected in [".gitignore", ".github", ".github/workflows/ci.yml", "src", "src/main.rs", "src/nested/deep.rs"] {
            assert!(paths.contains(&expected), "{expected} missing from {paths:?}");
        }
        for hidden in ["target", "target/debug/out.bin", "build.log", ".git", ".git/config", ".env", "id_ed25519", "server.pem", "vault", "vault/notes.txt"] {
            assert!(!paths.contains(&hidden), "{hidden} must not be listed: {paths:?}");
        }
        let main = listing.entries.iter().find(|e| e.rel == "src/main.rs").unwrap();
        assert_eq!((main.is_dir, main.size), (false, 12));
        assert!(main.modified_ms > 0);
        assert!(listing.entries.iter().find(|e| e.rel == "src").unwrap().is_dir);
        let mut sorted = paths.clone();
        sorted.sort();
        assert_eq!(paths, sorted, "sorted by path");
    }

    #[test]
    fn listing_stops_at_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..30 {
            std::fs::write(dir.path().join(format!("f{i:02}.txt")), "").unwrap();
        }
        let listing = list_tree(dir.path(), ToolPolicy::default().walk_filter(), 10, &CancellationToken::new());
        assert!(listing.truncated);
        assert_eq!(listing.entries.len(), 10);
        let full = list_tree(dir.path(), ToolPolicy::default().walk_filter(), 30, &CancellationToken::new());
        assert!(!full.truncated && full.entries.len() == 30, "exactly the cap is complete");
    }
}
