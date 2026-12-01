//! Background jobs on the wire: `list_jobs`, `job_started`, `job_exited`.
//!
//! The job registry (codado-tools) only reports exits, so a start is announced when the `shell`
//! call that started the job finishes (its result names the job), or, for a job that ended before
//! that, right before its exit. Each job is announced as started exactly once, and always before
//! its exit.

use crate::hub::HubInner;
use codado_core::protocol::{Event, Job, JobStatus};
use codado_core::{JobId, SessionId};
use codado_tools::JobInfo;

pub(crate) fn wire_job(info: &JobInfo) -> Job {
    Job {
        job_id: info.id.clone(),
        session_id: info.session_id.clone(),
        command: info.command.clone(),
        pid: (info.pid != 0).then_some(info.pid),
        started_at: info.started_at,
        status: if info.exit.is_some() { JobStatus::Exited } else { JobStatus::Running },
        exit_code: info.exit.as_ref().and_then(|e| e.code),
        ended_at: info.exit.as_ref().map(|e| e.ended_at),
    }
}

/// The job as it was when it started (for a start announced after the job already ended).
fn as_started(mut job: Job) -> Job {
    job.status = JobStatus::Running;
    job.exit_code = None;
    job.ended_at = None;
    job
}

/// What was announced about each job: `false` = started, `true` = exited too.
pub(crate) type Announced = std::sync::Mutex<std::collections::HashMap<JobId, bool>>;

impl HubInner {
    /// Announces `job_started` for a job the first time this is called for it (never after its
    /// exit was announced).
    pub(crate) fn announce_job_started(&self, id: &JobId) {
        let Some(info) = self.jobs.info(id) else { return };
        let mut announced = self.announced_jobs.lock().unwrap_or_else(|e| e.into_inner());
        if announced.contains_key(id) {
            return;
        }
        announced.insert(id.clone(), false);
        // Emitted under the lock, so an exit cannot be announced in between.
        self.bus.emit(Event::JobStarted { job: as_started(wire_job(&info)) });
    }

    /// Announces `job_exited` (after `job_started`, if that was never sent).
    pub(crate) fn announce_job_exited(&self, id: &JobId, session: &SessionId, exit: &codado_tools::JobExit) {
        let mut job = match self.jobs.info(id) {
            Some(info) => wire_job(&info),
            None => Job {
                job_id: id.clone(),
                session_id: session.clone(),
                command: String::new(),
                pid: None,
                started_at: 0,
                status: JobStatus::Exited,
                exit_code: exit.code,
                ended_at: Some(exit.ended_at),
            },
        };
        let mut announced = self.announced_jobs.lock().unwrap_or_else(|e| e.into_inner());
        match announced.get(id) {
            Some(true) => return,
            Some(false) => {}
            None => {
                self.bus.emit(Event::JobStarted { job: as_started(job.clone()) });
            }
        }
        // Forget jobs the registry no longer keeps (it prunes old exited ones).
        announced.retain(|j, exited| !*exited || self.jobs.info(j).is_some());
        announced.insert(id.clone(), true);
        job.status = JobStatus::Exited;
        job.exit_code = exit.code;
        job.ended_at = Some(exit.ended_at);
        self.bus.emit(Event::JobExited { job });
    }

    /// Background shell jobs of one session, or of every session, oldest first. (Agents are not
    /// jobs: they are sessions of their own, listed with `list_sessions`.)
    pub(crate) fn wire_jobs(&self, sessions: &[SessionId]) -> Vec<Job> {
        let mut jobs: Vec<Job> = sessions.iter().flat_map(|s| self.jobs.jobs(s)).map(|i| wire_job(&i)).collect();
        jobs.sort_by(|a, b| a.started_at.cmp(&b.started_at).then_with(|| a.job_id.cmp(&b.job_id)));
        jobs
    }
}
