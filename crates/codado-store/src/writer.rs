//! The single writer thread. It owns the only read-write connection, drains every queued
//! command, applies them in enqueue order inside ONE transaction (group commit) and replies to
//! awaited commands only after that transaction committed.

use crate::StoreError;
use crate::blobs::{BlobPins, Unlinked, unlink_blob};
use crate::checkpoint::Checkpointer;
use crate::file_changes::{self, FileChangeRecord};
use crate::gc::{self, BlobGcReport};
use crate::purge::{self, PurgeQueue};
use crate::schema::WRITER_BUSY_TIMEOUT;
use crate::search::{self, IndexDoc, SearchQueue};
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Upper bounds for one group commit so a steady stream of writes cannot postpone every reply
/// indefinitely or build a gigantic transaction.
const MAX_BATCH_OPS: usize = 4096;
const MAX_BATCH_BYTES: usize = 64 << 20;

/// Pause between attempts to take the write lock after SQLite's own busy handler (the
/// connection's `busy_timeout`) gave up. Keeps the retry loop from spinning when SQLite reports
/// `SQLITE_BUSY` without waiting.
const BUSY_RETRY_PAUSE: Duration = Duration::from_millis(100);
/// How often a long wait for the write lock is logged again.
const BUSY_REPORT_EVERY: Duration = Duration::from_secs(60);

/// How long one attempt to truncate the WAL waits for readers that still use it. Short, because
/// the writer thread waits too: a reader that does not let go is retried by [`WalTruncation`]
/// instead of stalling every queued write.
const WAL_TRUNCATE_WAIT: Duration = Duration::from_millis(250);
/// Pause between retries of a WAL truncation that a reader blocked, and how many are made
/// before giving up (the next delete asks again).
const WAL_RETRY_EVERY: Duration = Duration::from_secs(1);
const WAL_MAX_ATTEMPTS: u32 = 30;
/// [`Op::Scrub`] waits this long, in total, for readers to let go of the WAL.
const SCRUB_WAL_ATTEMPTS: u32 = 50;
/// `VACUUM` builds the new database in memory (`temp_store = MEMORY`, so no copy of the data is
/// spilled to a temp file), which needs about the database's size in free memory. A larger
/// database is truncated but not vacuumed.
const SCRUB_MAX_VACUUM_BYTES: i64 = 2 << 30;

/// An attachment that a session other than its uploader refers to loses its owner, so deleting
/// the uploading session no longer deletes the row the other session still needs (a later GC
/// collects attachments nothing refers to). Binds the attachment id and the referring session.
const SHARE_ATTACHMENT: &str = "UPDATE attachments SET session_id = NULL
     WHERE id = ?1 AND session_id IS NOT NULL AND session_id <> ?2";
/// The same for a part upsert, which only knows its message (bound as ?2).
const SHARE_ATTACHMENT_OF_MESSAGE: &str = "UPDATE attachments SET session_id = NULL
     WHERE id = ?1 AND session_id IS NOT NULL
       AND session_id <> (SELECT session_id FROM messages WHERE id = ?2)";

/// A write command. `attachments` lists the ids of the attachments the written data refers to
/// (attachment parts, tool-output attachments, queued messages); see [`SHARE_ATTACHMENT`].
#[derive(Debug)]
pub(crate) enum Op {
    UpsertSession {
        id: String,
        updated_at: i64,
        group_id: Option<String>,
        data: String,
        attachments: Vec<String>,
        /// The title, tokenized for the search index (`None`: nothing searchable).
        title: Option<IndexDoc>,
    },
    DeleteSession {
        id: String,
    },
    InsertMessage {
        id: String,
        session_id: String,
        seq: i64,
        data: String,
        parts: Vec<String>,
        attachments: Vec<String>,
        /// Digests of the blobs the parts name directly (full tool outputs). Their pins are released
        /// once the write has committed (see `BlobPins`).
        blobs: Vec<String>,
        /// The searchable parts by index, tokenized by the caller (see `search.rs`).
        search: Vec<(u32, IndexDoc)>,
    },
    UpdateMessageHeader {
        id: String,
        data: String,
    },
    UpsertPart {
        message_id: String,
        idx: u32,
        data: String,
        attachments: Vec<String>,
        blobs: Vec<String>,
        /// A Text/Reasoning part: marked for the search index, which picks it up once it settles.
        searchable: bool,
    },
    InsertAttachment {
        id: String,
        session_id: Option<String>,
        sha256: String,
        created_at: i64,
        data: String,
    },
    /// A new session and its messages, applied as one: `session` is an `UpsertSession`, `messages`
    /// are `InsertMessage`s.
    InsertSessionTree {
        session: Box<Op>,
        messages: Vec<Op>,
    },
    /// Removes a message's parts and what only they refer to; the row stays with the header `data`.
    EraseMessage {
        id: String,
        session_id: String,
        data: String,
        attachments: Vec<String>,
    },
    Flush,
    /// Deletes the blob files nothing refers to (see `gc.rs`). Runs on the writer thread, in
    /// order with every other write, and ends its transaction: nothing is written between the
    /// check for references and the deletion that follows the commit.
    CollectBlobs {
        min_age: Duration,
        report: Arc<Mutex<BlobGcReport>>,
        /// Skip the sweep when one ran within the last day (see `gc::SWEEP_EVERY`). The sweep
        /// `Store::open` queues sets it; an explicit `collect_blobs` call does not.
        only_if_due: bool,
    },
    /// Records changes to files (see `file_changes.rs`). With a budget, the oldest kept content of
    /// each session written to is dropped beyond it, and its blobs deleted once nothing else names
    /// them. Rows of a session that is gone are skipped.
    RecordFileChanges {
        rows: Vec<FileChangeRecord>,
        budget: Option<u64>,
    },
    /// Drops the file history recorded before `before_ms`, and the blobs nothing else names.
    PruneFileChanges {
        before_ms: i64,
        removed: Arc<Mutex<u64>>,
    },
    /// Truncates the WAL, vacuums and truncates again. Cannot run inside a transaction, so the
    /// writer runs it alone (see [`Op::is_exclusive`]).
    Scrub,
    /// One bounded round of search indexing (see `search::index_round`). The writer queues it
    /// itself, as a batch of its own when no write is waiting, or at the end of a batch when
    /// settled parts have waited too long (see `search::STARVED`).
    IndexSearch,
    /// Answers once every deleted session's rows are gone (see `purge`). The run loop keeps the
    /// reply until then; it never reaches a batch.
    AwaitPurge,
    /// Sets (or with `None` removes) one row of the `meta` table: small daemon state that is no
    /// session's (see `Store::set_meta`).
    SetMeta {
        key: String,
        value: Option<String>,
    },
}

impl Op {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Op::UpsertSession { .. } => "upsert_session",
            Op::DeleteSession { .. } => "delete_session",
            Op::InsertMessage { .. } => "insert_message",
            Op::UpdateMessageHeader { .. } => "update_message_header",
            Op::UpsertPart { .. } => "upsert_part",
            Op::InsertAttachment { .. } => "insert_attachment",
            Op::InsertSessionTree { .. } => "insert_session_tree",
            Op::EraseMessage { .. } => "erase_message",
            Op::RecordFileChanges { .. } => "record_file_changes",
            Op::PruneFileChanges { .. } => "prune_file_changes",
            Op::Flush => "flush",
            Op::CollectBlobs { .. } => "collect_blobs",
            Op::Scrub => "scrub",
            Op::IndexSearch => "index_search",
            Op::AwaitPurge => "await_purge",
            Op::SetMeta { .. } => "set_meta",
        }
    }

    /// Maintenance that is not a write command: not counted in [`crate::StoreStats`], so the
    /// counters keep describing the callers' writes.
    pub(crate) fn silent(&self) -> bool {
        matches!(self, Op::CollectBlobs { .. } | Op::PruneFileChanges { .. } | Op::Scrub | Op::IndexSearch | Op::AwaitPurge | Op::SetMeta { .. })
    }

    /// Ops after which the batch is committed before anything else is applied. A deletion
    /// decides what is unreferenced while it runs and unlinks after the commit, so no later write
    /// may slip a new reference in between.
    fn ends_batch(&self) -> bool {
        matches!(
            self,
            Op::DeleteSession { .. } | Op::EraseMessage { .. } | Op::CollectBlobs { .. } | Op::PruneFileChanges { .. }
        )
    }

    /// Ops that cannot run inside a transaction and so never share a batch.
    fn is_exclusive(&self) -> bool {
        matches!(self, Op::Scrub | Op::AwaitPurge)
    }

    fn payload_len(&self) -> usize {
        match self {
            Op::UpsertSession { data, title, .. } => data.len() + title.as_ref().map_or(0, |t| t.body.len()),
            Op::UpdateMessageHeader { data, .. } | Op::UpsertPart { data, .. } | Op::InsertAttachment { data, .. } => {
                data.len()
            }
            Op::InsertMessage { data, parts, search, .. } => {
                data.len()
                    + parts.iter().map(String::len).sum::<usize>()
                    + search.iter().map(|(_, d)| d.body.len()).sum::<usize>()
            }
            Op::InsertSessionTree { session, messages } => {
                session.payload_len() + messages.iter().map(Op::payload_len).sum::<usize>()
            }
            Op::EraseMessage { data, .. } => data.len(),
            Op::RecordFileChanges { rows, .. } => rows.iter().map(|r| r.path.len() + 256).sum(),
            Op::SetMeta { key, value } => key.len() + value.as_ref().map_or(0, String::len),
            Op::DeleteSession { .. }
            | Op::Flush
            | Op::CollectBlobs { .. }
            | Op::PruneFileChanges { .. }
            | Op::Scrub
            | Op::IndexSearch
            | Op::AwaitPurge => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WriteError {
    Sqlite(String),
    NotFound(String),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Sqlite(m) => write!(f, "sqlite: {m}"),
            WriteError::NotFound(m) => write!(f, "not found: {m}"),
        }
    }
}

impl From<WriteError> for StoreError {
    fn from(e: WriteError) -> Self {
        match e {
            WriteError::Sqlite(m) => StoreError::Sqlite(m),
            WriteError::NotFound(m) => StoreError::NotFound(m),
        }
    }
}

pub(crate) type WriteResult = Result<(), WriteError>;

pub(crate) struct Cmd {
    pub(crate) op: Op,
    pub(crate) reply: Option<oneshot::Sender<WriteResult>>,
}

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) batches: AtomicU64,
    pub(crate) ops: AtomicU64,
    pub(crate) coalesced: AtomicU64,
    pub(crate) failed: AtomicU64,
}

/// Pages of WAL after which the writer checkpoints by itself. Only a backstop for when the
/// background checkpointer cannot keep up or failed to start.
const BACKSTOP_AUTOCHECKPOINT: i64 = 10_000;

/// What the writer needs besides the connection: where the blobs are and which of them a caller
/// has just written.
pub(crate) struct Env {
    pub(crate) blobs_dir: PathBuf,
    pub(crate) pins: Arc<BlobPins>,
}

/// Starts the writer thread. `closing` is set when the last `Store` handle goes away; it ends
/// any wait for a write lock held by another process (see [`exec_waiting`]).
pub(crate) fn spawn(
    conn: Connection,
    db_path: &Path,
    env: Env,
    stats: Arc<Stats>,
    closing: Arc<AtomicBool>,
) -> std::io::Result<(Sender<Cmd>, JoinHandle<()>)> {
    let checkpointer = match Checkpointer::spawn(db_path) {
        Ok(c) => match conn.pragma_update(None, "wal_autocheckpoint", BACKSTOP_AUTOCHECKPOINT) {
            Ok(()) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "cannot raise wal_autocheckpoint; checkpointing inline");
                None
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "background checkpointer unavailable; checkpointing inline");
            None
        }
    };
    let (tx, rx) = channel();
    let handle = std::thread::Builder::new()
        .name("codado-store-writer".into())
        .spawn(move || run(conn, rx, &env, &stats, checkpointer, &closing))?;
    Ok((tx, handle))
}

fn run(
    conn: Connection,
    rx: Receiver<Cmd>,
    env: &Env,
    stats: &Stats,
    checkpointer: Option<Checkpointer>,
    closing: &AtomicBool,
) {
    let mut batch: Vec<Cmd> = Vec::new();
    // An exclusive op met while filling a batch waits here for the next round.
    let mut carry: Option<Cmd> = None;
    let mut wal = WalTruncation::default();
    let mut search = SearchQueue::new(search::has_backlog(&conn));
    // Sessions deleted before the process ended whose rows were not all gone yet.
    let mut purge = PurgeQueue::new(purge::orphans(&conn).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "cannot look for the rows of deleted sessions; the next open looks again");
        Vec::new()
    }));
    loop {
        let first = match carry.take() {
            Some(cmd) => Some(cmd),
            // While a WAL truncation is blocked by a reader, or written parts wait to be indexed,
            // wake up for them even when no write arrives. `recv` keeps returning buffered
            // commands after every sender is gone, so dropping the last `Store` still commits
            // everything queued before it.
            None => match next_wakeup(&wal, &search, &purge) {
                Some(wait) => match rx.recv_timeout(wait) {
                    Ok(cmd) => Some(cmd),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(cmd) => Some(cmd),
                    Err(_) => break,
                },
            },
        };
        let Some(first) = first else {
            // Nothing is waiting: the writer's own work. An indexing round is a transaction of
            // its own, so it never delays the commit of a caller's write.
            wal.attempt(&conn);
            if search.due(Instant::now()) {
                batch.push(index_search());
                process_batch(&conn, &mut batch, env, stats, closing, &mut wal, &mut search, &mut purge);
                // A long back-fill must not grow the WAL until the inline backstop stalls writes.
                if let Some(c) = &checkpointer {
                    c.committed(search::ROUND_WAL_ESTIMATE);
                }
            }
            if purge.ready(Instant::now()) {
                purge_round(&conn, env, closing, &mut wal, &mut purge);
                if let Some(c) = &checkpointer {
                    c.committed(purge::ROUND_WAL_ESTIMATE);
                }
            }
            continue;
        };
        if matches!(first.op, Op::AwaitPurge) {
            if let Some(reply) = first.reply {
                purge.wait(reply);
            }
            continue;
        }
        if first.op.is_exclusive() {
            // A scrub promises that deleted data is gone: finish the rows still being purged.
            if matches!(first.op, Op::Scrub) {
                while purge.ready(Instant::now()) {
                    purge_round(&conn, env, closing, &mut wal, &mut purge);
                }
            }
            run_exclusive(&conn, first, &mut wal);
            continue;
        }
        let mut bytes = first.op.payload_len();
        let mut closed = first.op.ends_batch();
        batch.push(first);
        while !closed && batch.len() < MAX_BATCH_OPS && bytes < MAX_BATCH_BYTES {
            match rx.try_recv() {
                Ok(cmd) if cmd.op.is_exclusive() => {
                    carry = Some(cmd);
                    break;
                }
                Ok(cmd) => {
                    bytes += cmd.op.payload_len();
                    closed = cmd.op.ends_batch();
                    batch.push(cmd);
                }
                Err(_) => break,
            }
        }
        // Indexing yields to writes, but not forever: under constant load, settled parts join a
        // batch once they waited too long. Last in the batch, so a round sees the final state
        // of every part the batch wrote (it adds no blob references, so it may follow a delete).
        if search.starved(Instant::now()) {
            batch.push(index_search());
            bytes += search::ROUND_WAL_ESTIMATE as usize;
        }
        process_batch(&conn, &mut batch, env, stats, closing, &mut wal, &mut search, &mut purge);
        if let Some(c) = &checkpointer {
            // Payload plus at least one page of B-tree overhead per commit.
            c.committed(bytes as u64 + 4096);
        }
        // Purging yields to writes the same way: under constant load a round still runs between
        // two batches once the last one is old enough, as a transaction of its own, after the
        // batch that was already waiting (a delete among them answers first).
        if purge.starved(Instant::now()) {
            purge_round(&conn, env, closing, &mut wal, &mut purge);
            if let Some(c) = &checkpointer {
                c.committed(purge::ROUND_WAL_ESTIMATE);
            }
        }
    }
    // Parts written since the last round keep their mark in `search_pending` and are indexed
    // after the next open, like a back-fill; shutting down does not wait for them.
    // Stop the checkpointer first so this connection is the last one to close, which lets
    // SQLite checkpoint the WAL completely and delete it.
    drop(checkpointer);
    if let Err(e) = conn.execute_batch("PRAGMA optimize;") {
        tracing::debug!(error = %e, "PRAGMA optimize failed at shutdown");
    }
}

fn index_search() -> Cmd {
    Cmd { op: Op::IndexSearch, reply: None }
}

/// How long the writer may wait for the next command before it has work of its own: retrying a
/// blocked WAL truncation, indexing written parts, or purging a deleted session's rows.
fn next_wakeup(wal: &WalTruncation, search: &SearchQueue, purge: &PurgeQueue) -> Option<Duration> {
    let now = Instant::now();
    [
        wal.pending.then_some(WAL_RETRY_EVERY),
        search.next_deadline().map(|at| at.saturating_duration_since(now)),
        purge.next_wakeup(now),
    ]
    .into_iter()
    .flatten()
    .min()
}

/// One purge round (see `purge`) as a transaction of its own: it never shares a batch, so a failure
/// rolls back only the round, and the queue moves on only after the commit. The session's last round
/// unlinks the blobs nothing refers to any more and asks for the WAL to be truncated, so its deleted
/// rows' earlier page images do not linger there.
fn purge_round(conn: &Connection, env: &Env, closing: &AtomicBool, wal: &mut WalTruncation, purge: &mut PurgeQueue) {
    let now = Instant::now();
    let limit = purge.limit();
    let result = begin(conn, closing).and_then(|()| {
        let round = purge::round(conn, purge, &env.blobs_dir, limit).wctx(|| "purge the rows of a deleted session".to_owned())?;
        commit(conn, closing)?;
        Ok(round)
    });
    if matches!(result, Ok(purge::Round::More | purge::Round::Done { .. })) {
        purge.took(now.elapsed());
    }
    match result {
        Ok(purge::Round::More | purge::Round::Idle) => {}
        Ok(purge::Round::Live) => purge.pop_front(),
        Ok(purge::Round::Done { orphans }) => {
            let deferred = Deferred {
                unlink: orphans.into_iter().map(|sha| Unlink { sha, report: None }).collect(),
                wal_requests: 1,
                ..Deferred::default()
            };
            finish(conn, env, deferred, wal);
            purge.pop_front();
        }
        Err(e) => {
            if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK");
            }
            tracing::warn!(error = %e, "purging the rows of a deleted session failed; retrying shortly");
            purge.failed(now);
        }
    }
}

/// Runs an op that cannot share a transaction and replies to it.
fn run_exclusive(conn: &Connection, cmd: Cmd, wal: &mut WalTruncation) {
    let result = match cmd.op {
        Op::Scrub => scrub(conn),
        _ => Err(WriteError::Sqlite("internal error: op cannot run outside a batch".to_owned())),
    };
    // The scrub emptied the WAL, so a truncation that was still waiting for a reader is done.
    if result.is_ok() {
        wal.pending = false;
    }
    match cmd.reply {
        Some(tx) => {
            let _ = tx.send(result);
        }
        None => {
            if let Err(e) = result {
                tracing::error!(op = cmd.op.name(), error = %e, "background store maintenance failed");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_batch(
    conn: &Connection,
    batch: &mut Vec<Cmd>,
    env: &Env,
    stats: &Stats,
    closing: &AtomicBool,
    wal: &mut WalTruncation,
    search: &mut SearchQueue,
    purge: &mut PurgeQueue,
) {
    let (ops, replies): (Vec<Op>, Vec<Option<oneshot::Sender<WriteResult>>>) =
        batch.drain(..).map(|c| (c.op, c.reply)).unzip();
    let mut deferred = Deferred::default();
    let results = match catch_unwind(AssertUnwindSafe(|| {
        apply_batch(conn, &ops, env, stats, closing, &mut deferred, search, purge)
    })) {
            Ok(results) => results,
            Err(_) => {
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
                // Whatever the batch planned depends on a transaction that is gone.
                deferred = Deferred::default();
                let msg = "internal error: store writer panicked; batch rolled back".to_owned();
                vec![Err(WriteError::Sqlite(msg)); ops.len()]
            }
        };
    // Past the commit: release the pins of the references it recorded, delete the blobs its
    // deletions orphaned, truncate the WAL. All of it happens before any caller hears back, so
    // "delete_session returned" means the data is gone.
    finish(conn, env, deferred, wal);
    let counted = ops.iter().filter(|op| !op.silent()).count();
    if counted > 0 {
        stats.batches.fetch_add(1, Ordering::Relaxed);
        stats.ops.fetch_add(counted as u64, Ordering::Relaxed);
    }
    for ((op, reply), result) in ops.iter().zip(replies).zip(results) {
        if result.is_err() && !op.silent() {
            stats.failed.fetch_add(1, Ordering::Relaxed);
        }
        match reply {
            // The caller may have stopped waiting; the write itself already happened.
            Some(tx) => {
                let _ = tx.send(result);
            }
            None => {
                if let Err(e) = result {
                    tracing::error!(op = op.name(), error = %e, "background store write failed");
                }
            }
        }
    }
}

/// Work that must wait until the batch's transaction has committed. A file deleted before the
/// commit could not be brought back if the commit failed, and the rows that still name it would
/// then point at nothing.
#[derive(Default)]
struct Deferred {
    /// Digests whose reference this batch recorded: one pin each is released.
    release: Vec<String>,
    /// Blob files that nothing refers to any more.
    unlink: Vec<Unlink>,
    /// Deletes that asked for the WAL to be truncated.
    wal_requests: usize,
    /// Where the current transaction's share of the lists above starts. A transaction SQLite
    /// rolled back in the middle of a batch takes its share with it.
    segment: Segment,
}

#[derive(Clone, Copy, Default)]
struct Segment {
    release: usize,
    unlink: usize,
    wal_requests: usize,
}

struct Unlink {
    sha: String,
    /// The collection run to report the outcome to, when a caller asked for one.
    report: Option<Arc<Mutex<BlobGcReport>>>,
}

impl Deferred {
    fn begin_segment(&mut self) {
        self.segment = Segment {
            release: self.release.len(),
            unlink: self.unlink.len(),
            wal_requests: self.wal_requests,
        };
    }

    fn discard_segment(&mut self) {
        self.release.truncate(self.segment.release);
        self.unlink.truncate(self.segment.unlink);
        self.wal_requests = self.segment.wal_requests;
    }
}

fn lock_report(report: &Mutex<BlobGcReport>) -> std::sync::MutexGuard<'_, BlobGcReport> {
    report.lock().unwrap_or_else(PoisonError::into_inner)
}

fn finish(conn: &Connection, env: &Env, deferred: Deferred, wal: &mut WalTruncation) {
    // Releases first: a blob whose last reference was recorded and removed within one batch is
    // no longer pinned by the write that referred to it.
    env.pins.release(deferred.release.iter().map(String::as_str));
    let (mut removed, mut freed) = (0u64, 0u64);
    for item in deferred.unlink {
        let outcome = unlink_blob(&env.blobs_dir, &env.pins, &item.sha);
        let mut guard = item.report.as_deref().map(lock_report);
        match outcome {
            Unlinked::Removed { bytes } => {
                tracing::debug!(blob = %item.sha, bytes, "removed an unreferenced blob");
                removed += 1;
                freed += bytes;
                if let Some(report) = guard.as_deref_mut() {
                    report.removed += 1;
                    report.bytes_freed += bytes;
                }
            }
            Unlinked::Gone => {}
            Unlinked::Pinned => {
                if let Some(report) = guard.as_deref_mut() {
                    report.pinned += 1;
                }
            }
            Unlinked::Failed(e) => {
                tracing::warn!(blob = %item.sha, error = %e, "cannot delete an unreferenced blob; the next collection retries");
                if let Some(report) = guard.as_deref_mut() {
                    report.failed += 1;
                }
            }
        }
    }
    if removed > 0 {
        tracing::info!(removed, bytes_freed = freed, "removed blobs that nothing refers to any more");
    }
    if deferred.wal_requests > 0 {
        wal.request();
    }
    wal.attempt(conn);
}

/// Keeps the WAL from holding on to the page images of deleted rows. A deleted row's bytes are
/// zeroed in the database pages (`secure_delete`), but the WAL still has the earlier images of
/// those pages until it is checkpointed and truncated. A checkpoint cannot finish while a reader
/// still uses the WAL, so a blocked truncation is retried (see [`run`]) instead of waited for.
#[derive(Default)]
struct WalTruncation {
    pending: bool,
    attempts: u32,
    last_attempt: Option<Instant>,
}

impl WalTruncation {
    fn request(&mut self) {
        self.pending = true;
        self.attempts = 0;
        self.last_attempt = None;
    }

    /// Tries to truncate if one is wanted. Attempts are at least [`WAL_RETRY_EVERY`] apart, so a
    /// reader that holds the WAL for minutes costs the batches in between nothing.
    fn attempt(&mut self, conn: &Connection) {
        if !self.pending || self.last_attempt.is_some_and(|at| at.elapsed() < WAL_RETRY_EVERY) {
            return;
        }
        self.last_attempt = Some(Instant::now());
        match try_truncate_wal(conn) {
            Ok(true) => self.pending = false,
            blocked => {
                self.attempts += 1;
                if let Err(e) = &blocked {
                    tracing::warn!(error = %e, "cannot truncate the WAL after a delete");
                }
                if self.attempts >= WAL_MAX_ATTEMPTS {
                    tracing::warn!(
                        "the WAL still holds deleted data after repeated attempts; the next delete or scrub truncates it"
                    );
                    self.pending = false;
                }
            }
        }
    }
}

/// `PRAGMA wal_checkpoint(TRUNCATE)`: copies every WAL frame into the database file and cuts the
/// WAL to zero bytes. `Ok(false)` means a reader (or a checkpoint on another connection) kept
/// it from finishing for the whole of [`WAL_TRUNCATE_WAIT`].
///
/// SQLite waits for readers through the busy handler, but gives up at once when another
/// connection holds the checkpoint lock, and the background checkpointer takes it after nearly
/// every commit. So a busy answer is retried for a short while before it counts as blocked.
fn try_truncate_wal(conn: &Connection) -> rusqlite::Result<bool> {
    conn.busy_timeout(WAL_TRUNCATE_WAIT)?;
    let deadline = Instant::now() + WAL_TRUNCATE_WAIT;
    let mut pause = Duration::from_millis(2);
    let outcome = loop {
        // The first column is 1 when the checkpoint was blocked.
        match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get::<_, i64>(0)) {
            Ok(0) => break Ok(true),
            Ok(_) if Instant::now() + pause < deadline => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(25));
            }
            Ok(_) => break Ok(false),
            Err(e) => break Err(e),
        }
    };
    conn.busy_timeout(WRITER_BUSY_TIMEOUT)?;
    outcome
}

/// [`Op::Scrub`]: truncate the WAL, rewrite the database file without its free pages, truncate
/// again. Freed pages are already zeroed by `secure_delete`; this also removes data that was
/// deleted by a build that did not have it, and shrinks the file.
fn scrub(conn: &Connection) -> WriteResult {
    truncate_wal_waiting(conn)?;
    let pages: i64 =
        conn.pragma_query_value(None, "page_count", |r| r.get(0)).wctx(|| "read page_count".to_owned())?;
    let page_size: i64 =
        conn.pragma_query_value(None, "page_size", |r| r.get(0)).wctx(|| "read page_size".to_owned())?;
    if pages.saturating_mul(page_size) > SCRUB_MAX_VACUUM_BYTES {
        tracing::warn!(pages, page_size, "database too large to vacuum in memory; only the WAL was truncated");
        return Ok(());
    }
    conn.execute_batch("VACUUM").wctx(|| "vacuum".to_owned())?;
    truncate_wal_waiting(conn)
}

fn truncate_wal_waiting(conn: &Connection) -> WriteResult {
    for _ in 0..SCRUB_WAL_ATTEMPTS {
        match try_truncate_wal(conn) {
            Ok(true) => return Ok(()),
            Ok(false) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(WriteError::Sqlite(format!("truncate the WAL: {e}"))),
        }
    }
    Err(WriteError::Sqlite("cannot truncate the WAL: a reader keeps it busy".to_owned()))
}

/// For every op, the index of a LATER op in the same batch that fully overwrites it, so the
/// earlier one can be skipped. Only part upserts are ever superseded, and only by an upsert of
/// the same `(message_id, idx)` with no intervening op that could observe or remove that row.
pub(crate) fn coalesce(ops: &[Op]) -> Vec<Option<usize>> {
    let mut superseded = vec![None; ops.len()];
    let upserts = ops.iter().filter(|op| matches!(op, Op::UpsertPart { .. })).count();
    if upserts < 2 {
        return superseded;
    }
    let mut latest: HashMap<&str, HashMap<u32, usize>> = HashMap::new();
    for (i, op) in ops.iter().enumerate().rev() {
        match op {
            Op::UpsertPart { message_id, idx, .. } => {
                let by_idx = latest.entry(message_id.as_str()).or_default();
                match by_idx.get(idx) {
                    Some(&later) => superseded[i] = Some(later),
                    None => {
                        by_idx.insert(*idx, i);
                    }
                }
            }
            Op::InsertMessage { id, .. } | Op::EraseMessage { id, .. } => {
                latest.remove(id.as_str());
            }
            Op::DeleteSession { .. } => latest.clear(),
            Op::UpsertSession { .. }
            | Op::UpdateMessageHeader { .. }
            | Op::InsertAttachment { .. }
            | Op::InsertSessionTree { .. }
            | Op::RecordFileChanges { .. }
            | Op::PruneFileChanges { .. }
            | Op::CollectBlobs { .. }
            | Op::Scrub
            | Op::IndexSearch
            | Op::AwaitPurge
            | Op::SetMeta { .. }
            | Op::Flush => {}
        }
    }
    superseded
}

#[allow(clippy::too_many_arguments)]
fn apply_batch(
    conn: &Connection,
    ops: &[Op],
    env: &Env,
    stats: &Stats,
    closing: &AtomicBool,
    deferred: &mut Deferred,
    search: &mut SearchQueue,
    purge: &mut PurgeQueue,
) -> Vec<WriteResult> {
    let superseded = coalesce(ops);
    let mut results: Vec<Option<WriteResult>> = vec![None; ops.len()];
    if let Err(e) = begin(conn, closing) {
        return vec![Err(e); ops.len()];
    }
    deferred.begin_segment();
    let mut tx_start = 0;
    for (i, op) in ops.iter().enumerate() {
        if superseded[i].is_some() {
            stats.coalesced.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let result = apply_op(conn, op, env, deferred, search, purge);
        if result.is_err() && conn.is_autocommit() {
            // SQLite rolled the whole transaction back (I/O error, disk full...): every earlier
            // write of this transaction is gone too, so their callers must hear about it.
            let reason = match &result {
                Err(e) => e.to_string(),
                Ok(()) => String::new(),
            };
            for slot in &mut results[tx_start..i] {
                if matches!(slot, Some(Ok(()))) {
                    *slot = Some(Err(WriteError::Sqlite(format!(
                        "transaction rolled back by a later failure: {reason}"
                    ))));
                }
            }
            results[i] = Some(result);
            tx_start = i + 1;
            // The rolled-back transaction takes the blob deletions it planned with it.
            deferred.discard_segment();
            if let Err(e) = begin(conn, closing) {
                for slot in &mut results[tx_start..] {
                    *slot = Some(Err(e.clone()));
                }
                return finish_results(results, &superseded);
            }
            deferred.begin_segment();
            continue;
        }
        results[i] = Some(result);
    }
    if let Err(e) = commit(conn, closing) {
        if !conn.is_autocommit() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        deferred.discard_segment();
        for slot in &mut results[tx_start..] {
            if matches!(slot, Some(Ok(()))) {
                *slot = Some(Err(e.clone()));
            }
        }
    }
    finish_results(results, &superseded)
}

fn finish_results(mut results: Vec<Option<WriteResult>>, superseded: &[Option<usize>]) -> Vec<WriteResult> {
    for (i, later) in superseded.iter().enumerate() {
        if let Some(later) = *later {
            results[i] = results[later].clone();
        }
    }
    results.into_iter().map(|r| r.unwrap_or(Ok(()))).collect()
}

trait WriteCtx<T> {
    fn wctx(self, what: impl FnOnce() -> String) -> Result<T, WriteError>;
}

impl<T> WriteCtx<T> for rusqlite::Result<T> {
    fn wctx(self, what: impl FnOnce() -> String) -> Result<T, WriteError> {
        self.map_err(|e| WriteError::Sqlite(format!("{}: {e}", what())))
    }
}

fn exec(conn: &Connection, sql: &str) -> WriteResult {
    conn.prepare_cached(sql)
        .and_then(|mut s| s.execute([]))
        .map(drop)
        .wctx(|| sql.to_owned())
}

/// `SQLITE_BUSY`: another connection (in practice another process, e.g. a SQLite browser with
/// unsaved edits or the sqlite3 shell inside `BEGIN`) holds the database's write lock.
fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(err, _) if err.code == rusqlite::ErrorCode::DatabaseBusy)
}

/// Runs `BEGIN IMMEDIATE` or `COMMIT`, waiting for as long as another process holds the write
/// lock. Giving up would fail every write of the batch, awaited message inserts included, and
/// the daemon would carry on with history the database never received. The single writer owns
/// the order, so retrying the same batch keeps every later write queued behind it. The wait
/// ends only when the store shuts down (`closing`), which fails the batch as before.
///
/// Both statements may be retried: a failed `BEGIN` starts nothing, and a `COMMIT` that returns
/// `SQLITE_BUSY` leaves the transaction open.
fn exec_waiting(conn: &Connection, sql: &str, closing: &AtomicBool) -> WriteResult {
    let started = Instant::now();
    let mut last_report: Option<Instant> = None;
    loop {
        let err = match conn.prepare_cached(sql).and_then(|mut s| s.execute([])) {
            Ok(_) => {
                if last_report.is_some() {
                    tracing::info!(statement = sql, waited = ?started.elapsed(), "store database write lock acquired; queued writes resume");
                }
                return Ok(());
            }
            Err(e) => e,
        };
        if !is_busy(&err) || closing.load(Ordering::Relaxed) {
            return Err(WriteError::Sqlite(format!("{sql}: {err}")));
        }
        if last_report.is_none_or(|at| at.elapsed() >= BUSY_REPORT_EVERY) {
            tracing::warn!(
                statement = sql,
                waited = ?started.elapsed(),
                "another process holds the write lock on the store database; writes stay queued until it is released"
            );
            last_report = Some(Instant::now());
        }
        std::thread::sleep(BUSY_RETRY_PAUSE);
    }
}

fn begin(conn: &Connection, closing: &AtomicBool) -> WriteResult {
    if !conn.is_autocommit() {
        // Never expected; recovering here keeps one stuck transaction from failing every
        // later batch with "cannot start a transaction within a transaction".
        tracing::error!("store writer found an open transaction; rolling it back");
        let _ = exec(conn, "ROLLBACK");
    }
    exec_waiting(conn, "BEGIN IMMEDIATE", closing)
}

fn commit(conn: &Connection, closing: &AtomicBool) -> WriteResult {
    exec_waiting(conn, "COMMIT", closing)
}

/// Runs a multi-statement op atomically inside the batch transaction so a failure undoes only
/// this op, not the other callers' writes.
fn in_savepoint(conn: &Connection, f: impl FnOnce() -> WriteResult) -> WriteResult {
    exec(conn, "SAVEPOINT op")?;
    match f() {
        Ok(()) => exec(conn, "RELEASE op"),
        Err(e) => {
            if !conn.is_autocommit() {
                let _ = exec(conn, "ROLLBACK TO op");
                let _ = exec(conn, "RELEASE op");
            }
            Err(e)
        }
    }
}

/// Search-index upkeep that rides along with a write. It runs in its own savepoint and never fails
/// the write it belongs to: on an error its changes are undone, a warning is logged, and the
/// document is indexed by a later round (it stays marked pending). Only when SQLite rolled the
/// whole transaction back does the error go to the caller, since the write itself is gone then.
fn search_upkeep(conn: &Connection, what: &str, f: impl FnOnce() -> rusqlite::Result<()>) -> WriteResult {
    exec(conn, "SAVEPOINT search")?;
    match f() {
        Ok(()) => exec(conn, "RELEASE search"),
        Err(e) => {
            if conn.is_autocommit() {
                return Err(WriteError::Sqlite(format!("{what}: {e}")));
            }
            let _ = exec(conn, "ROLLBACK TO search");
            let _ = exec(conn, "RELEASE search");
            tracing::warn!(error = %e, "search index: {what} failed; the document is indexed later");
            Ok(())
        }
    }
}

/// [`search_upkeep`] for a single statement, which is atomic by itself.
fn search_mark(conn: &Connection, what: &str, result: rusqlite::Result<bool>) -> Result<bool, WriteError> {
    match result {
        Ok(marked) => Ok(marked),
        Err(e) if conn.is_autocommit() => Err(WriteError::Sqlite(format!("{what}: {e}"))),
        Err(e) => {
            tracing::warn!(error = %e, "search index: {what} failed");
            Ok(false)
        }
    }
}

/// Runs `sql` ([`SHARE_ATTACHMENT`] or [`SHARE_ATTACHMENT_OF_MESSAGE`]) for every attachment
/// id, with `referrer` as the second parameter.
fn share_attachments(conn: &Connection, sql: &str, ids: &[String], referrer: &str) -> WriteResult {
    if ids.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(sql).wctx(|| "prepare attachment sharing".to_owned())?;
    for id in ids {
        stmt.execute(params![id, referrer]).wctx(|| format!("share attachment {id}"))?;
    }
    Ok(())
}

fn apply_op(
    conn: &Connection,
    op: &Op,
    env: &Env,
    deferred: &mut Deferred,
    search: &mut SearchQueue,
    purge: &mut PurgeQueue,
) -> WriteResult {
    match op {
        Op::Flush => Ok(()),
        Op::SetMeta { key, value } => {
            match value {
                Some(v) => conn
                    .prepare_cached("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
                    .and_then(|mut s| s.execute(params![key, v])),
                None => conn.prepare_cached("DELETE FROM meta WHERE key = ?1").and_then(|mut s| s.execute([key])),
            }
            .wctx(|| format!("set {key} in the meta table"))?;
            Ok(())
        }
        Op::UpsertSession { id, updated_at, group_id, data, attachments, title } => {
            let upsert = || -> WriteResult {
                let updated = conn
                    .prepare_cached("UPDATE sessions SET updated_at = ?2, group_id = ?3, data = ?4 WHERE id = ?1")
                    .and_then(|mut s| s.execute(params![id, updated_at, group_id, data]))
                    .wctx(|| format!("update session {id}"))?;
                if updated == 0 {
                    // message_count is owned by the store; seed it in case messages arrived first.
                    conn.prepare_cached(
                        "INSERT INTO sessions (id, updated_at, group_id, data, message_count)
                         VALUES (?1, ?2, ?3, ?4, (SELECT COUNT(*) FROM messages WHERE session_id = ?1))",
                    )
                    .and_then(|mut s| s.execute(params![id, updated_at, group_id, data]))
                    .wctx(|| format!("insert session {id}"))?;
                }
                share_attachments(conn, SHARE_ATTACHMENT, attachments, id)
            };
            if attachments.is_empty() { upsert() } else { in_savepoint(conn, upsert) }?;
            // One lookup when the title did not change (its digest is compared).
            search_upkeep(conn, "index the session title", || match title {
                Some(doc) => search::put_doc(conn, id, id, -1, doc),
                None => search::drop_doc(conn, id, -1),
            })
        }
        Op::DeleteSession { id } => {
            // Only the session row and its search documents go here, in one small transaction: the
            // session is gone from every listing and from search when the caller hears back. Its
            // messages, parts and attachment rows follow in background rounds (see `purge`), which
            // also unlink the blobs nothing refers to any more and truncate the WAL at the end.
            let mut candidates = HashSet::new();
            let mut deleted_rows = 0;
            in_savepoint(conn, || {
                gc::session_row_digests(conn, id, &mut candidates)
                    .wctx(|| format!("collect the blobs of session {id}"))?;
                // The title only: the messages' index entries are the costly part (secure-delete),
                // so they go with the purge rounds; search ignores sessions without a row meanwhile.
                deleted_rows += search::delete_title(conn, id)
                    .wctx(|| format!("delete the title of session {id} from the search index"))?;
                deleted_rows += conn
                    .prepare_cached("DELETE FROM sessions WHERE id = ?1")
                    .and_then(|mut s| s.execute([id]))
                    .wctx(|| format!("delete session {id}"))?;
                Ok(())
            })?;
            // Nothing to do for an unknown session.
            if deleted_rows > 0 || purge::has_rows(conn, id).wctx(|| format!("look for the rows of session {id}"))? {
                purge.push(id.clone(), candidates);
            }
            Ok(())
        }
        Op::InsertMessage { id, session_id, seq, data, parts, attachments, blobs, search: docs } => {
            in_savepoint(conn, || insert_message(conn, id, session_id, *seq, data, parts, attachments))?;
            deferred.release.extend(blobs.iter().cloned());
            // The parts are complete as inserted: indexed now, nothing of the message pending.
            search.forget_message(id);
            search_upkeep(conn, "index the message", || search::index_message(conn, session_id, id, docs))
        }
        Op::UpdateMessageHeader { id, data } => {
            let updated = conn
                .prepare_cached("UPDATE messages SET data = ?2 WHERE id = ?1")
                .and_then(|mut s| s.execute(params![id, data]))
                .wctx(|| format!("update message {id}"))?;
            if updated == 0 {
                return Err(WriteError::NotFound(format!("message {id}")));
            }
            // The daemon writes the header when the message finished: its parts are final.
            search.forget_message(id);
            search_upkeep(conn, "index the finished message", || search::index_pending_of_message(conn, id))
        }
        Op::UpsertPart { message_id, idx, data, attachments, blobs, searchable } => {
            let upsert = || -> WriteResult {
                // The EXISTS guard keeps orphan parts (which delete_session could never reach) out.
                let changed = conn
                    .prepare_cached(
                        "INSERT INTO parts (message_id, idx, data)
                         SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM messages WHERE id = ?1)
                         ON CONFLICT (message_id, idx) DO UPDATE SET data = excluded.data",
                    )
                    .and_then(|mut s| s.execute(params![message_id, i64::from(*idx), data]))
                    .wctx(|| format!("upsert part {idx} of {message_id}"))?;
                if changed == 0 {
                    return Err(WriteError::NotFound(format!(
                        "message {message_id} (while upserting part {idx})"
                    )));
                }
                share_attachments(conn, SHARE_ATTACHMENT_OF_MESSAGE, attachments, message_id)
            };
            // Streaming checkpoints rarely carry attachments; keep their fast path lean.
            let result = if attachments.is_empty() { upsert() } else { in_savepoint(conn, upsert) };
            result?;
            deferred.release.extend(blobs.iter().cloned());
            // Streaming checkpoints are only marked, not tokenized: the part is indexed once it
            // settles (see `search.rs`). A part this process already marked skips the statement.
            let marked = if *searchable && search.contains(message_id, i64::from(*idx)) {
                true
            } else {
                search_mark(conn, "mark a part for indexing", search::mark_part(conn, message_id, *idx, *searchable))?
            };
            if marked {
                search.touch(message_id, *idx, Instant::now());
            }
            Ok(())
        }
        Op::InsertAttachment { id, session_id, sha256, created_at, data } => {
            conn.prepare_cached(
                "INSERT INTO attachments (id, session_id, sha256, created_at, data)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (id) DO UPDATE SET session_id = excluded.session_id,
                     sha256 = excluded.sha256, data = excluded.data",
            )
            .and_then(|mut s| s.execute(params![id, session_id, sha256, created_at, data]))
            .map(drop)
            .wctx(|| format!("insert attachment {id}"))?;
            deferred.release.push(sha256.clone());
            Ok(())
        }
        Op::InsertSessionTree { session, messages } => in_savepoint(conn, || {
            apply_op(conn, session, env, deferred, search, purge)?;
            for message in messages {
                apply_op(conn, message, env, deferred, search, purge)?;
            }
            Ok(())
        }),
        Op::EraseMessage { id, session_id, data, attachments } => {
            let mut orphans = Vec::new();
            in_savepoint(conn, || {
                let mut candidates = HashSet::new();
                gc::message_digests(conn, id, attachments, &mut candidates)
                    .wctx(|| format!("collect the blobs of message {id}"))?;
                // The prior content of the files its calls changed is content of the message too.
                file_changes::delete_message(conn, id, &mut candidates)
                    .wctx(|| format!("delete the file history of message {id}"))?;
                search::drop_message(conn, id).wctx(|| format!("delete the search index of message {id}"))?;
                conn.prepare_cached("DELETE FROM parts WHERE message_id = ?1")
                    .and_then(|mut s| s.execute([id]))
                    .wctx(|| format!("delete the parts of message {id}"))?;
                let updated = conn
                    .prepare_cached("UPDATE messages SET data = ?2 WHERE id = ?1")
                    .and_then(|mut s| s.execute(params![id, data]))
                    .wctx(|| format!("update message {id}"))?;
                if updated == 0 {
                    return Err(WriteError::NotFound(format!("message {id}")));
                }
                // Only this session's own attachment rows, and only those no other message of it
                // (or its queue) names: a shared one lost its owner when the other reference was
                // written, and a message sent again after a rewind names the same attachment.
                let mut stmt = conn
                    .prepare_cached(
                        "DELETE FROM attachments WHERE id = ?1 AND session_id = ?2
                         AND NOT EXISTS (SELECT 1 FROM parts p JOIN messages m ON m.id = p.message_id
                                         WHERE m.session_id = ?2 AND instr(p.data, ?1) > 0)
                         AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = ?2 AND instr(s.data, ?1) > 0)",
                    )
                    .wctx(|| "prepare attachment deletion".to_owned())?;
                for attachment in attachments {
                    stmt.execute(params![attachment, session_id]).wctx(|| format!("delete attachment {attachment}"))?;
                }
                orphans = gc::unreferenced(conn, &env.blobs_dir, candidates)
                    .wctx(|| format!("look for blobs left without a reference by message {id}"))?;
                Ok(())
            })?;
            search.forget_message(id);
            deferred.unlink.extend(orphans.into_iter().map(|sha| Unlink { sha, report: None }));
            deferred.wal_requests += 1;
            Ok(())
        }
        Op::RecordFileChanges { rows, budget } => {
            let mut orphans = Vec::new();
            in_savepoint(conn, || {
                let mut sessions: Vec<&str> = Vec::new();
                for row in rows {
                    let inserted = file_changes::insert(conn, row)
                        .wctx(|| format!("record a change to {} in session {}", row.path, row.session_id))?;
                    if inserted && !sessions.contains(&row.session_id.as_str()) {
                        sessions.push(&row.session_id);
                    }
                }
                let mut freed = HashSet::new();
                if let Some(budget) = budget {
                    for session in sessions {
                        file_changes::enforce_budget(conn, session, *budget, &mut freed)
                            .wctx(|| format!("keep the file history of session {session} within its budget"))?;
                    }
                }
                if !freed.is_empty() {
                    orphans = gc::unreferenced(conn, &env.blobs_dir, freed)
                        .wctx(|| "look for blobs the file history no longer keeps".to_owned())?;
                }
                Ok(())
            })?;
            deferred.release.extend(rows.iter().filter_map(|r| r.blob.clone()));
            deferred.unlink.extend(orphans.into_iter().map(|sha| Unlink { sha, report: None }));
            Ok(())
        }
        Op::PruneFileChanges { before_ms, removed } => {
            let mut orphans = Vec::new();
            in_savepoint(conn, || {
                let mut freed = HashSet::new();
                let n = file_changes::prune(conn, *before_ms, &mut freed).wctx(|| "drop old file history".to_owned())?;
                *removed.lock().unwrap_or_else(PoisonError::into_inner) = n as u64;
                orphans = gc::unreferenced(conn, &env.blobs_dir, freed)
                    .wctx(|| "look for blobs the file history no longer keeps".to_owned())?;
                Ok(())
            })?;
            deferred.unlink.extend(orphans.into_iter().map(|sha| Unlink { sha, report: None }));
            Ok(())
        }
        Op::CollectBlobs { min_age, report, only_if_due } => {
            if *only_if_due && !gc::sweep_due(conn).wctx(|| "read the time of the last blob sweep".to_owned())? {
                return Ok(());
            }
            let mut planned = BlobGcReport::default();
            let orphans = gc::plan_orphan_sweep(conn, &env.blobs_dir, &env.pins, *min_age, &mut planned)
                .wctx(|| "look for unreferenced blobs".to_owned())?;
            gc::record_sweep(conn).wctx(|| "record the time of the blob sweep".to_owned())?;
            *lock_report(report) = planned;
            deferred
                .unlink
                .extend(orphans.into_iter().map(|sha| Unlink { sha, report: Some(report.clone()) }));
            Ok(())
        }
        Op::Scrub => Err(WriteError::Sqlite("internal error: scrub cannot run inside a transaction".to_owned())),
        Op::AwaitPurge => Err(WriteError::Sqlite("internal error: await_purge is answered by the run loop".to_owned())),
        Op::IndexSearch => {
            in_savepoint(conn, || search::index_round(conn, search).wctx(|| "update the search index".to_owned()))
        }
    }
}

/// The statements of [`Op::InsertMessage`]; the caller wraps them in a savepoint.
fn insert_message(
    conn: &Connection,
    id: &str,
    session_id: &str,
    seq: i64,
    data: &str,
    parts: &[String],
    attachments: &[String],
) -> WriteResult {
    let updated = conn
        .prepare_cached("UPDATE messages SET seq = ?3, data = ?4 WHERE id = ?1 AND session_id = ?2")
        .and_then(|mut s| s.execute(params![id, session_id, seq, data]))
        .wctx(|| format!("insert message {id}"))?;
    if updated == 0 {
        conn.prepare_cached("INSERT INTO messages (id, session_id, seq, data) VALUES (?1, ?2, ?3, ?4)")
            .and_then(|mut s| s.execute(params![id, session_id, seq, data]))
            .wctx(|| format!("insert message {id} (session {session_id}, seq {seq})"))?;
        conn.prepare_cached("UPDATE sessions SET message_count = message_count + 1 WHERE id = ?1")
            .and_then(|mut s| s.execute([session_id]))
            .wctx(|| format!("bump message_count of {session_id}"))?;
    } else {
        // Re-inserting an existing message replaces its parts wholesale.
        conn.prepare_cached("DELETE FROM parts WHERE message_id = ?1 AND idx >= ?2")
            .and_then(|mut s| s.execute(params![id, parts.len() as i64]))
            .wctx(|| format!("trim parts of {id}"))?;
    }
    {
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO parts (message_id, idx, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT (message_id, idx) DO UPDATE SET data = excluded.data",
            )
            .wctx(|| format!("insert parts of {id}"))?;
        for (idx, part) in parts.iter().enumerate() {
            stmt.execute(params![id, idx as i64, part]).wctx(|| format!("insert part {idx} of {id}"))?;
        }
    }
    share_attachments(conn, SHARE_ATTACHMENT, attachments, session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(m: &str, idx: u32) -> Op {
        Op::UpsertPart {
            message_id: m.into(),
            idx,
            data: String::new(),
            attachments: Vec::new(),
            blobs: Vec::new(),
            searchable: false,
        }
    }

    #[test]
    fn coalesce_keeps_last_upsert_per_key() {
        let ops = vec![up("a", 0), up("a", 1), up("a", 0), up("b", 0), up("a", 0)];
        assert_eq!(coalesce(&ops), vec![Some(4), None, Some(4), None, None]);
    }

    #[test]
    fn coalesce_respects_barriers() {
        let insert = Op::InsertMessage {
            id: "a".into(),
            session_id: "s".into(),
            seq: 0,
            data: String::new(),
            parts: vec![],
            attachments: vec![],
            blobs: vec![],
            search: vec![],
        };
        let ops = vec![up("a", 0), up("b", 0), insert, up("a", 0), up("b", 0)];
        // The insert of message `a` is a barrier for `a` only.
        assert_eq!(coalesce(&ops), vec![None, Some(4), None, None, None]);

        let ops = vec![up("a", 0), Op::DeleteSession { id: "s".into() }, up("a", 0)];
        assert_eq!(coalesce(&ops), vec![None, None, None]);

        let header = Op::UpdateMessageHeader { id: "a".into(), data: String::new() };
        let ops = vec![up("a", 0), header, Op::Flush, up("a", 0)];
        assert_eq!(coalesce(&ops), vec![Some(3), None, None, None]);
    }

    #[test]
    fn a_rolled_back_transaction_takes_its_planned_deletions_with_it() {
        let unlink = |sha: &str| Unlink { sha: sha.into(), report: None };
        let mut deferred = Deferred::default();
        deferred.begin_segment();
        deferred.release.push("kept-pin".into());
        deferred.unlink.push(unlink("first"));
        deferred.wal_requests += 1;
        // SQLite rolled this transaction back: nothing it planned may happen.
        deferred.discard_segment();
        assert!(deferred.release.is_empty() && deferred.unlink.is_empty());
        assert_eq!(deferred.wal_requests, 0);

        // The next transaction commits; what it planned stays, and an earlier rollback cannot
        // reach into it.
        deferred.begin_segment();
        deferred.unlink.push(unlink("second"));
        deferred.wal_requests += 1;
        deferred.begin_segment();
        deferred.unlink.push(unlink("third"));
        deferred.discard_segment();
        assert_eq!(deferred.unlink.iter().map(|u| u.sha.as_str()).collect::<Vec<_>>(), ["second"]);
        assert_eq!(deferred.wal_requests, 1);
    }

    #[test]
    fn deletes_and_collections_close_their_batch_and_scrubs_run_alone() {
        let delete = Op::DeleteSession { id: "s".into() };
        let collect =
            Op::CollectBlobs { min_age: Duration::ZERO, report: Arc::default(), only_if_due: false };
        assert!(delete.ends_batch() && collect.ends_batch());
        assert!(!up("a", 0).ends_batch() && !Op::Flush.ends_batch());
        assert!(Op::Scrub.is_exclusive() && !delete.is_exclusive());
        assert!(collect.silent() && Op::Scrub.silent() && !delete.silent() && !Op::Flush.silent());
    }

    #[test]
    fn coalesce_trivial_batches() {
        assert!(coalesce(&[]).is_empty());
        assert_eq!(coalesce(&[up("a", 0)]), vec![None]);
    }

    fn upsert_session(id: &str) -> Op {
        Op::UpsertSession {
            id: id.into(),
            updated_at: 1,
            group_id: None,
            data: "{}".into(),
            attachments: Vec::new(),
            title: None,
        }
    }

    /// A writer whose SQLite busy handler gives up after 20 ms instead of the real 10 s, so a
    /// test can hold the write lock "longer than busy_timeout" in a fraction of a second.
    fn impatient_writer(db: &Path) -> (Sender<Cmd>, JoinHandle<()>, Arc<AtomicBool>) {
        let conn = crate::schema::open_writer(db).unwrap();
        conn.busy_timeout(Duration::from_millis(20)).unwrap();
        let closing = Arc::new(AtomicBool::new(false));
        let env = Env { blobs_dir: db.with_file_name("blobs"), pins: Arc::new(BlobPins::default()) };
        let (tx, handle) = spawn(conn, db, env, Arc::new(Stats::default()), closing.clone()).unwrap();
        (tx, handle, closing)
    }

    fn submit(tx: &Sender<Cmd>, op: Op) -> oneshot::Receiver<WriteResult> {
        let (reply, done) = oneshot::channel();
        tx.send(Cmd { op, reply: Some(reply) }).unwrap();
        done
    }

    #[test]
    fn writes_wait_out_an_external_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("codado.db");
        let (tx, handle, _closing) = impatient_writer(&db);
        // Another process in a write transaction: a SQLite browser with unsaved edits, or the
        // sqlite3 shell inside BEGIN.
        let other = Connection::open(&db).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();

        let mut first = submit(&tx, upsert_session("ses_a"));
        let mut second = submit(&tx, upsert_session("ses_b"));
        std::thread::sleep(Duration::from_millis(500));
        // Many busy timeouts later, nothing has failed: the writes are still queued.
        assert!(matches!(first.try_recv(), Err(oneshot::error::TryRecvError::Empty)), "a write gave up on the lock");
        assert!(matches!(second.try_recv(), Err(oneshot::error::TryRecvError::Empty)), "a write gave up on the lock");

        other.execute_batch("COMMIT").unwrap();
        assert_eq!(first.blocking_recv().unwrap(), Ok(()));
        assert_eq!(second.blocking_recv().unwrap(), Ok(()));
        drop(tx);
        handle.join().unwrap();
        let stored: i64 = other.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, 2);
    }

    #[test]
    fn shutdown_stops_waiting_for_an_external_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("codado.db");
        let (tx, handle, closing) = impatient_writer(&db);
        let other = Connection::open(&db).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();

        let done = submit(&tx, upsert_session("ses_a"));
        std::thread::sleep(Duration::from_millis(100));
        closing.store(true, Ordering::Relaxed);
        drop(tx);
        // The writer gives up instead of keeping the dropping thread waiting forever.
        handle.join().unwrap();
        let err = done.blocking_recv().unwrap().unwrap_err();
        assert!(err.to_string().contains("BEGIN IMMEDIATE"), "{err}");
        other.execute_batch("ROLLBACK").unwrap();
    }
}
