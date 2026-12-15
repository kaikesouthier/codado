//! Connection setup and forward-only schema migrations keyed on `PRAGMA user_version`.

use crate::{Result, SqlCtx, StoreError};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

/// Each entry migrates from version `i` to `i + 1`. Never edit a shipped entry; append a new one.
const MIGRATIONS: &[&str] = &[V1, V2];

/// The schema version (`PRAGMA user_version`) this build creates and understands.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

const V1: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE sessions (
    id            TEXT PRIMARY KEY NOT NULL,
    updated_at    INTEGER NOT NULL,
    group_id      TEXT,
    message_count INTEGER NOT NULL DEFAULT 0,
    data          TEXT NOT NULL
);
CREATE INDEX sessions_by_updated ON sessions (updated_at, id);
CREATE INDEX sessions_by_group ON sessions (group_id) WHERE group_id IS NOT NULL;

CREATE TABLE messages (
    id         TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL,
    seq        INTEGER NOT NULL,
    data       TEXT NOT NULL,
    UNIQUE (session_id, seq)
);

-- A rowid table on purpose: WITHOUT ROWID keeps only ~1 KB of a row on its B-tree page and
-- pushes the rest to a mostly empty overflow page, which doubled the file size for typical
-- 1-4 KB parts. Table leaves keep up to ~4 KB inline.
CREATE TABLE parts (
    message_id TEXT NOT NULL,
    idx        INTEGER NOT NULL,
    data       TEXT NOT NULL,
    UNIQUE (message_id, idx)
);

CREATE TABLE attachments (
    id         TEXT PRIMARY KEY NOT NULL,
    session_id TEXT,
    sha256     TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    data       TEXT NOT NULL
);
CREATE INDEX attachments_by_session ON attachments (session_id) WHERE session_id IS NOT NULL;
CREATE INDEX attachments_by_sha ON attachments (sha256);
"#;

/// v2: full-text search (see `search.rs`) and an index on message times (`usage.rs`).
/// The FTS5 table keeps its own copy of the folded tokens and deletes with `secure-delete`, so
/// a deleted session's words leave the index at once (a contentless table cannot do that: it
/// only tombstones deleted rows and keeps their terms until a merge). Existing titles and
/// Text/Reasoning parts are queued in `search_pending` here; the writer indexes them in bounded
/// rounds after the open (the back-fill), so a large database opens without waiting for it.
/// `messages.created_at` is a virtual column computed from the header JSON, so no write path
/// has to maintain it.
const V2: &str = r#"
CREATE TABLE search_docs (
    id         INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL,
    doc        TEXT NOT NULL,
    idx        INTEGER NOT NULL,
    hash       INTEGER NOT NULL,
    UNIQUE (doc, idx)
);
CREATE INDEX search_docs_by_session ON search_docs (session_id);

CREATE VIRTUAL TABLE search_fts USING fts5 (
    title, body, thinking,
    tokenize = 'ascii'
);
INSERT INTO search_fts (search_fts, rank) VALUES ('secure-delete', 1);

CREATE TABLE search_pending (
    doc TEXT NOT NULL,
    idx INTEGER NOT NULL,
    PRIMARY KEY (doc, idx)
) WITHOUT ROWID;

INSERT OR IGNORE INTO search_pending (doc, idx)
    SELECT message_id, idx FROM parts
    WHERE (CASE WHEN json_valid(data) THEN json_extract(data, '$.type') END) IN ('text', 'reasoning');
INSERT OR IGNORE INTO search_pending (doc, idx) SELECT id, -1 FROM sessions;

ALTER TABLE messages ADD COLUMN created_at INTEGER
    GENERATED ALWAYS AS (CASE WHEN json_valid(data) THEN json_extract(data, '$.created_at') END) VIRTUAL;
CREATE INDEX messages_by_created ON messages (created_at);
"#;

/// The file history behind "rewind files" (`file_changes.rs`, docs/CHECKPOINTS_PLAN.md). Created
/// on every open when missing, outside the numbered migrations: the schema version stays, so an
/// older daemon still opens the database (it ignores the table; rows of sessions it deletes are
/// purged at the next open of a newer one, and content its blob sweep removed reads as lost).
const FILE_CHANGES: &str = r#"
CREATE TABLE IF NOT EXISTS file_changes (
    id          INTEGER PRIMARY KEY,
    session_id  TEXT NOT NULL,
    message_id  TEXT,
    seq         INTEGER NOT NULL,
    call_id     TEXT,
    tool        TEXT NOT NULL,
    rewind_id   TEXT,
    path        TEXT NOT NULL,
    real_parent TEXT,
    created_at  INTEGER NOT NULL,
    before_sha  TEXT,
    before_size INTEGER NOT NULL DEFAULT 0,
    blob        TEXT,
    dropped     TEXT,
    after_sha   TEXT
);
CREATE INDEX IF NOT EXISTS file_changes_by_session ON file_changes (session_id, id);
CREATE INDEX IF NOT EXISTS file_changes_by_message ON file_changes (message_id) WHERE message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS file_changes_by_blob ON file_changes (blob) WHERE blob IS NOT NULL;
CREATE INDEX IF NOT EXISTS file_changes_by_time ON file_changes (created_at);
"#;

pub(crate) const WRITER_BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const READER_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn open_writer(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(path, flags)
        .ctx_with(|| format!("open {}", path.display()))?;
    conn.busy_timeout(WRITER_BUSY_TIMEOUT).ctx("set busy_timeout")?;
    let mode: String = conn
        .pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))
        .ctx("enable WAL")?;
    if !mode.eq_ignore_ascii_case("wal") {
        tracing::warn!(%mode, "sqlite refused WAL journal mode; continuing with {mode}");
    }
    // `secure_delete` makes SQLite overwrite deleted and replaced content with zeros in the
    // database pages instead of leaving it in free space (SEC-SECRETS-16). The WAL keeps earlier
    // page images until it is truncated, which the writer does after a session delete.
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = OFF;
         PRAGMA secure_delete = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16384;
         PRAGMA journal_size_limit = 67108864;",
    )
    .ctx("configure writer connection")?;
    conn.set_prepared_statement_cache_capacity(32);
    migrate(&mut conn)?;
    Ok(conn)
}

pub(crate) fn open_reader(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .ctx_with(|| format!("open {} read-only", path.display()))?;
    conn.busy_timeout(READER_BUSY_TIMEOUT).ctx("set busy_timeout")?;
    conn.execute_batch("PRAGMA temp_store = MEMORY;")
        .ctx("configure reader connection")?;
    conn.set_prepared_statement_cache_capacity(16);
    Ok(conn)
}

/// Connection used only for background `wal_checkpoint(PASSIVE)` calls.
pub(crate) fn open_checkpointer(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .ctx_with(|| format!("open {} for checkpoints", path.display()))?;
    conn.busy_timeout(READER_BUSY_TIMEOUT).ctx("set busy_timeout")?;
    // Matches the writer, so checkpoints fsync the database file like automatic ones would.
    conn.execute_batch("PRAGMA synchronous = NORMAL;").ctx("configure checkpoint connection")?;
    Ok(conn)
}

/// Fills `last_user_at` of sessions from before it existed, from their newest message by the user.
/// Data, not schema: the schema version stays, so an older daemon can still open the database.
const BACKFILL_LAST_USER_AT: &str = r#"
UPDATE sessions
SET data = json_set(data, '$.last_user_at', (
    SELECT MAX(m.created_at) FROM messages m
    WHERE m.session_id = sessions.id
      AND json_valid(m.data)
      AND json_extract(m.data, '$.role') = 'user'
      AND COALESCE(json_extract(m.data, '$.origin'), 'user') = 'user'))
WHERE json_valid(data)
  AND json_type(data, '$.last_user_at') IS NULL
  AND EXISTS (
    SELECT 1 FROM messages m
    WHERE m.session_id = sessions.id
      AND json_valid(m.data)
      AND json_extract(m.data, '$.role') = 'user'
      AND COALESCE(json_extract(m.data, '$.origin'), 'user') = 'user');
INSERT INTO meta (key, value) VALUES ('backfilled_last_user_at', '1');
"#;

pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    // IMMEDIATE takes the write lock up front so two processes opening the same fresh database
    // cannot both run the same migration.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .ctx("begin migration")?;
    let current: i64 = tx
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .ctx("read user_version")?;
    if current > SCHEMA_VERSION {
        return Err(StoreError::Sqlite(format!(
            "database schema version {current} is newer than this build supports \
             ({SCHEMA_VERSION}); upgrade codado"
        )));
    }
    let start = usize::try_from(current).map_err(|_| {
        StoreError::Sqlite(format!("database has an invalid schema version {current}"))
    })?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(start) {
        let to = i as i64 + 1;
        tx.execute_batch(sql).ctx_with(|| format!("migrate schema to v{to}"))?;
        tx.pragma_update(None, "user_version", to)
            .ctx_with(|| format!("set user_version {to}"))?;
    }
    if start < MIGRATIONS.len() {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [SCHEMA_VERSION.to_string()],
        )
        .ctx("record schema version")?;
        tracing::info!(from = current, to = SCHEMA_VERSION, "migrated store schema");
    }
    let backfilled: bool = tx
        .query_row("SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'backfilled_last_user_at')", [], |r| r.get(0))
        .ctx("read backfill state")?;
    if !backfilled {
        tx.execute_batch(BACKFILL_LAST_USER_AT).ctx("backfill last_user_at")?;
    }
    tx.execute_batch(FILE_CHANGES).ctx("create the file history")?;
    tx.commit().ctx("commit migration")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_empty_database_and_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        migrate(&mut conn).unwrap();
        let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let recorded: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(recorded, SCHEMA_VERSION.to_string());
        for table in ["sessions", "messages", "parts", "attachments", "meta", "search_docs", "search_pending", "search_fts", "file_changes"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{table} missing");
        }
    }

    #[test]
    fn the_writer_connection_zeroes_deleted_content() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_writer(&dir.path().join("codado.db")).unwrap();
        let on: i64 = conn.pragma_query_value(None, "secure_delete", |r| r.get(0)).unwrap();
        assert_eq!(on, 1, "secure_delete must be ON for the writer connection");
    }

    #[test]
    fn the_search_index_deletes_securely() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let on: i64 = conn
            .query_row("SELECT v FROM search_fts_config WHERE k = 'secure-delete'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(on, 1, "FTS5 secure-delete must be on, or deleted words stay in the index");
    }

    #[test]
    fn refuses_newer_schema() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        let err = migrate(&mut conn).unwrap_err().to_string();
        assert!(err.contains("newer"), "{err}");
    }

    #[test]
    fn load_query_walks_indexes_without_sorting() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", crate::reader::PARTS_FOR_SESSION))
            .unwrap()
            .query_map(["ses_x"], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let plan = plan.join(" | ");
        assert!(!plan.contains("TEMP B-TREE"), "load query sorts: {plan}");
    }
}
