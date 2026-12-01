//! `list_files`: the file index behind `@` mentions. One ignore-aware walk per directory (the
//! walk the search tools use, so secret-named files and protected locations never appear), cached
//! for [`CACHE_TTL`] or until a tool that changes files runs, ranked by a fuzzy subsequence match
//! that favours path-segment starts and the file name.

use codado_core::protocol::{FileEntry, ListFilesResult};
use codado_tools::walk::{TreeEntry, list_tree};
use codado_tools::{ToolPolicy, is_network_path};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// An index older than this is rebuilt on the next query.
pub(crate) const CACHE_TTL: Duration = Duration::from_secs(10);
/// Most entries one index holds; a bigger tree is listed partially (`truncated`).
pub(crate) const MAX_ENTRIES: usize = 50_000;
pub(crate) const DEFAULT_LIMIT: u32 = 50;
pub(crate) const MAX_LIMIT: u32 = 1000;
/// Indexes kept at once (one per directory asked about).
const MAX_CACHED_DIRS: usize = 16;

/// One indexed path, with what ranking needs precomputed.
struct Indexed {
    entry: TreeEntry,
    /// `entry.rel` lower-cased, as chars.
    lower: Vec<char>,
    /// `entry.rel` as chars (for camelCase boundaries).
    orig: Vec<char>,
    /// Index in `lower` where the file name starts.
    base: usize,
}

struct Index {
    built: Instant,
    entries: Arc<Vec<Indexed>>,
    truncated: bool,
}

/// Per-directory indexes, shared by every client.
#[derive(Default)]
pub(crate) struct FileIndex {
    cache: Mutex<HashMap<PathBuf, Index>>,
    /// Bumped by every invalidation: an index built across one is not cached.
    generation: AtomicU64,
}

impl FileIndex {
    /// Forgets every index (a write, edit or shell command may have changed any of them).
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Lists `root` for `query`. `root` must already be validated (absolute, local, existing).
    pub async fn query(&self, root: &Path, policy: &ToolPolicy, query: &str, limit: u32) -> Result<ListFilesResult, String> {
        if is_network_path(root) {
            return Err("cannot list a network or device path".to_owned());
        }
        // The directory as named and where it really is (a link into a protected location).
        let real = codado_tools::real_path(root);
        if let Some(why) = policy.read_sensitivity(root).or_else(|| policy.read_sensitivity(&real)) {
            return Err(format!("this directory {why}; its files are not listed"));
        }
        let (entries, index_truncated) = self.index(root, policy).await?;
        let query = query.to_owned();
        let limit = limit.clamp(1, MAX_LIMIT) as usize;
        tokio::task::spawn_blocking(move || {
            let (files, more) = rank(&entries, &query, limit);
            ListFilesResult { files, truncated: more || index_truncated }
        })
        .await
        .map_err(|e| format!("listing failed: {e}"))
    }

    async fn index(&self, root: &Path, policy: &ToolPolicy) -> Result<(Arc<Vec<Indexed>>, bool), String> {
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ix) = cache.get(root)
                && ix.built.elapsed() < CACHE_TTL
            {
                return Ok((ix.entries.clone(), ix.truncated));
            }
        }
        let generation = self.generation.load(Ordering::SeqCst);
        let (dir, filter) = (root.to_path_buf(), policy.walk_filter());
        let listing = tokio::task::spawn_blocking(move || list_tree(&dir, filter, MAX_ENTRIES, &CancellationToken::new()))
            .await
            .map_err(|e| format!("listing failed: {e}"))?;
        let entries: Arc<Vec<Indexed>> = Arc::new(listing.entries.into_iter().map(indexed).collect());
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if self.generation.load(Ordering::SeqCst) == generation {
            if cache.len() >= MAX_CACHED_DIRS && !cache.contains_key(root) {
                // Drop the oldest index.
                if let Some(oldest) = cache.iter().min_by_key(|(_, ix)| ix.built).map(|(k, _)| k.clone()) {
                    cache.remove(&oldest);
                }
            }
            cache.insert(
                root.to_path_buf(),
                Index { built: Instant::now(), entries: entries.clone(), truncated: listing.truncated },
            );
        }
        Ok((entries, listing.truncated))
    }

    #[cfg(test)]
    fn cached_dirs(&self) -> usize {
        self.cache.lock().unwrap().len()
    }
}

fn indexed(entry: TreeEntry) -> Indexed {
    let orig: Vec<char> = entry.rel.chars().collect();
    let lower: Vec<char> = orig.iter().map(|c| fold(*c)).collect();
    let base = lower.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1);
    Indexed { entry, lower, orig, base }
}

/// Case folding for matching: one char to one char (multi-char lower cases keep the first).
fn fold(c: char) -> char {
    if c == '\\' {
        return '/';
    }
    c.to_lowercase().next().unwrap_or(c)
}

/// The best `limit` entries for `query`, and whether more matched. An empty query lists the most
/// recently modified files.
fn rank(entries: &[Indexed], query: &str, limit: usize) -> (Vec<FileEntry>, bool) {
    let terms: Vec<Vec<char>> = query.split_whitespace().map(|t| t.chars().map(fold).collect()).collect();
    let mut scored: Vec<(i64, &Indexed)> = if terms.is_empty() {
        entries.iter().filter(|e| !e.entry.is_dir).map(|e| (e.entry.modified_ms, e)).collect()
    } else {
        entries
            .iter()
            .filter_map(|e| {
                let mut total = 0;
                for t in &terms {
                    total += score(t, e)?;
                }
                Some((total, e))
            })
            .collect()
    };
    let more = scored.len() > limit;
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa).then_with(|| a.lower.len().cmp(&b.lower.len())).then_with(|| a.entry.rel.cmp(&b.entry.rel))
    });
    scored.truncate(limit);
    let files = scored
        .into_iter()
        .map(|(_, e)| FileEntry { path: e.entry.rel.clone(), is_dir: e.entry.is_dir, size: e.entry.size })
        .collect();
    (files, more)
}

fn is_separator(c: char) -> bool {
    matches!(c, '/' | '_' | '-' | '.' | ' ')
}

/// Whether position `i` starts a word: the start, after a separator, or a lower-to-upper case
/// change (`camelCase`).
fn word_start(e: &Indexed, i: usize) -> bool {
    i == 0 || is_separator(e.lower[i - 1]) || (e.orig[i].is_uppercase() && e.orig[i - 1].is_lowercase())
}

/// Score of one query term against one path, `None` when the term is not a subsequence of it.
fn score(term: &[char], e: &Indexed) -> Option<i64> {
    if term.is_empty() {
        return Some(0);
    }
    let text = &e.lower;
    // Prefer a match inside the file name; fall back to the whole path.
    let (positions, in_name) = match tight_match(term, text, e.base) {
        Some(p) => (p, true),
        None => (tight_match(term, text, 0)?, false),
    };
    let mut s: i64 = 0;
    let mut prev: Option<usize> = None;
    for &i in &positions {
        if word_start(e, i) {
            s += 16;
        }
        if let Some(p) = prev {
            if i == p + 1 {
                s += 12;
            } else {
                s -= ((i - p - 1) as i64).min(12);
            }
        }
        if i >= e.base {
            s += 6;
        }
        prev = Some(i);
    }
    if in_name {
        s += 20;
    }
    let name: &[char] = &text[e.base..];
    if contains(name, term) {
        s += 40;
        if name.starts_with(term) {
            s += 40;
        }
        let stem_len = name.iter().rposition(|&c| c == '.').filter(|&i| i > 0).unwrap_or(name.len());
        if name.len() == term.len() || stem_len == term.len() {
            s += 50;
        }
    } else if contains(text, term) {
        s += 25;
    }
    // Shorter and shallower paths first among equals.
    let depth = text.iter().filter(|&&c| c == '/').count() as i64;
    s -= depth * 2 + text.len() as i64 / 16;
    Some(s)
}

fn contains(hay: &[char], needle: &[char]) -> bool {
    needle.len() <= hay.len() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Positions of `term` as a subsequence of `text[from..]`: the earliest-ending match, then
/// tightened from its end backwards so the matched span is as short as possible.
fn tight_match(term: &[char], text: &[char], from: usize) -> Option<Vec<usize>> {
    let mut end = None;
    let mut t = 0;
    for (i, &c) in text.iter().enumerate().skip(from) {
        if c == term[t] {
            t += 1;
            if t == term.len() {
                end = Some(i);
                break;
            }
        }
    }
    let end = end?;
    let mut positions = vec![0; term.len()];
    let mut k = term.len();
    let mut i = end + 1;
    while k > 0 {
        i -= 1;
        if text[i] == term[k - 1] {
            k -= 1;
            positions[k] = i;
        }
    }
    Some(positions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_of(paths: &[&str]) -> Vec<Indexed> {
        paths
            .iter()
            .enumerate()
            .map(|(i, p)| {
                indexed(TreeEntry {
                    rel: (*p).to_owned(),
                    is_dir: p.ends_with("/") || !p.contains('.'),
                    size: 1,
                    modified_ms: i as i64,
                })
            })
            .collect()
    }

    fn top(entries: &[Indexed], q: &str, n: usize) -> Vec<String> {
        rank(entries, q, n).0.into_iter().map(|f| f.path).collect()
    }

    #[test]
    fn ranking_prefers_names_word_starts_and_short_paths() {
        let entries = index_of(&[
            "docs/manual/index.md",
            "src/main.rs",
            "src/mailbox/agent.rs",
            "crates/codado-daemon/src/main_loop.rs",
            "src/domain/map.rs",
            "tests/main_test.rs",
            "README.md",
            "src/components/MentionPicker.tsx",
            "src/lib/mention-index.ts",
        ]);
        assert_eq!(top(&entries, "src/ma", 1), ["src/main.rs"]);
        assert_eq!(top(&entries, "main", 1), ["src/main.rs"]);
        assert_eq!(top(&entries, "readme", 1), ["README.md"]);
        // camelCase and dash word starts both count.
        let picks = top(&entries, "mp", 3);
        assert_eq!(picks[0], "src/components/MentionPicker.tsx", "{picks:?}");
        assert_eq!(top(&entries, "mention idx", 1), ["src/lib/mention-index.ts"], "terms are ANDed");
        // Not a subsequence: no match at all.
        assert!(top(&entries, "zzz", 5).is_empty());
        // Case-insensitive, both separators.
        assert_eq!(top(&entries, "SRC\\MAIN", 1), ["src/main.rs"]);
    }

    #[test]
    fn empty_query_lists_recent_files_and_limit_reports_more() {
        let entries = index_of(&["a.txt", "dir", "b.txt", "c.txt"]);
        let (files, more) = rank(&entries, "", 2);
        assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["c.txt", "b.txt"]);
        assert!(more);
        let (files, more) = rank(&entries, "   ", 10);
        assert_eq!(files.len(), 3, "directories are not recent files");
        assert!(!more);
    }

    #[test]
    fn tight_matches_pick_the_shortest_span() {
        let text: Vec<char> = "a/ab/abc".chars().collect();
        assert_eq!(tight_match(&['a', 'b', 'c'], &text, 0), Some(vec![5, 6, 7]));
        assert_eq!(tight_match(&['x'], &text, 0), None);
        assert_eq!(tight_match(&['a'], &text, 5), Some(vec![5]));
    }

    #[tokio::test]
    async fn the_index_is_cached_invalidated_and_refuses_protected_roots() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one.rs"), "").unwrap();
        std::fs::write(dir.path().join(".env"), "K=v").unwrap();
        let policy = ToolPolicy::default();
        let ix = FileIndex::default();
        let r = ix.query(dir.path(), &policy, "", 10).await.unwrap();
        assert_eq!(r.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["one.rs"], "secret files never listed");
        assert_eq!(ix.cached_dirs(), 1);
        // Cached: a new file does not show up until the index is invalidated.
        std::fs::write(dir.path().join("two.rs"), "").unwrap();
        assert_eq!(ix.query(dir.path(), &policy, "two", 10).await.unwrap().files.len(), 0);
        ix.invalidate();
        assert_eq!(ix.cached_dirs(), 0);
        assert_eq!(ix.query(dir.path(), &policy, "two", 10).await.unwrap().files[0].path, "two.rs");
        // A protected directory is not listed at all.
        let guarded = ToolPolicy::new([dir.path().to_path_buf()], Default::default());
        let err = ix.query(dir.path(), &guarded, "", 10).await.unwrap_err();
        assert!(err.contains("protected location"), "{err}");
    }
}
