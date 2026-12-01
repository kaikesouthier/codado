//! A record of the background jobs a daemon started, so the next daemon can stop the ones a crash
//! left behind (Unix only: on Windows every job lives in a Job Object that dies with the daemon).
//!
//! A job is recorded when it starts and removed when it ends. When a daemon starts and holds the
//! single-instance lock, no earlier daemon is alive, so every job still in the journal is a leftover:
//! [`reap_leftovers`] kills its process group. A process group id can be recycled once the group is
//! gone, so a group is only killed when it is still the one that was recorded: its leader started at
//! the recorded time, or the leader is gone while the group still has members (the kernel does not
//! hand out an id that a live group uses). Process start times come from `/proc`, so reaping is
//! available on Linux only; elsewhere the journal is kept up to date but leftovers are left alone
//! rather than risk killing an unrelated process.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub job_id: String,
    /// Process group of the job (its leader's pid).
    pub pgid: u32,
    /// Start time of the leader as the OS reports it (clock ticks since boot on Linux).
    pub leader_start: Option<String>,
    pub daemon_pid: u32,
}

/// The journal file; every change rewrites it whole (it holds a handful of entries).
pub struct JobJournal {
    path: PathBuf,
    lock: Mutex<()>,
}

impl JobJournal {
    pub fn new(path: PathBuf) -> Self {
        Self { path, lock: Mutex::new(()) }
    }

    fn read(&self) -> Vec<JournalEntry> {
        read_entries(&self.path)
    }

    fn write(&self, entries: &[JournalEntry]) {
        let text = match serde_json::to_vec_pretty(entries) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("cannot encode the job journal: {e}");
                return;
            }
        };
        if let Err(e) = crate::privdir::write_private(&self.path, &text) {
            tracing::warn!("cannot write {}: {e}", self.path.display());
        }
    }

    /// Records a job that just started.
    pub(crate) fn record(&self, job_id: &str, pgid: u32) {
        if pgid == 0 {
            return;
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.read();
        entries.retain(|e| e.job_id != job_id);
        entries.push(JournalEntry {
            job_id: job_id.to_owned(),
            pgid,
            leader_start: process_start_time(pgid),
            daemon_pid: std::process::id(),
        });
        self.write(&entries);
    }

    /// Forgets a job that ended.
    pub(crate) fn remove(&self, job_id: &str) {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.read();
        let before = entries.len();
        entries.retain(|e| e.job_id != job_id);
        if entries.len() != before {
            self.write(&entries);
        }
    }
}

fn read_entries(path: &Path) -> Vec<JournalEntry> {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// What the OS says about a process, for deciding whether a recorded group is still ours to kill.
pub trait ProcessProbe {
    /// Start time of process `pid`; `None` when it does not exist or the time is unavailable.
    fn start_time(&self, pid: u32) -> Option<String>;
    /// Whether the process group `pgid` has any member.
    fn group_alive(&self, pgid: u32) -> bool;
}

/// What to do with one journal entry.
#[derive(Debug, PartialEq, Eq)]
pub enum Reap {
    /// Kill this process group.
    Kill,
    /// Leave it alone (gone already, or the id now belongs to something else).
    Skip,
}

/// Decides, from what was recorded and what the OS says now, whether `entry` is still the group
/// that was started.
pub fn decide(entry: &JournalEntry, probe: &dyn ProcessProbe) -> Reap {
    if entry.pgid <= 1 || entry.daemon_pid == std::process::id() {
        return Reap::Skip;
    }
    match (probe.start_time(entry.pgid), &entry.leader_start) {
        // The leader is alive: it is ours only if it started when we recorded it.
        (Some(now), Some(then)) => {
            if now == *then { Reap::Kill } else { Reap::Skip }
        }
        // A live leader whose start time was never recorded (or cannot be compared): not provable.
        (Some(_), None) => Reap::Skip,
        // The leader is gone. A group that still has members cannot have had its id reused.
        (None, _) => {
            if probe.group_alive(entry.pgid) { Reap::Kill } else { Reap::Skip }
        }
    }
}

/// Kills the process groups of jobs a previous daemon left running and empties the journal.
/// Returns how many groups were killed.
pub fn reap_leftovers(path: &Path) -> usize {
    let entries = read_entries(path);
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut killed = 0;
    #[cfg(target_os = "linux")]
    {
        let probe = SystemProbe;
        for entry in &entries {
            if decide(entry, &probe) == Reap::Kill {
                tracing::warn!(job = %entry.job_id, pgid = entry.pgid, "stopping a background job left behind by a previous daemon");
                // SAFETY: plain signal to a process group id that was just verified.
                unsafe {
                    libc::killpg(entry.pgid as libc::pid_t, libc::SIGKILL);
                }
                killed += 1;
            }
        }
    }
    if !entries.is_empty() {
        let _ = crate::privdir::write_private(path, b"[]");
    }
    killed
}

#[cfg(target_os = "linux")]
struct SystemProbe;

#[cfg(target_os = "linux")]
impl ProcessProbe for SystemProbe {
    fn start_time(&self, pid: u32) -> Option<String> {
        process_start_time(pid)
    }

    fn group_alive(&self, pgid: u32) -> bool {
        // SAFETY: signal 0 only checks that the group exists.
        unsafe { libc::killpg(pgid as libc::pid_t, 0) == 0 }
    }
}

/// Start time of `pid` in clock ticks since boot (field 22 of `/proc/<pid>/stat`).
#[cfg(target_os = "linux")]
fn process_start_time(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_start_time(&stat)
}

#[cfg(not(target_os = "linux"))]
fn process_start_time(_pid: u32) -> Option<String> {
    None
}

/// Field 22 of a `/proc/<pid>/stat` line. The command name (field 2) may contain spaces and
/// parentheses, so fields are counted after the last `)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_start_time(stat: &str) -> Option<String> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // `rest` starts at field 3 (the state), so field 22 is the 20th word.
    rest.split_whitespace().nth(19).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        start: Option<String>,
        group: bool,
    }

    impl ProcessProbe for Fake {
        fn start_time(&self, _pid: u32) -> Option<String> {
            self.start.clone()
        }
        fn group_alive(&self, _pgid: u32) -> bool {
            self.group
        }
    }

    fn entry(start: Option<&str>) -> JournalEntry {
        JournalEntry { job_id: "job_1".into(), pgid: 4242, leader_start: start.map(str::to_owned), daemon_pid: std::process::id() + 1 }
    }

    #[test]
    fn a_group_is_killed_only_while_it_is_the_one_that_was_recorded() {
        let probe = |start: Option<&str>, group| Fake { start: start.map(str::to_owned), group };
        // The leader still runs and started when recorded: ours.
        assert_eq!(decide(&entry(Some("100")), &probe(Some("100"), true)), Reap::Kill);
        // The id now belongs to a process that started later: leave it alone.
        assert_eq!(decide(&entry(Some("100")), &probe(Some("999"), true)), Reap::Skip);
        // A live leader whose start time was never recorded cannot be proven ours.
        assert_eq!(decide(&entry(None), &probe(Some("100"), true)), Reap::Skip);
        // The leader is gone: kill only while orphaned members remain.
        assert_eq!(decide(&entry(Some("100")), &probe(None, true)), Reap::Kill);
        assert_eq!(decide(&entry(Some("100")), &probe(None, false)), Reap::Skip);
        // Never the init process, never an entry of the running daemon itself.
        let mut e = entry(Some("1"));
        e.pgid = 1;
        assert_eq!(decide(&e, &probe(Some("1"), true)), Reap::Skip);
        let mut e = entry(Some("100"));
        e.daemon_pid = std::process::id();
        assert_eq!(decide(&e, &probe(Some("100"), true)), Reap::Skip);
    }

    #[test]
    fn proc_stat_start_time_is_field_22() {
        let line = "1234 (my (odd) prog) S 1 1234 1234 0 -1 4194560 100 0 0 0 5 6 0 0 20 0 1 0 987654 1000000 200 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0";
        assert_eq!(parse_start_time(line).as_deref(), Some("987654"));
        assert_eq!(parse_start_time("garbage"), None);
    }

    #[test]
    fn journal_records_and_forgets_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.json");
        let journal = JobJournal::new(path.clone());
        journal.record("job_a", 4000);
        journal.record("job_b", 4001);
        journal.record("job_a", 4002);
        let entries = read_entries(&path);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.job_id == "job_a" && e.pgid == 4002));
        journal.remove("job_a");
        assert_eq!(read_entries(&path).len(), 1);
        journal.record("job_zero", 0);
        assert_eq!(read_entries(&path).len(), 1, "a job without a process group is not recorded");
        // Reaping empties the journal (and kills nothing here: the recorded daemon is "alive").
        assert_eq!(reap_leftovers(&path), 0);
        assert!(read_entries(&path).is_empty());
    }
}
