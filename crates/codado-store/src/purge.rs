//! Deleting a session's rows in the background (docs/BACKLOG.md, item 2).
//!
//! [`crate::Store::delete_session`] removes only the session row and the session's search
//! documents, in one small transaction: the session is gone from every listing and from search
//! when it returns. Its messages, parts and attachment rows, tens of megabytes for a long session,
//! go here afterwards in bounded rounds. Each round is a transaction of its own between the
//! callers' batches, so other sessions' writes wait for one round at most instead of the whole
//! delete (measured before this: 2.4 s for a 10 000-message session, with every other session's
//! writes stuck for as long).
//!
//! Rows left without a session row are found again when the store opens, so a crash in the middle
//! only delays the rest; blobs whose last reference went in a round before the crash are left for
//! the periodic orphan sweep. A round never deletes anything of a session that still has its row
//! (a delete whose transaction did not commit).

use crate::gc;
use crate::writer::WriteResult;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Messages, with their parts and search entries, deleted by the first round. Search's
/// `secure-delete` is the costly part, and `secure_delete` zeroes what each round frees, so a round
/// costs what its messages weigh: 100 small ones take well under 200 ms, but 100 of an agent's
/// (tool output of tens of kilobytes) held the writer, and every running session's writes, for over
/// half a second. The size adapts to [`ROUND_TARGET`] from here: see [`PurgeQueue::took`].
pub(crate) const ROUND_MESSAGES: i64 = 25;
/// How long a round should hold the writer: running sessions' writes wait for it.
const ROUND_TARGET: Duration = Duration::from_millis(40);
/// The bounds of the adapted round size.
const ROUND_MIN: i64 = 5;
const ROUND_MAX: i64 = 400;
/// What one round adds to the WAL, roughly, for the background checkpointer's accounting.
pub(crate) const ROUND_WAL_ESTIMATE: u64 = 1 << 20;
/// Under constant load a round still runs once the previous one is this old.
const STARVED: Duration = Duration::from_millis(100);
/// After a failed round, the next one waits this long.
const RETRY_AFTER: Duration = Duration::from_secs(1);

struct Purge {
    id: String,
    /// Blob digests the deleted rows named, checked for other references once the session is done.
    candidates: HashSet<String>,
}

/// The deleted sessions whose rows are still being removed, oldest first, and the callers waiting
/// for all of them to be gone ([`crate::Store::purged`]).
#[derive(Default)]
pub(crate) struct PurgeQueue {
    sessions: VecDeque<Purge>,
    waiters: Vec<oneshot::Sender<WriteResult>>,
    last_round: Option<Instant>,
    retry_at: Option<Instant>,
    /// Messages per round, adapted to how long rounds take (None: [`ROUND_MESSAGES`]).
    limit: Option<i64>,
}

/// What one round did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Round {
    /// Messages were deleted and more remain.
    More,
    /// Nothing of the session is left; these blob files are no longer referred to by anything.
    Done { orphans: Vec<String> },
    /// The session still has its row: its delete did not commit. Nothing was touched.
    Live,
    /// Nothing is queued.
    Idle,
}

impl PurgeQueue {
    pub(crate) fn new(orphans: Vec<String>) -> Self {
        let mut queue = Self::default();
        for id in orphans {
            queue.push(id, HashSet::new());
        }
        queue
    }

    /// Queues a deleted session, with the blob digests its session row named.
    pub(crate) fn push(&mut self, id: String, candidates: HashSet<String>) {
        match self.sessions.iter_mut().find(|p| p.id == id) {
            Some(p) => p.candidates.extend(candidates),
            None => self.sessions.push_back(Purge { id, candidates }),
        }
    }

    pub(crate) fn has_work(&self) -> bool {
        !self.sessions.is_empty()
    }

    /// Whether a round may run now: there is work, and no failed round asked to wait.
    pub(crate) fn ready(&self, now: Instant) -> bool {
        self.has_work() && self.retry_at.is_none_or(|at| now >= at)
    }

    /// Messages the next round deletes.
    pub(crate) fn limit(&self) -> i64 {
        self.limit.unwrap_or(ROUND_MESSAGES)
    }

    /// A round that deleted messages took `elapsed`: the next one is sized so it takes about
    /// [`ROUND_TARGET`] at the same cost per message, growing at most twofold per round.
    pub(crate) fn took(&mut self, elapsed: Duration) {
        let n = self.limit();
        let fit = (n as f64 * ROUND_TARGET.as_secs_f64() / elapsed.as_secs_f64().max(1e-4)) as i64;
        self.limit = Some(fit.min(n.saturating_mul(2)).clamp(ROUND_MIN, ROUND_MAX));
    }

    /// Whether a round is overdue while callers' writes keep the writer busy.
    pub(crate) fn starved(&self, now: Instant) -> bool {
        self.ready(now) && self.last_round.is_none_or(|at| now.duration_since(at) >= STARVED)
    }

    /// How long the writer may wait for a command before the next round is due.
    pub(crate) fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        self.has_work().then(|| self.retry_at.map_or(Duration::ZERO, |at| at.saturating_duration_since(now)))
    }

    /// Answers `reply` once nothing is left to purge (at once when nothing is).
    pub(crate) fn wait(&mut self, reply: oneshot::Sender<WriteResult>) {
        if self.has_work() {
            self.waiters.push(reply);
        } else {
            let _ = reply.send(Ok(()));
        }
    }

    /// A round failed; the next one waits a little.
    pub(crate) fn failed(&mut self, now: Instant) {
        self.retry_at = Some(now + RETRY_AFTER);
    }

    /// The first session is done (its last round committed), or was left alone ([`Round::Live`]).
    pub(crate) fn pop_front(&mut self) {
        self.sessions.pop_front();
        self.retry_at = None;
        if self.sessions.is_empty() {
            for w in self.waiters.drain(..) {
                let _ = w.send(Ok(()));
            }
        }
    }
}

/// Sessions whose messages or file history outlived their session row: a delete that had not
/// finished when the process ended (or that an older daemon, which knows no file history, made). Attachment rows alone are not looked at: an upload may name a session that is
/// being created.
pub(crate) fn orphans(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT session_id FROM messages WHERE session_id NOT IN (SELECT id FROM sessions)
         UNION SELECT DISTINCT session_id FROM file_changes WHERE session_id NOT IN (SELECT id FROM sessions)",
    )?;
    let ids = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

/// Whether anything of a session besides its row is stored.
pub(crate) fn has_rows(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE session_id = ?1) OR EXISTS (SELECT 1 FROM attachments WHERE session_id = ?1)
             OR EXISTS (SELECT 1 FROM file_changes WHERE session_id = ?1)",
    )?
    .query_row([session_id], |r| r.get(0))
}

/// One round, inside the caller's transaction: the `limit` oldest messages of the first queued
/// session go, with their parts and their search index entries. Once none are left, its attachment rows go too and the blobs that
/// nothing refers to any more are returned for unlinking after the commit. The queue itself only
/// moves on when the caller has committed (see [`PurgeQueue::pop_front`]), so a round that is rolled
/// back is simply run again.
pub(crate) fn round(conn: &Connection, queue: &mut PurgeQueue, blobs_dir: &Path, limit: i64) -> rusqlite::Result<Round> {
    queue.last_round = Some(Instant::now());
    let Some(p) = queue.sessions.front_mut() else {
        return Ok(Round::Idle);
    };
    let live: Option<i64> = conn.prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?.query_row([&p.id], |r| r.get(0)).optional()?;
    if live.is_some() {
        return Ok(Round::Live);
    }
    // The same rows three times in one transaction: ordered by seq through the (session_id, seq)
    // index, so each statement sees the same chunk.
    let chunk = "SELECT id FROM messages WHERE session_id = ?1 ORDER BY seq LIMIT ?2";
    {
        let mut stmt = conn.prepare_cached(&format!("SELECT data FROM parts WHERE message_id IN ({chunk})"))?;
        let mut rows = stmt.query(params![p.id, limit])?;
        while let Some(row) = rows.next()? {
            gc::for_each_digest(row.get_ref(0)?.as_bytes()?, |digest| {
                p.candidates.insert(digest.to_owned());
            });
        }
    }
    crate::search::delete_messages(conn, chunk, params![p.id, limit])?;
    conn.prepare_cached(&format!("DELETE FROM parts WHERE message_id IN ({chunk})"))?.execute(params![p.id, limit])?;
    let messages = conn.prepare_cached(&format!("DELETE FROM messages WHERE id IN ({chunk})"))?.execute(params![p.id, limit])?;
    if i64::try_from(messages).unwrap_or(i64::MAX) >= limit {
        return Ok(Round::More);
    }
    {
        let mut stmt = conn.prepare_cached("SELECT sha256 FROM attachments WHERE session_id = ?1")?;
        let mut rows = stmt.query([&p.id])?;
        while let Some(row) = rows.next()? {
            p.candidates.insert(row.get_ref(0)?.as_str()?.to_ascii_lowercase());
        }
    }
    conn.prepare_cached("DELETE FROM attachments WHERE session_id = ?1")?.execute([&p.id])?;
    // The prior content of the files it changed (docs/CHECKPOINTS_PLAN.md).
    crate::file_changes::delete_session(conn, &p.id, &mut p.candidates)?;
    // Anything of the session the index still holds that the rounds did not reach.
    crate::search::delete_session(conn, &p.id)?;
    // Cloned, not taken: if the commit fails, the next round still has them.
    let orphans = gc::unreferenced(conn, blobs_dir, p.candidates.clone())?;
    Ok(Round::Done { orphans })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_are_sized_to_take_about_the_target() {
        let mut q = PurgeQueue::default();
        assert_eq!(q.limit(), ROUND_MESSAGES);
        // A round four times too long: the next one deletes a quarter as many messages.
        q.took(ROUND_TARGET * 4);
        assert_eq!(q.limit(), ROUND_MESSAGES / 4);
        // Very heavy messages: never below the minimum.
        q.took(Duration::from_secs(10));
        assert_eq!(q.limit(), ROUND_MIN);
        // Quick rounds grow at most twofold each, up to the maximum.
        q.took(Duration::from_micros(1));
        assert_eq!(q.limit(), ROUND_MIN * 2);
        for _ in 0..20 {
            q.took(Duration::from_micros(1));
        }
        assert_eq!(q.limit(), ROUND_MAX);
        // A round on target keeps its size.
        q.took(ROUND_TARGET);
        assert_eq!(q.limit(), ROUND_MAX);
    }

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::migrate(&mut conn).unwrap();
        conn
    }

    fn add_session(conn: &Connection, id: &str) {
        conn.execute("INSERT INTO sessions (id, updated_at, data) VALUES (?1, 0, '{}')", [id]).unwrap();
    }

    fn add_messages(conn: &Connection, session: &str, n: i64) {
        for seq in 0..n {
            let id = format!("{session}_m{seq}");
            conn.execute("INSERT INTO messages (id, session_id, seq, data) VALUES (?1, ?2, ?3, '{}')", params![id, session, seq])
                .unwrap();
            conn.execute("INSERT INTO parts (message_id, idx, data) VALUES (?1, 0, '{\"type\":\"text\",\"text\":\"x\"}')", [&id])
                .unwrap();
        }
    }

    fn count(conn: &Connection, sql: &str, session: &str) -> i64 {
        conn.query_row(sql, [session], |r| r.get(0)).unwrap()
    }

    fn messages_of(conn: &Connection, session: &str) -> i64 {
        count(conn, "SELECT COUNT(*) FROM messages WHERE session_id = ?1", session)
    }

    fn parts_of(conn: &Connection, session: &str) -> i64 {
        count(conn, "SELECT COUNT(*) FROM parts WHERE message_id IN (SELECT id FROM messages WHERE session_id = ?1)", session)
    }

    #[test]
    fn rounds_take_a_bounded_chunk_until_nothing_is_left() {
        let conn = db();
        let blobs = tempfile::tempdir().unwrap();
        add_messages(&conn, "gone", 5);
        add_session(&conn, "kept");
        add_messages(&conn, "kept", 3);
        let mut q = PurgeQueue::new(orphans(&conn).unwrap());
        assert!(q.has_work(), "a session without its row is found when the store opens");

        assert_eq!(round(&conn, &mut q, blobs.path(), 2).unwrap(), Round::More);
        assert_eq!(messages_of(&conn, "gone"), 3);
        assert_eq!(round(&conn, &mut q, blobs.path(), 2).unwrap(), Round::More);
        assert_eq!(messages_of(&conn, "gone"), 1);
        assert!(matches!(round(&conn, &mut q, blobs.path(), 2).unwrap(), Round::Done { .. }));
        assert_eq!((messages_of(&conn, "gone"), parts_of(&conn, "gone")), (0, 0));
        q.pop_front();
        assert_eq!(round(&conn, &mut q, blobs.path(), 2).unwrap(), Round::Idle);
        assert_eq!((messages_of(&conn, "kept"), parts_of(&conn, "kept")), (3, 3), "another session is untouched");
    }

    #[test]
    fn a_session_that_still_has_its_row_is_left_alone() {
        let conn = db();
        let blobs = tempfile::tempdir().unwrap();
        add_session(&conn, "live");
        add_messages(&conn, "live", 4);
        let mut q = PurgeQueue::default();
        q.push("live".into(), HashSet::new());
        assert_eq!(round(&conn, &mut q, blobs.path(), 2).unwrap(), Round::Live);
        assert_eq!((messages_of(&conn, "live"), parts_of(&conn, "live")), (4, 4));
    }

    #[test]
    fn waiters_hear_back_when_the_queue_empties() {
        let mut q = PurgeQueue::default();
        let (tx, mut rx) = oneshot::channel();
        q.wait(tx);
        assert!(rx.try_recv().is_ok(), "nothing queued: answered at once");
        q.push("a".into(), HashSet::new());
        q.push("b".into(), HashSet::new());
        q.push("a".into(), HashSet::new());
        let (tx, mut rx) = oneshot::channel();
        q.wait(tx);
        q.pop_front();
        assert!(rx.try_recv().is_err(), "b is still queued");
        q.pop_front();
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn a_failed_round_waits_before_the_next() {
        let mut q = PurgeQueue::default();
        q.push("a".into(), HashSet::new());
        let now = Instant::now();
        assert!(q.ready(now) && q.starved(now));
        q.failed(now);
        assert!(!q.ready(now) && !q.starved(now));
        assert!(q.next_wakeup(now).unwrap() > Duration::ZERO);
        assert!(q.ready(now + RETRY_AFTER));
    }
}
