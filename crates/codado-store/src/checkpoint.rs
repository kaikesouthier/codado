//! Background WAL checkpointing. SQLite's automatic checkpoint runs inside the COMMIT that
//! crosses the threshold, so the writer thread (and every caller waiting on that batch) would
//! stall on page copying plus an fsync of the database file: ~65 ms every ~4 MB written in our
//! measurements on Windows. Instead a separate connection runs PASSIVE checkpoints, which never
//! block the writer, whenever ~4 MiB were written or at most once per second while commits keep
//! arriving. The writer keeps a high automatic threshold only as a backstop.

use crate::schema::open_checkpointer;
use rusqlite::Connection;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(1);
/// Roughly SQLite's default auto-checkpoint cadence (1000 pages of 4 KiB).
const VOLUME: u64 = 4 << 20;

pub(crate) struct Checkpointer {
    notify: Option<SyncSender<()>>,
    pending: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl Checkpointer {
    pub(crate) fn spawn(db_path: &Path) -> crate::Result<Self> {
        let conn = open_checkpointer(db_path)?;
        let (notify, rx) = sync_channel(1);
        let pending = Arc::new(AtomicU64::new(0));
        let shared = pending.clone();
        let handle = std::thread::Builder::new()
            .name("codado-store-checkpoint".into())
            .spawn(move || run(&conn, &rx, &shared))
            .map_err(|e| {
                crate::StoreError::Io(std::io::Error::new(
                    e.kind(),
                    format!("spawn store checkpoint thread: {e}"),
                ))
            })?;
        Ok(Self { notify: Some(notify), pending, handle: Some(handle) })
    }

    /// Called after each commit with an estimate of the bytes it appended to the WAL; never
    /// blocks.
    pub(crate) fn committed(&self, wal_bytes: u64) {
        self.pending.fetch_add(wal_bytes, Ordering::Relaxed);
        // Full means a wake-up is already pending, which covers this commit too.
        if let Some(tx) = &self.notify {
            let _ = tx.try_send(());
        }
    }
}

impl Drop for Checkpointer {
    fn drop(&mut self) {
        drop(self.notify.take());
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
        {
            tracing::error!("store checkpoint thread panicked");
        }
    }
}

fn run(conn: &Connection, rx: &Receiver<()>, pending: &AtomicU64) {
    let mut last: Option<Instant> = None;
    while rx.recv().is_ok() {
        if let Some(last) = last {
            let deadline = last + INTERVAL;
            while pending.load(Ordering::Relaxed) < VOLUME {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                match rx.recv_timeout(deadline - now) {
                    Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                    // Shutting down: the writer's close performs the final checkpoint.
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }
        while rx.try_recv().is_ok() {}
        pending.store(0, Ordering::Relaxed);
        match conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
            Ok((r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        }) {
            Ok((wal_frames, checkpointed)) => {
                tracing::trace!(wal_frames, checkpointed, "wal checkpoint");
            }
            Err(e) => tracing::warn!(error = %e, "wal checkpoint failed"),
        }
        last = Some(Instant::now());
    }
}
