//! Housekeeping for a daemon that stays up for days.
//!
//! `Store::open` already sweeps orphaned blobs once a day when the daemon starts; a daemon that is
//! never restarted would never sweep again, and saved shell output would pile up. This task does
//! both on a timer. Nothing here deletes data a session still refers to: the blob sweep only
//! removes blob files nothing references and that are at least an hour old, and saved shell
//! output is only removed once it is older than [`SAVED_OUTPUT_MAX_AGE`] (or with its session).
//! The file history kept for "Rewind files" goes once it is older than `[checkpoints] keep_days`
//! (docs/CHECKPOINTS_PLAN.md).

use codado_store::Store;
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

/// How often the housekeeping runs while the daemon is up.
pub(crate) const SWEEP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Saved shell output (the full text of a truncated command) older than this is deleted even while
/// its session exists; it is a convenience copy of text the model already saw in part.
pub(crate) const SAVED_OUTPUT_MAX_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// Drops the file history older than `max_age` (none: kept as long as its session).
pub(crate) async fn prune_file_history(store: &Store, max_age: Option<Duration>) {
    let Some(max_age) = max_age else { return };
    let before = codado_core::now_ms().saturating_sub(i64::try_from(max_age.as_millis()).unwrap_or(i64::MAX));
    match store.prune_file_changes(before).await {
        Ok(0) => {}
        Ok(removed) => tracing::info!(removed, "dropped old file history"),
        Err(e) => tracing::warn!("cannot drop old file history: {e}"),
    }
}

/// How long `[checkpoints] keep_days` keeps the file history (none: 0, kept with the session).
pub(crate) fn file_history_age(config: &codado_core::config::Config) -> Option<Duration> {
    let days = config.checkpoints.keep_days;
    (days > 0).then(|| Duration::from_secs(days.saturating_mul(24 * 60 * 60)))
}

/// Runs one round: drops old file history, collects orphaned blobs (those included) and removes
/// stale saved shell output.
pub(crate) async fn sweep_once(store: &Store, outputs_root: PathBuf, file_history: Option<Duration>) {
    prune_file_history(store, file_history).await;
    match store.collect_blobs().await {
        Ok(r) if r.removed > 0 || r.failed > 0 => {
            tracing::info!(removed = r.removed, bytes_freed = r.bytes_freed, failed = r.failed, "swept orphaned blobs");
        }
        Ok(r) => tracing::debug!(scanned = r.scanned, referenced = r.referenced, "no orphaned blobs"),
        Err(e) => tracing::warn!("orphaned blob sweep failed: {e}"),
    }
    let removed = tokio::task::spawn_blocking(move || {
        codado_tools::privdir::sweep_saved_outputs(&outputs_root, SAVED_OUTPUT_MAX_AGE)
    })
    .await
    .unwrap_or(0);
    if removed > 0 {
        tracing::info!(removed, "removed old saved shell output");
    }
}

/// The housekeeping loop: a round every `every` until `stop` fires. The first round is `every`
/// after the start (startup has its own sweep inside `Store::open`); the file history is pruned at
/// the start too. `file_history` reads `keep_days` from the configuration in effect.
pub(crate) async fn run(
    store: Store,
    outputs_root: PathBuf,
    every: Duration,
    stop: CancellationToken,
    file_history: impl Fn() -> Option<Duration> + Send + 'static,
) {
    prune_file_history(&store, file_history()).await;
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = ticker.tick() => sweep_once(&store, outputs_root.clone(), file_history()).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    /// A file named like a blob that nothing refers to, last written two hours ago.
    fn old_orphan(store: &Store, name_digit: char) -> PathBuf {
        let sha: String = std::iter::repeat_n(name_digit, 64).collect();
        let path = store.blob_path(&sha).expect("a digest");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"orphan").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(2 * 60 * 60)).unwrap();
        path
    }

    #[tokio::test]
    async fn the_loop_collects_orphaned_blobs_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let orphan = old_orphan(&store, 'a');
        let stop = CancellationToken::new();
        let task = tokio::spawn(run(store.clone(), dir.path().join("outputs"), Duration::from_millis(50), stop.clone(), || None));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while orphan.exists() {
            assert!(tokio::time::Instant::now() < deadline, "the orphaned blob was never collected");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("the loop stops").unwrap();
    }

    #[tokio::test]
    async fn a_round_removes_old_saved_output_and_keeps_new() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let root = dir.path().join("outputs");
        let session = root.join("ses_old");
        std::fs::create_dir_all(&session).unwrap();
        let stale = session.join("job1.log");
        let fresh = session.join("job2.log");
        std::fs::write(&stale, b"old").unwrap();
        std::fs::write(&fresh, b"new").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&stale).unwrap();
        file.set_modified(SystemTime::now() - SAVED_OUTPUT_MAX_AGE - Duration::from_secs(60)).unwrap();
        drop(file);
        let empty = root.join("ses_empty");
        std::fs::create_dir_all(&empty).unwrap();
        sweep_once(&store, root.clone(), None).await;
        assert!(!stale.exists() && fresh.exists());
        assert!(session.exists(), "a session directory that still holds a file stays");
        assert!(!empty.exists(), "an empty session directory goes");
    }
}
