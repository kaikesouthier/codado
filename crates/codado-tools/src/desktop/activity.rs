//! What the `desktop` tool did lately (Settings › Desktop control › Recent activity, the
//! `desktop_activity` command): the latest calls, newest first, kept in memory since the daemon
//! started. Nothing here is written to disk.

use codado_core::SessionId;
use codado_core::protocol::{DesktopActivityEntry, DesktopActivityResult};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

/// The most calls kept.
pub const KEEP: usize = 100;

static LOG: Mutex<VecDeque<DesktopActivityEntry>> = Mutex::new(VecDeque::new());

/// How a call ended ([`DesktopActivityEntry::outcome`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Refused: by a permission (a rule, the user, read-only mode) or a block (an off-limits app,
    /// desktop control off or paused, whole-screen control off).
    Refused,
    /// Stopped by the stop hotkey or the Stop button.
    Stopped,
    /// The user moved the mouse or typed while it acted.
    TakenOver,
    Error,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Done => "done",
            Outcome::Refused => "refused",
            Outcome::Stopped => "stopped",
            Outcome::TakenOver => "taken_over",
            Outcome::Error => "error",
        }
    }
}

/// Records one call (once a call ends, whatever its outcome).
pub fn record(entry: DesktopActivityEntry) {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push_front(entry);
    log.truncate(KEEP);
}

/// The latest calls, newest first.
pub fn recent() -> DesktopActivityResult {
    let log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    DesktopActivityResult { entries: log.iter().cloned().collect() }
}

/// A call being made: recorded by [`Pending::finish`], or as stopped if it is dropped unfinished
/// (the turn was stopped and its tool task went away mid-call).
pub(crate) struct Pending {
    entry: Option<DesktopActivityEntry>,
    started: Instant,
}

impl Pending {
    pub fn start(session_id: &SessionId, app: Option<String>) -> Self {
        let entry = DesktopActivityEntry { session_id: session_id.clone(), app, at: codado_core::now_ms(), ..DesktopActivityEntry::default() };
        Self { entry: Some(entry), started: Instant::now() }
    }

    pub fn finish(mut self, actions: u32, outcome: Outcome) {
        self.end(actions, outcome);
    }

    fn end(&mut self, actions: u32, outcome: Outcome) {
        if let Some(mut e) = self.entry.take() {
            e.duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            e.actions = actions;
            e.outcome = outcome.as_str().to_owned();
            record(e);
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.end(0, Outcome::Stopped);
    }
}

/// This session's latest entry (tests).
#[cfg(test)]
pub(crate) fn latest_of(session_id: &SessionId) -> Option<DesktopActivityEntry> {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|e| e.session_id == *session_id).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_and_capped() {
        for i in 0..(KEEP as i64 + 5) {
            record(DesktopActivityEntry { at: i, outcome: "done".into(), ..Default::default() });
        }
        let r = recent();
        assert!(r.entries.len() <= KEEP);
        // Other tests may record too; ours are in order, newest first.
        let ats: Vec<i64> = r.entries.iter().map(|e| e.at).filter(|&a| a >= 5).collect();
        assert!(ats.windows(2).all(|w| w[0] > w[1]), "{ats:?}");
    }

    #[test]
    fn a_call_is_recorded_once_and_a_dropped_one_as_stopped() {
        let id = SessionId::new();
        let p = Pending::start(&id, Some("notepad".into()));
        p.finish(3, Outcome::TakenOver);
        let e = latest_of(&id).unwrap();
        assert_eq!((e.app.as_deref(), e.actions, e.outcome.as_str()), (Some("notepad"), 3, "taken_over"));
        assert!(e.at > 0);
        let other = SessionId::new();
        drop(Pending::start(&other, None));
        let e = latest_of(&other).unwrap();
        assert_eq!((e.app, e.actions, e.outcome.as_str()), (None, 0, "stopped"));
        assert_eq!(recent().entries.iter().filter(|e| e.session_id == id || e.session_id == other).count(), 2, "once each");
    }
}
