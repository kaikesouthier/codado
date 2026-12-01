//! `@path` mentions: the background file walk and the fuzzy index behind the popup.

use crate::editor::Editor;
use crate::fuzzy::{self, Match};
use std::path::Path;

/// The walk stops after this many files.
pub const MAX_FILES: usize = 20_000;

/// Lists files under `root` (gitignore-aware, hidden and vendored directories skipped) as
/// `/`-separated relative paths, shallow paths first. Blocking: run on a blocking thread.
pub fn walk_files(root: &Path, cap: usize) -> Vec<String> {
    let walker = ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some(".git" | "node_modules" | "target" | "__pycache__")))
        .build();
    let mut out = Vec::new();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else { continue };
        let s = rel.to_string_lossy().replace('\\', "/");
        if s.is_empty() {
            continue;
        }
        out.push(s);
        if out.len() >= cap {
            break;
        }
    }
    out.sort_by(|a, b| a.matches('/').count().cmp(&b.matches('/').count()).then_with(|| a.cmp(b)));
    out
}

/// The `@query` token ending at the cursor: `(byte start of '@', query)`.
pub fn mention_at(editor: &Editor) -> Option<(usize, &str)> {
    let (start, tok) = editor.token_before_cursor();
    let q = tok.strip_prefix('@')?;
    if q.starts_with('@') {
        return None;
    }
    Some((start, q))
}

pub struct FileIndex {
    pub root: String,
    files: Vec<String>,
    /// Last query and every file it matched: a longer query only rescans those.
    narrowed: Option<(String, Vec<usize>)>,
}

impl FileIndex {
    pub fn new(root: String, files: Vec<String>) -> Self {
        Self { root, files, narrowed: None }
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn path(&self, i: usize) -> &str {
        &self.files[i]
    }

    pub fn search(&mut self, query: &str, limit: usize) -> Vec<(usize, Match)> {
        let query = query.trim();
        if query.is_empty() {
            return self.files.iter().take(limit).enumerate().map(|(i, _)| (i, Match { score: 0, positions: vec![] })).collect();
        }
        let pool: Vec<usize> = match &self.narrowed {
            Some((q, ids)) if query.starts_with(q.as_str()) => ids.clone(),
            _ => (0..self.files.len()).collect(),
        };
        let mut matched: Vec<(usize, Match)> =
            pool.into_iter().filter_map(|i| fuzzy::fuzzy_match(query, &self.files[i]).map(|m| (i, m))).collect();
        self.narrowed = Some((query.to_owned(), matched.iter().map(|(i, _)| *i).collect()));
        let files = &self.files;
        let cmp = |a: &(usize, Match), b: &(usize, Match)| {
            b.1.score.cmp(&a.1.score).then(files[a.0].len().cmp(&files[b.0].len())).then(a.0.cmp(&b.0))
        };
        if matched.len() > limit && limit > 0 {
            matched.select_nth_unstable_by(limit - 1, cmp);
            matched.truncate(limit);
        }
        matched.sort_by(cmp);
        matched
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_detection() {
        let mut e = Editor::new();
        e.insert_str("look at @src/ma");
        assert_eq!(mention_at(&e), Some((8, "src/ma")));
        e.insert_str(" ");
        assert_eq!(mention_at(&e), None);
        let mut e = Editor::new();
        e.insert_str("mail me@example.com");
        assert_eq!(mention_at(&e), None);
        let mut e = Editor::new();
        e.insert_str("@");
        assert_eq!(mention_at(&e), Some((0, "")));
    }

    #[test]
    fn walk_respects_gitignore_and_cap() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("My Docs")).unwrap();
        std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(root.join("README.md"), "x").unwrap();
        std::fs::write(root.join("src/main.rs"), "x").unwrap();
        std::fs::write(root.join("src/deep/mod.rs"), "x").unwrap();
        std::fs::write(root.join("debug.log"), "x").unwrap();
        std::fs::write(root.join("target/debug/out.bin"), "x").unwrap();
        std::fs::write(root.join("My Docs/ação.txt"), "x").unwrap();
        let files = walk_files(root, 100);
        assert!(files.contains(&"README.md".to_owned()), "{files:?}");
        assert!(files.contains(&"src/main.rs".to_owned()));
        assert!(files.contains(&"My Docs/ação.txt".to_owned()));
        assert!(!files.iter().any(|f| f.ends_with(".log")));
        assert!(!files.iter().any(|f| f.starts_with("target")));
        assert_eq!(files[0], "README.md", "shallow first: {files:?}");
        assert_eq!(walk_files(root, 2).len(), 2);
    }

    #[test]
    fn index_search_narrows() {
        let files: Vec<String> =
            ["src/main.rs", "src/app.rs", "docs/main_notes.md", "Cargo.toml"].iter().map(|s| s.to_string()).collect();
        let mut idx = FileIndex::new(".".into(), files);
        let r = idx.search("ma", 10);
        assert!(r.len() >= 2);
        let r = idx.search("main.rs", 10);
        assert_eq!(idx.path(r[0].0), "src/main.rs");
        let r = idx.search("cargo", 10);
        assert_eq!(idx.path(r[0].0), "Cargo.toml");
        assert_eq!(idx.search("", 2).len(), 2);
        assert!(idx.search("zzzz", 10).is_empty());
    }
}
