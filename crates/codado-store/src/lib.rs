//! SQLite persistence + content-addressed blob store.
//! PUBLIC API CONTRACT — the daemon compiles against these signatures. Implementers may add
//! items and private modules but must not change existing signatures.
//!
//! Design: one dedicated writer thread owns the write connection and drains an ordered command
//! queue, grouping queued writes into one transaction (group commit). Reads use separate
//! read-only connections. WAL mode, synchronous=NORMAL. Blobs live as files at
//! `<data_dir>/blobs/<sha[0..2]>/<sha256>`, written atomically (temp file + rename).
//!
//! Ordering: every write is enqueued when its future is first polled (immediately for
//! [`Store::upsert_part_nowait`]) and writes are applied strictly in enqueue order. Awaited
//! writes resolve only after the transaction containing them committed.
//!
//! `Session::message_count` is owned by the store: [`Store::insert_message`] maintains it and
//! the value passed to [`Store::upsert_session`] is ignored.
//!
//! Locked database: while another process holds the database's write lock (a SQLite browser
//! with unsaved edits, the sqlite3 shell inside `BEGIN`), writes wait and a warning is logged
//! instead of failing. They resume in order once the lock is released. Only dropping the last
//! handle ends the wait, failing the writes still queued.
//!
//! Data at rest (hardening findings NET-01, SEC-SECRETS-16, LP-10):
//! - On Unix everything the store creates is owner-only (database, `-wal`, `-shm`, blobs
//!   directory, shards and blob files; modes are set at creation, never through the umask).
//! - The writer connection runs with `secure_delete`, so deleted and replaced rows are zeroed in
//!   the database pages. [`Store::delete_session`] removes the session row and its search words at
//!   once; its messages, parts and attachment rows follow in background rounds, after which the
//!   blob files nothing else refers to are deleted and the WAL, which would otherwise keep the
//!   rows' earlier page images, is truncated. [`Store::purged`] waits for that.
//! - [`Store::collect_blobs`] deletes blob files that no attachment row, part or session refers
//!   to; [`Store::scrub`] additionally vacuums the database file.
//! - A blob is trusted only if its content hashes to its name: `put` replaces a damaged copy,
//!   `get` refuses one, and [`Store::verify_blob`] checks one on disk (for streaming it out).

mod blobs;
mod checkpoint;
mod file_changes;
mod gc;
mod private;
mod purge;
mod reader;
mod schema;
mod search;
mod text;
mod usage;
mod writer;

use codado_core::blob::BlobStore;
use codado_core::{AttachmentId, AttachmentMeta, Message, MessageId, Part, Session, SessionId};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::oneshot;
use writer::{Cmd, Op};

pub use blobs::sha256_hex;
pub use file_changes::{FileChangeRecord, dropped as file_change_dropped};
pub use gc::BlobGcReport;
pub use schema::SCHEMA_VERSION;
pub use search::SearchHit;
pub use usage::{DayUsage, ProviderUsage, UsageSummary};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("store is closed")]
    Closed,
    #[error("not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// `meta` keys the store keeps itself; [`Store::set_meta`] refuses them.
const RESERVED_META_KEYS: &[&str] = &["schema_version", "last_blob_sweep", "backfilled_last_user_at"];

impl From<StoreError> for io::Error {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Io(e) => e,
            StoreError::NotFound(what) => {
                io::Error::new(io::ErrorKind::NotFound, format!("not found: {what}"))
            }
            other => io::Error::other(other),
        }
    }
}

/// Adds context to rusqlite errors.
pub(crate) trait SqlCtx<T> {
    fn ctx(self, what: &str) -> Result<T>;
    fn ctx_with(self, what: impl FnOnce() -> String) -> Result<T>;
}

impl<T> SqlCtx<T> for rusqlite::Result<T> {
    fn ctx(self, what: &str) -> Result<T> {
        self.map_err(|e| StoreError::Sqlite(format!("{what}: {e}")))
    }

    fn ctx_with(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|e| StoreError::Sqlite(format!("{}: {e}", what())))
    }
}

/// Writer-thread counters, for benchmarks and diagnostics. Maintenance that is not a write the
/// caller asked for (blob collection, scrubbing) is not counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreStats {
    /// Transactions (group commits) executed.
    pub batches: u64,
    /// Write commands processed, including flush markers.
    pub writes: u64,
    /// Part upserts skipped because a later upsert in the same batch replaced them.
    pub coalesced: u64,
    /// Write commands that failed.
    pub failed: u64,
}

/// Cheap to clone; all clones share the same writer thread and read pool.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("data_dir", &self.inner.data_dir).finish_non_exhaustive()
    }
}

struct Inner {
    tx: Option<Sender<Cmd>>,
    writer: Option<JoinHandle<()>>,
    readers: Arc<reader::ReadPool>,
    stats: Arc<writer::Stats>,
    /// Set when the last handle goes away: the writer then stops waiting out a write lock
    /// that another process holds, so dropping the store cannot hang forever.
    closing: Arc<AtomicBool>,
    /// Blobs that were just written and may not be recorded in the database yet.
    pins: Arc<blobs::BlobPins>,
    data_dir: PathBuf,
    db_path: PathBuf,
    blobs_dir: PathBuf,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.readers.close_idle();
        self.closing.store(true, Ordering::Relaxed);
        // Closing the channel lets the writer drain and commit everything already queued, then
        // exit; joining makes the data durable before the last handle is gone.
        drop(self.tx.take());
        if let Some(handle) = self.writer.take()
            && handle.thread().id() != std::thread::current().id()
            && handle.join().is_err()
        {
            tracing::error!("store writer thread panicked");
        }
    }
}

fn join_err(e: tokio::task::JoinError) -> StoreError {
    if e.is_cancelled() {
        StoreError::Closed
    } else {
        StoreError::Io(io::Error::other(format!("store task panicked: {e}")))
    }
}

fn to_i64(v: u64, what: &str) -> Result<i64> {
    i64::try_from(v).map_err(|_| StoreError::Sqlite(format!("{what} {v} does not fit in an INTEGER")))
}

/// The header row of a message: everything but its parts, which live in their own table.
fn header_json(m: &Message) -> Result<String> {
    // Listing every field (instead of `..m.clone()`) avoids cloning the parts, and a field added
    // to `Message` breaks this build instead of being silently dropped from storage.
    let header = Message {
        id: m.id.clone(),
        session_id: m.session_id.clone(),
        seq: m.seq,
        role: m.role,
        origin: m.origin.clone(),
        created_at: m.created_at,
        model: m.model.clone(),
        parts: Vec::new(),
        usage: m.usage,
        finish: m.finish,
        error: m.error.clone(),
        finished_at: m.finished_at,
        discarded: m.discarded,
        removed_at: m.removed_at,
        client_msg_id: m.client_msg_id.clone(),
    };
    Ok(serde_json::to_string(&header)?)
}

/// Appends the digest of the blob a part names directly: the full output of a truncated tool
/// result. (Attachments have rows of their own, which release their pins when written.)
fn part_blobs(part: &Part, out: &mut Vec<String>) {
    if let Part::ToolCall(call) = part
        && let Some(output) = &call.output
        && let Some(sha) = &output.full_output_blob
        && let Ok(sha) = blobs::normalize_sha(sha)
    {
        out.push(sha);
    }
}

/// Appends the ids of the attachments `part` refers to: an attached file, or files a tool
/// produced (e.g. `read` on an image). The writer uses them to keep attachments that another
/// session refers to from being deleted with the session that uploaded them.
fn part_attachments(part: &Part, out: &mut Vec<String>) {
    match part {
        Part::Attachment { attachment } => out.push(attachment.id.0.clone()),
        Part::ToolCall(call) => {
            if let Some(output) = &call.output {
                out.extend(output.attachments.iter().map(|a| a.id.0.clone()));
            }
        }
        Part::Text { .. } | Part::Reasoning { .. } | Part::Note { .. } | Part::QuickReply { .. } | Part::Unknown => {}
    }
}

fn session_op(session: &Session) -> Result<Op> {
    Ok(Op::UpsertSession {
        id: session.id.0.clone(),
        updated_at: session.updated_at,
        group_id: session.group_id.clone(),
        data: serde_json::to_string(session)?,
        attachments: session.queued.iter().flat_map(|q| q.attachments.iter().map(|a| a.0.clone())).collect(),
        title: search::IndexDoc::new(search::Column::Title, &session.title),
    })
}

fn message_op(message: &Message) -> Result<Op> {
    let parts = message.parts.iter().map(serde_json::to_string).collect::<std::result::Result<Vec<_>, _>>()?;
    let mut attachments = Vec::new();
    let mut blobs = Vec::new();
    let mut search = Vec::new();
    for (idx, part) in message.parts.iter().enumerate() {
        part_attachments(part, &mut attachments);
        part_blobs(part, &mut blobs);
        // Tokenized here, off the writer thread.
        if let Some(doc) = search::part_doc(part) {
            search.push((u32::try_from(idx).unwrap_or(u32::MAX), doc));
        }
    }
    Ok(Op::InsertMessage {
        id: message.id.0.clone(),
        session_id: message.session_id.0.clone(),
        seq: to_i64(message.seq, "message seq")?,
        data: header_json(message)?,
        parts,
        attachments,
        blobs,
        search,
    })
}

impl Store {
    /// Opens (creating and migrating if needed) `<data_dir>/codado.db` and `<data_dir>/blobs`.
    pub async fn open(data_dir: &Path) -> Result<Store> {
        let data_dir = data_dir.to_path_buf();
        tokio::task::spawn_blocking(move || Self::open_blocking(data_dir))
            .await
            .map_err(join_err)?
    }

    fn open_blocking(data_dir: PathBuf) -> Result<Store> {
        let blobs_dir = data_dir.join("blobs");
        // New directories are owner-only on Unix. The data directory itself is not touched when
        // it exists: its owner (the daemon) decides its mode.
        private::create_dir_all(&blobs_dir).map_err(|e| {
            StoreError::Io(io::Error::new(e.kind(), format!("create {}: {e}", blobs_dir.display())))
        })?;
        private::tighten_dir(&blobs_dir);
        blobs::sweep_stale_temps(&blobs_dir);
        let db_path = data_dir.join("codado.db");
        private::prepare_database_files(&db_path)?;
        let conn = schema::open_writer(&db_path)?;
        let readers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        let stats = Arc::new(writer::Stats::default());
        let closing = Arc::new(AtomicBool::new(false));
        let pins = Arc::new(blobs::BlobPins::default());
        let env = writer::Env { blobs_dir: blobs_dir.clone(), pins: pins.clone() };
        let (tx, handle) =
            writer::spawn(conn, &db_path, env, stats.clone(), closing.clone()).map_err(|e| {
                StoreError::Io(io::Error::new(e.kind(), format!("spawn store writer thread: {e}")))
            })?;
        let store = Store {
            inner: Arc::new(Inner {
                tx: Some(tx),
                writer: Some(handle),
                readers: Arc::new(reader::ReadPool::new(db_path.clone(), readers)),
                stats,
                closing,
                pins,
                data_dir,
                db_path,
                blobs_dir,
            }),
        };
        // Blobs that earlier builds left behind when sessions were deleted. Queued first, so it
        // runs before any write; only blobs older than an hour go (see `gc::ORPHAN_MIN_AGE`), and
        // it is skipped when a sweep ran within the day.
        let sweep = Op::CollectBlobs {
            min_age: gc::ORPHAN_MIN_AGE,
            report: Arc::default(),
            only_if_due: true,
        };
        if store.send(sweep, None).is_err() {
            tracing::warn!("store closed before the blob sweep could be queued");
        }
        Ok(store)
    }

    pub async fn list_sessions(&self) -> Result<Vec<Session>> {
        self.read(reader::list_sessions).await
    }

    pub async fn get_session(&self, id: &SessionId) -> Result<Option<Session>> {
        let id = id.0.clone();
        self.read(move |c| reader::get_session(c, &id)).await
    }

    /// Insert or replace the session row (title, status, usage, queued, todos, meta...).
    pub async fn upsert_session(&self, session: &Session) -> Result<()> {
        self.submit(session_op(session)?).await
    }

    /// Stores a new session together with its messages, all or nothing (a fork): a crash or a
    /// failed write never leaves a session with half its history. Attachments the messages name
    /// become shared, so they outlive the session they were uploaded to.
    pub async fn insert_session_with_messages(&self, session: &Session, messages: &[Message]) -> Result<()> {
        let session_op = session_op(session)?;
        let messages = messages.iter().map(message_op).collect::<Result<Vec<_>>>()?;
        self.submit(Op::InsertSessionTree { session: Box::new(session_op), messages }).await
    }

    /// Erases the content of a message for good: its parts, its search entries, the attachments
    /// only it refers to, and the blob files nothing else refers to. The row stays with the header
    /// of `message` (written without parts), so the spend it carries still counts. Like
    /// [`Store::delete_session`], the files are gone and the WAL is truncated when this returns.
    /// Pass the message with its parts: they name the attachments.
    pub async fn erase_message(&self, message: &Message) -> Result<()> {
        let mut attachments = Vec::new();
        for part in &message.parts {
            part_attachments(part, &mut attachments);
        }
        self.submit(Op::EraseMessage {
            id: message.id.0.clone(),
            session_id: message.session_id.0.clone(),
            data: header_json(message)?,
            attachments,
        })
        .await
    }

    /// Deletes the session. When this returns its row and its search words are gone, so it is in
    /// no listing and no search any more; this is a small transaction however long the session is.
    /// Its messages, parts and attachment rows, and then the blob files (attachment bytes, full tool
    /// outputs) that nothing else refers to, are deleted in background rounds that let other
    /// sessions' writes through in between; the last one truncates the WAL so the deleted rows'
    /// earlier page images do not linger in it. [`Store::purged`] waits for all of it; rows left by
    /// a process that ended in the middle are found and deleted after the next open.
    /// Attachment rows recorded for the session are deleted too, except attachments another
    /// session refers to (in a message part or a queued message): those lose their owner when
    /// that reference is written and stay, with their blobs, so the other session can still
    /// load them. Deleting an unknown session is not an error.
    pub async fn delete_session(&self, id: &SessionId) -> Result<()> {
        self.submit(Op::DeleteSession { id: id.0.clone() }).await
    }

    /// Waits until every deleted session's rows, blobs and WAL images are gone (see
    /// [`Store::delete_session`]). Returns at once when nothing is being purged.
    pub async fn purged(&self) -> Result<()> {
        self.submit(Op::AwaitPurge).await
    }

    /// All messages of a session ordered by `seq`, with parts ordered by index.
    /// `parts[i]` is always the part stored at index `i`; a missing index reads as
    /// `Part::Unknown`.
    pub async fn load_messages(&self, session_id: &SessionId) -> Result<Vec<Message>> {
        let id = session_id.0.clone();
        self.read(move |c| reader::load_messages(c, &id)).await
    }

    /// Inserts a message header and all its current parts.
    /// Inserting a message id that already exists in the same session replaces its header and
    /// all its parts. A different message with the same `(session_id, seq)` is an error.
    /// Its Text/Reasoning parts are searchable as soon as this returns.
    pub async fn insert_message(&self, message: &Message) -> Result<()> {
        self.submit(message_op(message)?).await
    }

    /// Updates usage / finish / error / model of an existing message (not its parts).
    /// Fails with [`StoreError::NotFound`] when the message does not exist.
    /// The daemon writes the header when a message finished, so this also indexes the parts of
    /// the message written since (see [`Store::search_sessions`]).
    pub async fn update_message_header(&self, message: &Message) -> Result<()> {
        let op = Op::UpdateMessageHeader { id: message.id.0.clone(), data: header_json(message)? };
        self.submit(op).await
    }

    /// Insert or replace one part.
    /// Fails with [`StoreError::NotFound`] when the message has not been inserted.
    /// A Text/Reasoning part becomes searchable once it settles: when its message's header is
    /// updated, or two seconds after the last write to it (a part still waiting when the store
    /// closes is indexed after the next open).
    pub async fn upsert_part(&self, message_id: &MessageId, index: u32, part: &Part) -> Result<()> {
        let mut attachments = Vec::new();
        part_attachments(part, &mut attachments);
        let mut blobs = Vec::new();
        part_blobs(part, &mut blobs);
        let op = Op::UpsertPart {
            message_id: message_id.0.clone(),
            idx: index,
            data: serde_json::to_string(part)?,
            attachments,
            blobs,
            searchable: search::is_indexed(part),
        };
        self.submit(op).await
    }

    /// The value of `key` in the `meta` table (small daemon state that belongs to no session), if
    /// it is set.
    pub async fn meta(&self, key: &str) -> Result<Option<String>> {
        let key = key.to_owned();
        self.read(move |conn| {
            use rusqlite::OptionalExtension;
            conn.query_row("SELECT value FROM meta WHERE key = ?1", [&key], |row| row.get(0))
                .optional()
                .map_err(|e| StoreError::Sqlite(format!("read {key} from the meta table: {e}")))
        })
        .await
    }

    /// Sets `key` in the `meta` table to `value`, or removes it (`None`), in order with every
    /// other write. Keys the store uses itself (`schema_version`, `last_blob_sweep`...) are refused.
    pub async fn set_meta(&self, key: &str, value: Option<&str>) -> Result<()> {
        if RESERVED_META_KEYS.contains(&key) {
            return Err(StoreError::Sqlite(format!("`{key}` is the store's own meta key")));
        }
        self.submit(Op::SetMeta { key: key.to_owned(), value: value.map(str::to_owned) }).await
    }

    /// [`Store::set_meta`] without waiting: enqueued in order behind every earlier write, never
    /// blocks the caller. Errors are logged.
    pub fn set_meta_nowait(&self, key: &str, value: Option<&str>) {
        if RESERVED_META_KEYS.contains(&key) {
            tracing::error!(key, "refusing to set the store's own meta key");
            return;
        }
        if self.send(Op::SetMeta { key: key.to_owned(), value: value.map(str::to_owned) }, None).is_err() {
            tracing::error!(key, "store is closed; meta value dropped");
        }
    }

    /// Fire-and-forget variant for streaming checkpoints: enqueued in order behind every
    /// earlier write, never blocks the caller. Errors are logged.
    pub fn upsert_part_nowait(&self, message_id: &MessageId, index: u32, part: &Part) {
        let data = match serde_json::to_string(part) {
            Ok(data) => data,
            Err(e) => {
                tracing::error!(message = %message_id, index, error = %e, "cannot serialize part");
                return;
            }
        };
        let mut attachments = Vec::new();
        part_attachments(part, &mut attachments);
        let mut blobs = Vec::new();
        part_blobs(part, &mut blobs);
        let op = Op::UpsertPart {
            message_id: message_id.0.clone(),
            idx: index,
            data,
            attachments,
            blobs,
            searchable: search::is_indexed(part),
        };
        if self.send(op, None).is_err() {
            tracing::error!(message = %message_id, index, "store is closed; part checkpoint dropped");
        }
    }

    /// Records changes to files for "rewind files" (docs/CHECKPOINTS_PLAN.md), all or nothing.
    /// Their content must already be in the blob store (`BlobStore::put`), which pins it until this
    /// write has committed. With `budget`, each session written to keeps at most that many bytes of
    /// prior content: beyond it, its oldest content is dropped (the row stays, without its blob)
    /// and the blob files nothing else names are deleted. Rows of a session that no longer exists
    /// are skipped.
    pub async fn record_file_changes(&self, rows: Vec<FileChangeRecord>, budget: Option<u64>) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.submit(Op::RecordFileChanges { rows, budget }).await
    }

    /// Every recorded change to files of a session, in the order they were recorded.
    pub async fn file_changes(&self, session_id: &SessionId) -> Result<Vec<FileChangeRecord>> {
        let id = session_id.0.clone();
        self.read(move |c| file_changes::of_session(c, &id).ctx("read the file history")).await
    }

    /// Drops the file history recorded before `before_ms` (milliseconds since the Unix epoch) and
    /// the blob files nothing else names; returns how many changes went.
    pub async fn prune_file_changes(&self, before_ms: i64) -> Result<u64> {
        let removed = Arc::new(Mutex::new(0u64));
        self.submit(Op::PruneFileChanges { before_ms, removed: removed.clone() }).await?;
        let n = *removed.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(n)
    }

    /// Full-text search over session titles and the Text/Reasoning parts of their messages
    /// (SQLite FTS5; see `search.rs` for tokenizing and when documents are indexed).
    ///
    /// `query` is what a person typed: words are ANDed, case and Latin diacritics are ignored,
    /// FTS5 operators have no special meaning, CJK text matches anywhere, and the last word
    /// matches as a prefix while it is being typed (no trailing whitespace). Returns at most
    /// `limit` (capped at 200) hits, one per session (its best-matching document), ranked by
    /// relevance (bm25, title matches weighted highest) and then by the session's `updated_at`,
    /// newest first. A query with nothing searchable in it returns no hits. Snippets are plain
    /// text with highlight ranges in chars.
    pub async fn search_sessions(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let query = query.to_owned();
        self.read(move |c| search::search(c, &query, limit)).await
    }

    /// Spend and outcomes of the messages created at or after `since_ms` (milliseconds since
    /// the Unix epoch), computed from the message headers; see [`UsageSummary`] for the rules.
    pub async fn usage_summary(&self, since_ms: i64) -> Result<UsageSummary> {
        self.read(move |c| usage::usage_summary(c, since_ms)).await
    }

    /// Waits until every write queued so far is committed. While another process holds the
    /// database's write lock this keeps waiting (see the crate docs).
    pub async fn flush(&self) -> Result<()> {
        self.submit(Op::Flush).await
    }

    /// The blob/attachment store backed by this database.
    pub fn blobs(&self) -> Arc<dyn BlobStore> {
        Arc::new(blobs::Blobs { store: self.clone() })
    }

    pub async fn attachment(&self, id: &AttachmentId) -> Result<Option<AttachmentMeta>> {
        let id = id.0.clone();
        self.read(move |c| reader::attachment(c, &id)).await
    }

    /// Records (or replaces) attachment metadata whose bytes are already in the blob store.
    /// [`BlobStore::create_attachment`] does this for you.
    pub async fn insert_attachment(
        &self,
        session_id: Option<&SessionId>,
        meta: &AttachmentMeta,
    ) -> Result<()> {
        let op = Op::InsertAttachment {
            id: meta.id.0.clone(),
            session_id: session_id.map(|s| s.0.clone()),
            sha256: meta.sha256.clone(),
            created_at: codado_core::now_ms(),
            data: serde_json::to_string(meta)?,
        };
        self.submit(op).await
    }

    /// Where the blob with this sha256 lives (whether or not it exists yet); `None` when the
    /// string is not a sha256 hex digest. Lets HTTP handlers stream big blobs from disk; reading
    /// the file this way bypasses the digest check of `BlobStore::get`, so call
    /// [`Store::verify_blob`] first.
    pub fn blob_path(&self, sha256: &str) -> Option<PathBuf> {
        let sha = blobs::normalize_sha(sha256).ok()?;
        Some(blobs::blob_path(&self.inner.blobs_dir, &sha))
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    pub(crate) fn blobs_dir(&self) -> &Path {
        &self.inner.blobs_dir
    }

    pub(crate) fn pins(&self) -> Arc<blobs::BlobPins> {
        self.inner.pins.clone()
    }

    /// Deletes the blob files that no attachment row, part or session refers to and that are at
    /// least an hour old (a younger one may belong to a write whose reference is not recorded
    /// yet; see [`Store::collect_blobs_older_than`]). [`Store::delete_session`] already removes
    /// the blobs of the session it deletes; this catches what it could not: leftovers of builds
    /// that did not collect blobs, outputs whose session was deleted while the tool was still
    /// running, files a delete could not remove.
    ///
    /// Runs on the writer thread, in order with all other writes, so nothing is written while it
    /// looks for references. It reads every part, so it takes time in proportion to the size of
    /// the database (about 100 ms per 45 MiB): meant for startup and an occasional timer, not for
    /// every write. [`Store::open`] already queues one unless a sweep ran within the last day, so
    /// a daemon that stays up for days calls this on a timer.
    pub async fn collect_blobs(&self) -> Result<BlobGcReport> {
        self.collect_blobs_older_than(gc::ORPHAN_MIN_AGE).await
    }

    /// [`Store::collect_blobs`] with a different minimum age. Blobs written by this process are
    /// protected until their reference is recorded whatever the age; the age is what protects
    /// writes of *another* process on the same data directory, so keep it above the time such a
    /// write takes.
    pub async fn collect_blobs_older_than(&self, min_age: Duration) -> Result<BlobGcReport> {
        let report = Arc::new(Mutex::new(BlobGcReport::default()));
        self.submit(Op::CollectBlobs { min_age, report: report.clone(), only_if_due: false }).await?;
        let report = *report.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(report)
    }

    /// Truncates the WAL, rewrites the database file without its free pages (`VACUUM`) and
    /// truncates again, so nothing deleted earlier is left in `codado.db` or `codado.db-wal`.
    /// With `secure_delete` already zeroing what is deleted now, this matters for data deleted by
    /// builds that did not have it, and it shrinks the file. It blocks every write while it runs
    /// and builds the new database in memory, so it is an explicit "delete and scrub" action,
    /// not something to run after every delete. A database over 2 GiB is truncated but not
    /// vacuumed. Fails when a reader keeps the WAL busy for several seconds.
    pub async fn scrub(&self) -> Result<()> {
        self.submit(Op::Scrub).await
    }

    /// Checks that the blob with this sha256 is on disk and still hashes to its name, reading
    /// it in chunks. `NotFound` when missing, an [`StoreError::Io`] of kind `InvalidData` when
    /// damaged. HTTP handlers that stream a blob from [`Store::blob_path`] call this first so a
    /// damaged file is never served as the content its digest names.
    pub async fn verify_blob(&self, sha256: &str) -> Result<()> {
        let sha = blobs::normalize_sha(sha256)?;
        let path = blobs::blob_path(&self.inner.blobs_dir, &sha);
        tokio::task::spawn_blocking(move || blobs::verify_file(&path, &sha)).await.map_err(join_err)??;
        Ok(())
    }

    pub fn stats(&self) -> StoreStats {
        let s = &self.inner.stats;
        StoreStats {
            batches: s.batches.load(Ordering::Relaxed),
            writes: s.ops.load(Ordering::Relaxed),
            coalesced: s.coalesced.load(Ordering::Relaxed),
            failed: s.failed.load(Ordering::Relaxed),
        }
    }

    fn send(&self, op: Op, reply: Option<oneshot::Sender<writer::WriteResult>>) -> Result<()> {
        let tx = self.inner.tx.as_ref().ok_or(StoreError::Closed)?;
        tx.send(Cmd { op, reply }).map_err(|_| StoreError::Closed)
    }

    async fn submit(&self, op: Op) -> Result<()> {
        let (reply, done) = oneshot::channel();
        self.send(op, Some(reply))?;
        match done.await {
            Ok(result) => result.map_err(StoreError::from),
            Err(_) => Err(StoreError::Closed),
        }
    }

    async fn read<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static,
    {
        let pool = self.inner.readers.clone();
        tokio::task::spawn_blocking(move || pool.with(f)).await.map_err(join_err)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync_clone<T: Send + Sync + Clone + 'static>() {}
    fn assert_send<T: Send>(_: &T) {}

    #[test]
    fn handle_and_futures_are_thread_safe() {
        assert_send_sync_clone::<Store>();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = rt.block_on(Store::open(dir.path())).unwrap();
        let sid = SessionId::new();
        let mid = MessageId::new();
        let part = Part::Text { text: String::new() };
        assert_send(&store.list_sessions());
        assert_send(&store.get_session(&sid));
        assert_send(&store.load_messages(&sid));
        assert_send(&store.upsert_part(&mid, 0, &part));
        assert_send(&store.flush());
        assert_send(&store.delete_session(&sid));
        drop(store);
    }

    #[test]
    fn store_errors_map_to_io_kinds() {
        let e: io::Error = StoreError::NotFound("x".into()).into();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        let e: io::Error = StoreError::Closed.into();
        assert_eq!(e.kind(), io::ErrorKind::Other);
        let e: io::Error = StoreError::Io(io::Error::from(io::ErrorKind::PermissionDenied)).into();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    }
}
