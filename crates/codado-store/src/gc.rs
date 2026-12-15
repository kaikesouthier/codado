//! Blob garbage collection: finding the blob files that nothing refers to any more.
//!
//! A blob is referenced while an attachment row names its digest (`attachments.sha256`), a row of
//! the file history keeps it (`file_changes.blob`), or while
//! the JSON of a part (`full_output_blob`, `attachment.sha256`, `output.attachments[].sha256`) or
//! of a session row contains it. Parts and sessions are searched for any 64-digit hex token
//! instead of being parsed by field name, so a field added later can only keep more blobs alive,
//! never lose one that is still in use.
//!
//! Everything here only decides; the writer thread unlinks the files after the transaction that
//! removed the last reference has committed (see `writer.rs`).

use crate::blobs::{BlobPins, blob_path, normalize_sha};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Orphan sweeps only delete blobs at least this old, on top of the in-process pins. The pins
/// cannot see a writer in another process (a CLI that opened the same data directory), and a file
/// that was reused is touched on every write, so age covers that gap.
pub(crate) const ORPHAN_MIN_AGE: Duration = Duration::from_secs(60 * 60);

/// The sweep `Store::open` queues runs only when the last one is older than this: it reads every
/// part, which is not worth repeating on each start of the daemon or of a short-lived CLI.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// `meta` key holding the unix time (seconds) of the last blob sweep.
const LAST_SWEEP_KEY: &str = "last_blob_sweep";

/// Whether the last sweep is at least [`SWEEP_EVERY`] ago (or was never recorded, or is dated in
/// the future because the clock moved back).
pub(crate) fn sweep_due(conn: &Connection) -> rusqlite::Result<bool> {
    let last: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [LAST_SWEEP_KEY], |row| row.get(0))
        .optional()?;
    let now = unix_seconds();
    Ok(last
        .and_then(|value| value.trim().parse::<u64>().ok())
        .is_none_or(|at| at > now || now - at >= SWEEP_EVERY.as_secs()))
}

/// Records that a sweep ran now.
pub(crate) fn record_sweep(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        rusqlite::params![LAST_SWEEP_KEY, unix_seconds().to_string()],
    )
    .map(drop)
}

fn unix_seconds() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What one [`crate::Store::collect_blobs`] run found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlobGcReport {
    /// Blob files looked at.
    pub scanned: u64,
    /// Kept because an attachment row, a part or a session still refers to them.
    pub referenced: u64,
    /// Kept because they are younger than the minimum age.
    pub too_young: u64,
    /// Kept because a writer has just stored them and has not recorded the reference yet.
    pub pinned: u64,
    /// Deleted.
    pub removed: u64,
    /// Bytes the deleted files occupied.
    pub bytes_freed: u64,
    /// Could not be deleted (they stay and are tried again by the next run).
    pub failed: u64,
}

/// Calls `found` with the lowercase digest of every 64-digit hex token in `text`.
///
/// A token is a maximal run of hex digits. A run of exactly 64 is one digest; a longer run yields
/// its first and last 64 digits, because a digest can sit right after an escape that ends in a
/// hex letter (`\b`, or `\u001b`) without a separator. Longer hex dumps are not mistaken for a
/// lot of digests: they yield two at most.
pub(crate) fn for_each_digest(text: &[u8], mut found: impl FnMut(&str)) {
    let mut emit = |window: &[u8]| {
        let mut digest = [0u8; 64];
        for (out, byte) in digest.iter_mut().zip(window) {
            *out = byte.to_ascii_lowercase();
        }
        // Only ASCII hex digits went in.
        if let Ok(digest) = std::str::from_utf8(&digest) {
            found(digest);
        }
    };
    let mut i = 0;
    while i < text.len() {
        if !text[i].is_ascii_hexdigit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < text.len() && text[i].is_ascii_hexdigit() {
            i += 1;
        }
        if i - start >= 64 {
            emit(&text[start..start + 64]);
            if i - start > 64 {
                emit(&text[i - 64..i]);
            }
        }
    }
}

/// The members of `candidates` (lowercase digests) that something in the database still refers to.
pub(crate) fn referenced_among(
    conn: &Connection,
    candidates: &HashSet<String>,
) -> rusqlite::Result<HashSet<String>> {
    let mut found = HashSet::new();
    if candidates.is_empty() {
        return Ok(found);
    }
    // Attachment rows: an index-only scan.
    {
        let mut stmt = conn.prepare("SELECT DISTINCT sha256 FROM attachments")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let sha = row.get_ref(0)?.as_str()?.to_ascii_lowercase();
            if candidates.contains(&sha) {
                found.insert(sha);
            }
        }
    }
    // The file history (indexed by blob).
    for sha in candidates {
        if !found.contains(sha) && crate::file_changes::names_blob(conn, sha)? {
            found.insert(sha.clone());
        }
    }
    // Part and session JSON. Stops as soon as every candidate is known to be in use.
    for sql in ["SELECT data FROM parts", "SELECT data FROM sessions"] {
        if found.len() == candidates.len() {
            break;
        }
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let data = row.get_ref(0)?.as_bytes()?;
            for_each_digest(data, |digest| {
                if candidates.contains(digest) && !found.contains(digest) {
                    found.insert(digest.to_owned());
                }
            });
            if found.len() == candidates.len() {
                break;
            }
        }
    }
    Ok(found)
}

/// Adds the digests a message's rows refer to: the attachments it names and the JSON of its parts.
/// Called before the message is erased.
pub(crate) fn message_digests(
    conn: &Connection,
    message_id: &str,
    attachments: &[String],
    out: &mut HashSet<String>,
) -> rusqlite::Result<()> {
    {
        let mut stmt = conn.prepare_cached("SELECT sha256 FROM attachments WHERE id = ?1")?;
        for id in attachments {
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                out.insert(row.get_ref(0)?.as_str()?.to_ascii_lowercase());
            }
        }
    }
    let mut stmt = conn.prepare_cached("SELECT data FROM parts WHERE message_id = ?1")?;
    let mut rows = stmt.query([message_id])?;
    while let Some(row) = rows.next()? {
        for_each_digest(row.get_ref(0)?.as_bytes()?, |digest| {
            out.insert(digest.to_owned());
        });
    }
    Ok(())
}

/// Adds the digests a session's own row refers to (its JSON). Called before the row is deleted;
/// the digests of the session's parts and attachment rows are collected as those go, in the
/// background rounds of `purge`. A digest that no longer has a blob file is ignored later.
pub(crate) fn session_row_digests(conn: &Connection, session_id: &str, out: &mut HashSet<String>) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached("SELECT data FROM sessions WHERE id = ?1")?;
    let mut rows = stmt.query([session_id])?;
    while let Some(row) = rows.next()? {
        for_each_digest(row.get_ref(0)?.as_bytes()?, |digest| {
            out.insert(digest.to_owned());
        });
    }
    Ok(())
}

/// The blob files among `candidates` that nothing refers to, sorted. Candidates without a file
/// are dropped first, so the (full-table) search for references runs only when there is
/// something to delete.
pub(crate) fn unreferenced(
    conn: &Connection,
    blobs_dir: &Path,
    candidates: HashSet<String>,
) -> rusqlite::Result<Vec<String>> {
    let candidates: HashSet<String> = candidates
        .into_iter()
        .filter(|sha| normalize_sha(sha).is_ok() && blob_path(blobs_dir, sha).is_file())
        .collect();
    let in_use = referenced_among(conn, &candidates)?;
    let mut orphans: Vec<String> = candidates.difference(&in_use).cloned().collect();
    orphans.sort();
    Ok(orphans)
}

/// One blob file on disk.
struct BlobFile {
    sha: String,
    modified: Option<SystemTime>,
}

/// Every blob file under `blobs_dir` (`<2 hex>/<64 hex>`, lowercase). Temp files and anything
/// else that is not named after its digest are not blobs and are left alone.
fn list_blobs(blobs_dir: &Path) -> Vec<BlobFile> {
    let mut out = Vec::new();
    let Ok(shards) = fs::read_dir(blobs_dir) else { return out };
    for shard in shards.filter_map(Result::ok) {
        let shard_name = shard.file_name();
        let Some(shard_name) = shard_name.to_str() else { continue };
        if shard_name.len() != 2 || !shard.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(shard.path()) else { continue };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let is_blob = name.len() == 64
                && name.starts_with(shard_name)
                && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            let Ok(meta) = entry.metadata() else { continue };
            if is_blob && meta.is_file() {
                out.push(BlobFile { sha: name.to_owned(), modified: meta.modified().ok() });
            }
        }
    }
    out
}

/// Plans an orphan sweep: the blobs at least `min_age` old that nothing refers to and that no
/// writer has pinned. Fills in the counters that are known before anything is deleted.
pub(crate) fn plan_orphan_sweep(
    conn: &Connection,
    blobs_dir: &Path,
    pins: &BlobPins,
    min_age: Duration,
    report: &mut BlobGcReport,
) -> rusqlite::Result<Vec<String>> {
    let files = list_blobs(blobs_dir);
    report.scanned = files.len() as u64;
    let now = SystemTime::now();
    // A file whose age cannot be read, or that is dated in the future, counts as young.
    let (old, young): (Vec<BlobFile>, Vec<BlobFile>) = files.into_iter().partition(|file| {
        file.modified.and_then(|at| now.duration_since(at).ok()).is_some_and(|age| age >= min_age)
    });
    report.too_young = young.len() as u64;
    let candidates: HashSet<String> = old.into_iter().map(|file| file.sha).collect();
    let in_use = referenced_among(conn, &candidates)?;
    report.referenced = in_use.len() as u64;
    let mut orphans = Vec::new();
    for sha in candidates.difference(&in_use) {
        if pins.is_pinned(sha) {
            report.pinned += 1;
        } else {
            orphans.push(sha.clone());
        }
    }
    orphans.sort();
    Ok(orphans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digests(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for_each_digest(text.as_bytes(), |d| out.push(d.to_owned()));
        out
    }

    const A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn finds_digests_by_shape_not_by_field_name() {
        assert_eq!(digests(&format!(r#"{{"full_output_blob":"{A}"}}"#)), [A]);
        assert_eq!(digests(&format!(r#"{{"sha256":"{}"}}"#, A.to_uppercase())), [A]);
        assert_eq!(digests(&format!("a {A} b {A}")), [A, A]);
        // Nested JSON strings, as in a tool call's `input`.
        assert_eq!(digests(&format!(r#"{{"input":"{{\"sha\":\"{A}\"}}"}}"#)), [A]);
    }

    #[test]
    fn ignores_runs_of_the_wrong_length() {
        assert!(digests(&"a".repeat(63)).is_empty());
        assert!(digests("").is_empty());
        assert!(digests("not hex at all, g".repeat(10).as_str()).is_empty());
    }

    #[test]
    fn a_digest_glued_to_an_escape_is_still_found() {
        // JSON escapes `\\u001b` and `\\b` end in hex digits that run into the digest.
        assert!(digests(&format!("\\u001b{A}")).contains(&A.to_owned()));
        assert!(digests(&format!("{A}\\b")).contains(&A.to_owned()));
        assert!(digests(&format!("\\b{A}")).contains(&A.to_owned()));
        // A long hex dump yields at most two windows, not one per position.
        assert_eq!(digests(&"ab".repeat(5_000)).len(), 2);
    }
}
