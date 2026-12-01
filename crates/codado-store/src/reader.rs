//! Read-only connection pool and the read queries. Callers run these inside
//! `tokio::task::spawn_blocking`.

use crate::schema::open_reader;
use crate::{Result, SqlCtx};
use codado_core::{AttachmentMeta, Message, Part, Session, SessionId};
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// A part index further than this past the previous one is treated as corruption rather than
/// padded with placeholders (which could otherwise allocate without bound).
const MAX_PART_GAP: usize = 10_000;

pub(crate) const PARTS_FOR_SESSION: &str = "SELECT p.message_id, p.idx, p.data
     FROM messages m JOIN parts p ON p.message_id = m.id
     WHERE m.session_id = ?1
     ORDER BY m.seq, p.idx";

pub(crate) struct ReadPool {
    path: PathBuf,
    max: usize,
    state: Mutex<PoolState>,
    available: Condvar,
}

struct PoolState {
    idle: Vec<Connection>,
    open: usize,
}

struct Pooled<'a> {
    pool: &'a ReadPool,
    conn: Option<Connection>,
}

impl Drop for Pooled<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if !conn.is_autocommit() {
                // A query bailed out mid-transaction; never hand a stale snapshot to the next user.
                let _ = conn.execute_batch("ROLLBACK");
            }
            self.pool.lock().idle.push(conn);
            self.pool.available.notify_one();
        }
    }
}

impl ReadPool {
    pub(crate) fn new(path: PathBuf, max: usize) -> Self {
        Self {
            path,
            max: max.max(1),
            state: Mutex::new(PoolState { idle: Vec::new(), open: 0 }),
            available: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let pooled = self.acquire()?;
        f(pooled.conn.as_ref().expect("a pooled connection is present until drop"))
    }

    fn acquire(&self) -> Result<Pooled<'_>> {
        let mut state = self.lock();
        loop {
            if let Some(conn) = state.idle.pop() {
                return Ok(Pooled { pool: self, conn: Some(conn) });
            }
            if state.open < self.max {
                state.open += 1;
                drop(state);
                return match open_reader(&self.path) {
                    Ok(conn) => Ok(Pooled { pool: self, conn: Some(conn) }),
                    Err(e) => {
                        self.lock().open -= 1;
                        self.available.notify_one();
                        Err(e)
                    }
                };
            }
            state = self.available.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Closes idle connections so the writer can be the last connection to close (which lets
    /// SQLite checkpoint and remove the WAL file).
    pub(crate) fn close_idle(&self) {
        let idle = {
            let mut state = self.lock();
            let idle = std::mem::take(&mut state.idle);
            state.open -= idle.len();
            idle
        };
        drop(idle);
    }
}

fn row_str<'r>(row: &'r rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<&'r str> {
    Ok(row.get_ref(idx)?.as_str()?)
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

pub(crate) fn list_sessions(conn: &Connection) -> Result<Vec<Session>> {
    let mut stmt = conn
        .prepare_cached("SELECT id, data, message_count FROM sessions ORDER BY updated_at DESC, id DESC")
        .ctx("list sessions")?;
    let mut rows = stmt.query([]).ctx("list sessions")?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ctx("list sessions")? {
        let id = row_str(row, 0).ctx("list sessions")?;
        match serde_json::from_str::<Session>(row_str(row, 1).ctx("list sessions")?) {
            Ok(mut session) => {
                session.message_count = count(row.get(2).ctx("list sessions")?);
                out.push(session);
            }
            Err(e) => tracing::warn!(session = id, error = %e, "skipping unreadable session row"),
        }
    }
    Ok(out)
}

pub(crate) fn get_session(conn: &Connection, id: &str) -> Result<Option<Session>> {
    let mut stmt = conn
        .prepare_cached("SELECT data, message_count FROM sessions WHERE id = ?1")
        .ctx("get session")?;
    let mut rows = stmt.query([id]).ctx("get session")?;
    let Some(row) = rows.next().ctx("get session")? else {
        return Ok(None);
    };
    let mut session: Session = serde_json::from_str(row_str(row, 0).ctx("get session")?)?;
    session.message_count = count(row.get(1).ctx("get session")?);
    Ok(Some(session))
}

pub(crate) fn attachment(conn: &Connection, id: &str) -> Result<Option<AttachmentMeta>> {
    let mut stmt = conn
        .prepare_cached("SELECT data FROM attachments WHERE id = ?1")
        .ctx("get attachment")?;
    let mut rows = stmt.query([id]).ctx("get attachment")?;
    let Some(row) = rows.next().ctx("get attachment")? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(row_str(row, 0).ctx("get attachment")?)?))
}

#[allow(clippy::large_enum_variant, reason = "almost every slot is Loaded; boxing would add an allocation per message")]
enum Slot {
    Loaded(Message),
    /// Header row that failed to parse; kept so its parts can still be matched and dropped.
    Skipped(String),
}

impl Slot {
    fn id(&self) -> &str {
        match self {
            Slot::Loaded(m) => m.id.as_str(),
            Slot::Skipped(id) => id,
        }
    }
}

pub(crate) fn load_messages(conn: &Connection, session_id: &str) -> Result<Vec<Message>> {
    // One snapshot for both queries, so a message committed in between cannot show up with
    // parts but without its header (or vice versa).
    let tx = conn.unchecked_transaction().ctx("begin read")?;
    let mut slots: Vec<Slot> = Vec::new();
    {
        let mut stmt = tx
            .prepare_cached("SELECT id, seq, data FROM messages WHERE session_id = ?1 ORDER BY seq")
            .ctx("load messages")?;
        let mut rows = stmt.query([session_id]).ctx("load messages")?;
        while let Some(row) = rows.next().ctx("load messages")? {
            let id = row_str(row, 0).ctx("load messages")?;
            let seq: i64 = row.get(1).ctx("load messages")?;
            match serde_json::from_str::<Message>(row_str(row, 2).ctx("load messages")?) {
                Ok(mut message) => {
                    // The indexed columns are authoritative for placement.
                    message.seq = count(seq);
                    if message.session_id.as_str() != session_id {
                        message.session_id = SessionId::from(session_id);
                    }
                    message.parts.clear();
                    slots.push(Slot::Loaded(message));
                }
                Err(e) => {
                    tracing::warn!(message = id, error = %e, "skipping unreadable message row");
                    slots.push(Slot::Skipped(id.to_owned()));
                }
            }
        }
    }
    {
        let mut stmt = tx.prepare_cached(PARTS_FOR_SESSION).ctx("load parts")?;
        let mut rows = stmt.query([session_id]).ctx("load parts")?;
        let mut cursor = 0usize;
        let mut fallback: Option<HashMap<String, usize>> = None;
        while let Some(row) = rows.next().ctx("load parts")? {
            let message_id = row_str(row, 0).ctx("load parts")?;
            // Both queries walk the session in seq order, so a forward-only cursor matches every
            // part to its message in O(messages + parts) total.
            while cursor < slots.len() && slots[cursor].id() != message_id {
                cursor += 1;
            }
            let slot_idx = if cursor < slots.len() {
                cursor
            } else {
                let map = fallback.get_or_insert_with(|| {
                    slots.iter().enumerate().map(|(i, s)| (s.id().to_owned(), i)).collect()
                });
                match map.get(message_id) {
                    Some(&i) => i,
                    None => continue,
                }
            };
            let Slot::Loaded(message) = &mut slots[slot_idx] else { continue };
            let idx: i64 = row.get(1).ctx("load parts")?;
            let Ok(idx) = usize::try_from(idx) else {
                tracing::warn!(message = message_id, idx, "skipping part with negative index");
                continue;
            };
            let parts = &mut message.parts;
            if idx > parts.len() + MAX_PART_GAP {
                tracing::warn!(message = message_id, idx, "skipping part with implausible index");
                continue;
            }
            let part = match serde_json::from_str::<Part>(row_str(row, 2).ctx("load parts")?) {
                Ok(part) => part,
                Err(e) => {
                    tracing::warn!(message = message_id, idx, error = %e, "unreadable part row");
                    Part::Unknown
                }
            };
            // Keep `parts[i]` aligned with the stored index even if an index is missing, since
            // the daemon and the event stream address parts by index.
            if idx >= parts.len() {
                parts.resize(idx, Part::Unknown);
                parts.push(part);
            } else {
                parts[idx] = part;
            }
        }
    }
    tx.commit().ctx("end read")?;
    Ok(slots
        .into_iter()
        .filter_map(|s| match s {
            Slot::Loaded(m) => Some(m),
            Slot::Skipped(_) => None,
        })
        .collect())
}
