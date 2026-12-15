//! The file history behind "rewind files" (docs/CHECKPOINTS_PLAN.md): one row per change a tool
//! (or a rewind) made to a file, with the digest of the content the file had before and, when it
//! was kept, the blob holding that content.
//!
//! Rows are written by the writer thread (`Op::RecordFileChanges`, `Op::PruneFileChanges`) and go
//! with their session in the purge rounds. Their blobs are references like any other: the blob
//! sweep keeps them (see `gc::referenced_among`).

use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashSet;

/// Why the prior content of a change was not kept, as stored in `dropped`.
pub mod dropped {
    /// Larger than `[checkpoints] max_file_mb`.
    pub const TOO_LARGE: &str = "too_large";
    /// Dropped to stay within `[checkpoints] session_budget_mb` (the oldest content goes first).
    pub const BUDGET: &str = "budget";
    /// Storing it failed (disk full...). Without a `before_sha`, nothing at all is known of the
    /// file before the change, not even whether it existed.
    pub const ERROR: &str = "error";
    /// The change is older than `[checkpoints] keep_days`: what is left of it is a stub, the
    /// latest such change of its file in its session, without content or prior digest, so that a
    /// rewind reaching back to it knows the file's earlier history is gone (see `prune`).
    pub const EXPIRED: &str = "expired";
    /// The message that made the change was erased for good (see `delete_message`).
    pub const ERASED: &str = "erased";
}

/// When the kept content of a session is over its budget, the oldest content is dropped until
/// it is back under this share of the budget, so dropping (which looks for other references to
/// the freed blobs) happens now and then rather than on every change.
const BUDGET_REFILL: f64 = 0.75;

/// One change to one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileChangeRecord {
    /// The order changes were recorded in (assigned by the store; ignored when inserting).
    pub id: i64,
    pub session_id: String,
    /// The message whose tool call made the change; `None` for a rewind's own changes.
    pub message_id: Option<String>,
    /// That message's `seq`; for a rewind, the seq the session's next message gets.
    pub seq: u64,
    pub call_id: Option<String>,
    /// `write`, `edit` or `rewind`.
    pub tool: String,
    /// Groups the changes one rewind made.
    pub rewind_id: Option<String>,
    /// The file, as the tool resolved it (absolute).
    pub path: String,
    /// Its folder, resolved through links, when the change was made.
    pub real_parent: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    /// sha256 of the content before the change; `None`: there was no file.
    pub before_sha: Option<String>,
    pub before_size: u64,
    /// The blob holding that content; `None` when it was not kept (see `dropped`).
    pub blob: Option<String>,
    /// Why the content is not kept (see [`dropped`]).
    pub dropped: Option<String>,
    /// sha256 of what the change wrote; `None`: the change deleted the file.
    pub after_sha: Option<String>,
}

const COLUMNS: &str = "id, session_id, message_id, seq, call_id, tool, rewind_id, path, real_parent, created_at, \
                       before_sha, before_size, blob, dropped, after_sha";

fn from_row(r: &Row<'_>) -> rusqlite::Result<FileChangeRecord> {
    Ok(FileChangeRecord {
        id: r.get(0)?,
        session_id: r.get(1)?,
        message_id: r.get(2)?,
        seq: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
        call_id: r.get(4)?,
        tool: r.get(5)?,
        rewind_id: r.get(6)?,
        path: r.get(7)?,
        real_parent: r.get(8)?,
        created_at: r.get(9)?,
        before_sha: r.get(10)?,
        before_size: u64::try_from(r.get::<_, i64>(11)?).unwrap_or(0),
        blob: r.get(12)?,
        dropped: r.get(13)?,
        after_sha: r.get(14)?,
    })
}

/// Inserts `rec` unless its session is gone (a tool that finished after its session was deleted:
/// the row would only wait for the next open to be purged). Returns whether it was inserted.
pub(crate) fn insert(conn: &Connection, rec: &FileChangeRecord) -> rusqlite::Result<bool> {
    let seq = i64::try_from(rec.seq).unwrap_or(i64::MAX);
    let size = i64::try_from(rec.before_size).unwrap_or(i64::MAX);
    let n = conn
        .prepare_cached(
            "INSERT INTO file_changes (session_id, message_id, seq, call_id, tool, rewind_id, path, real_parent,
                 created_at, before_sha, before_size, blob, dropped, after_sha)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14
             WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?1)",
        )?
        .execute(params![
            rec.session_id,
            rec.message_id,
            seq,
            rec.call_id,
            rec.tool,
            rec.rewind_id,
            rec.path,
            rec.real_parent,
            rec.created_at,
            rec.before_sha,
            size,
            rec.blob,
            rec.dropped,
            rec.after_sha,
        ])?;
    Ok(n > 0)
}

/// Keeps the content `session_id` holds within `budget` bytes: when it is over, the oldest kept
/// content is dropped until it is under [`BUDGET_REFILL`] of the budget. The digests that were
/// dropped are added to `freed` (blobs to delete once nothing else refers to them).
pub(crate) fn enforce_budget(conn: &Connection, session_id: &str, budget: u64, freed: &mut HashSet<String>) -> rusqlite::Result<()> {
    let total: i64 = conn
        .prepare_cached("SELECT COALESCE(SUM(before_size), 0) FROM file_changes WHERE session_id = ?1 AND blob IS NOT NULL")?
        .query_row([session_id], |r| r.get(0))?;
    let total = u64::try_from(total).unwrap_or(0);
    if total <= budget {
        return Ok(());
    }
    let target = (budget as f64 * BUDGET_REFILL) as u64;
    let mut excess = total.saturating_sub(target);
    let mut ids = Vec::new();
    {
        let mut stmt =
            conn.prepare_cached("SELECT id, blob, before_size FROM file_changes WHERE session_id = ?1 AND blob IS NOT NULL ORDER BY id")?;
        let mut rows = stmt.query([session_id])?;
        while excess > 0
            && let Some(row) = rows.next()?
        {
            ids.push(row.get::<_, i64>(0)?);
            freed.insert(row.get::<_, String>(1)?.to_ascii_lowercase());
            excess = excess.saturating_sub(u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0));
        }
    }
    let mut stmt = conn.prepare_cached("UPDATE file_changes SET blob = NULL, dropped = ?2 WHERE id = ?1")?;
    for id in ids {
        stmt.execute(params![id, dropped::BUDGET])?;
    }
    Ok(())
}

/// Drops the changes recorded before `before_ms`; their kept digests go into `freed`. The latest of
/// them for each file of a session stays as a stub ([`dropped::EXPIRED`]: no content, no prior
/// digest): a rewind whose range reaches back to it then shows the file as unavailable, where it
/// would otherwise take a later change for the first and restore an in-between version. So a file
/// keeps at most one stub per session, until its session goes. Returns how many changes went
/// (stubs made now included, earlier stubs not).
pub(crate) fn prune(conn: &Connection, before_ms: i64, freed: &mut HashSet<String>) -> rusqlite::Result<usize> {
    {
        let mut stmt = conn.prepare_cached("SELECT blob FROM file_changes WHERE created_at < ?1 AND blob IS NOT NULL")?;
        let mut rows = stmt.query([before_ms])?;
        while let Some(row) = rows.next()? {
            freed.insert(row.get::<_, String>(0)?.to_ascii_lowercase());
        }
    }
    let went: i64 = conn
        .prepare_cached("SELECT COUNT(*) FROM file_changes WHERE created_at < ?1 AND dropped IS NOT ?2")?
        .query_row(params![before_ms, dropped::EXPIRED], |r| r.get(0))?;
    const LATEST: &str = "SELECT MAX(id) FROM file_changes WHERE created_at < ?1 GROUP BY session_id, path";
    conn.prepare_cached(&format!(
        "UPDATE file_changes SET blob = NULL, before_sha = NULL, before_size = 0, dropped = ?2
         WHERE dropped IS NOT ?2 AND id IN ({LATEST})"
    ))?
    .execute(params![before_ms, dropped::EXPIRED])?;
    conn.prepare_cached(&format!("DELETE FROM file_changes WHERE created_at < ?1 AND id NOT IN ({LATEST})"))?.execute([before_ms])?;
    Ok(usize::try_from(went).unwrap_or(0))
}

/// Deletes the changes of one session (its purge); their kept digests go into `freed`.
pub(crate) fn delete_session(conn: &Connection, session_id: &str, freed: &mut HashSet<String>) -> rusqlite::Result<usize> {
    collect(conn, "SELECT blob FROM file_changes WHERE session_id = ?1 AND blob IS NOT NULL", session_id, freed)?;
    conn.prepare_cached("DELETE FROM file_changes WHERE session_id = ?1")?.execute([session_id])
}

/// Drops the content kept for the changes the calls of one message made (it is erased for good);
/// their digests go into `freed`. The rows stay, without content and marked
/// [`dropped::ERASED`]: a rewind whose range reaches back past the message then shows those files
/// as unavailable, where it would otherwise take a later change for the first and restore an
/// in-between version. Returns how many changes lost their content.
pub(crate) fn delete_message(conn: &Connection, message_id: &str, freed: &mut HashSet<String>) -> rusqlite::Result<usize> {
    collect(conn, "SELECT blob FROM file_changes WHERE message_id = ?1 AND blob IS NOT NULL", message_id, freed)?;
    conn.prepare_cached("UPDATE file_changes SET blob = NULL, dropped = ?2 WHERE message_id = ?1 AND blob IS NOT NULL")?
        .execute(params![message_id, dropped::ERASED])
}

fn collect(conn: &Connection, sql: &str, key: &str, freed: &mut HashSet<String>) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query([key])?;
    while let Some(row) = rows.next()? {
        freed.insert(row.get::<_, String>(0)?.to_ascii_lowercase());
    }
    Ok(())
}

/// Whether the file history still names the blob `sha` (indexed).
pub(crate) fn names_blob(conn: &Connection, sha: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM file_changes WHERE blob = ?1 LIMIT 1")?
        .query_row([sha], |r| r.get::<_, i64>(0))
        .optional()?
        .is_some())
}

/// Every change of `session_id`, in the order they were recorded.
pub(crate) fn of_session(conn: &Connection, session_id: &str) -> rusqlite::Result<Vec<FileChangeRecord>> {
    let mut stmt = conn.prepare_cached(&format!("SELECT {COLUMNS} FROM file_changes WHERE session_id = ?1 ORDER BY id"))?;
    let rows = stmt.query_map([session_id], from_row)?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::migrate(&mut conn).unwrap();
        conn.execute("INSERT INTO sessions (id, updated_at, data) VALUES ('s', 0, '{}')", []).unwrap();
        conn
    }

    fn rec(path: &str, blob: Option<&str>, size: u64, at: i64) -> FileChangeRecord {
        FileChangeRecord {
            session_id: "s".into(),
            message_id: Some("m".into()),
            tool: "edit".into(),
            path: path.into(),
            created_at: at,
            before_sha: blob.map(str::to_owned),
            before_size: size,
            blob: blob.map(str::to_owned),
            after_sha: Some("ff".repeat(32)),
            ..Default::default()
        }
    }

    #[test]
    fn rows_come_back_in_the_order_they_were_recorded() {
        let conn = db();
        for (i, p) in ["b", "a", "c"].iter().enumerate() {
            assert!(insert(&conn, &rec(p, None, 0, i as i64)).unwrap());
        }
        let rows = of_session(&conn, "s").unwrap();
        assert_eq!(rows.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);
        assert!(rows.windows(2).all(|w| w[0].id < w[1].id));
        assert_eq!(rows[0].after_sha.as_deref(), Some("ff".repeat(32).as_str()));
    }

    #[test]
    fn a_change_for_a_deleted_session_is_not_recorded() {
        let conn = db();
        let mut r = rec("a", None, 0, 1);
        r.session_id = "gone".into();
        assert!(!insert(&conn, &r).unwrap());
        assert!(of_session(&conn, "gone").unwrap().is_empty());
    }

    #[test]
    fn the_budget_drops_the_oldest_content_first_and_refills_with_room() {
        let conn = db();
        let sha = |c: char| c.to_string().repeat(64);
        for (i, c) in ['1', '2', '3', '4'].iter().enumerate() {
            insert(&conn, &rec("f", Some(&sha(*c)), 100, i as i64)).unwrap();
        }
        let mut freed = HashSet::new();
        enforce_budget(&conn, "s", 400, &mut freed).unwrap();
        assert!(freed.is_empty(), "at the budget: nothing goes");
        insert(&conn, &rec("f", Some(&sha('5')), 100, 5)).unwrap();
        enforce_budget(&conn, "s", 400, &mut freed).unwrap();
        // 500 kept, refilled to 300: the two oldest go.
        assert_eq!(freed, HashSet::from([sha('1'), sha('2')]));
        let rows = of_session(&conn, "s").unwrap();
        assert_eq!(rows.iter().filter(|r| r.blob.is_none()).count(), 2);
        assert!(rows[..2].iter().all(|r| r.dropped.as_deref() == Some(dropped::BUDGET)));
        assert!(rows[0].before_sha.is_some(), "the digest stays: the plan still knows what was there");
    }

    #[test]
    fn pruning_and_deleting_report_the_content_they_free() {
        let conn = db();
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        insert(&conn, &rec("f", Some(&a), 1, 10)).unwrap();
        insert(&conn, &rec("g", Some(&b), 1, 20)).unwrap();
        let mut freed = HashSet::new();
        assert_eq!(prune(&conn, 15, &mut freed).unwrap(), 1);
        assert_eq!(freed, HashSet::from([a.clone()]));
        assert!(names_blob(&conn, &b).unwrap() && !names_blob(&conn, &a).unwrap());
        // "f" stays as a stub of its expired change.
        assert_eq!(of_session(&conn, "s").unwrap()[0].dropped.as_deref(), Some(dropped::EXPIRED));
        freed.clear();
        assert_eq!(delete_message(&conn, "m", &mut freed).unwrap(), 1);
        assert_eq!(freed, HashSet::from([b]));
        assert!(of_session(&conn, "s").unwrap().iter().all(|r| r.blob.is_none()));
        insert(&conn, &rec("h", None, 0, 30)).unwrap();
        assert_eq!(delete_session(&conn, "s", &mut freed).unwrap(), 3);
        assert!(of_session(&conn, "s").unwrap().is_empty());
    }
}
