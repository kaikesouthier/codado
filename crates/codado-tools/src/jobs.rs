//! Background shell jobs (`shell { background: true }`) and the `job_output` / `job_kill` tools.

use crate::args::{normalize_args, parse_args};
use crate::process::{Ended, Running};
use crate::text::truncate_middle;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use codado_core::{JobId, SessionId, ToolOutput, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

/// Output kept per job; older output is dropped (and reported as dropped).
const RING_BYTES: usize = 2 * 1024 * 1024;
/// Exited jobs kept per session for `job_output`; older ones are forgotten.
const KEEP_EXITED_PER_SESSION: usize = 20;
/// How long `job_kill` / `kill_*` wait for a killed job to be reaped.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// How a background job ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobExit {
    /// Process exit code; `None` when killed or ended by a signal.
    pub code: Option<i32>,
    /// Stopped by `job_kill`, session deletion or daemon shutdown.
    pub killed: bool,
    pub ended_at: i64,
    /// The computer's memory ended it: why, for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over_memory: Option<String>,
}

/// Snapshot of a background job, for UIs and the daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: JobId,
    pub session_id: SessionId,
    pub command: String,
    /// 0 while it waits for memory to start with.
    pub pid: u32,
    pub shell: String,
    pub started_at: i64,
    pub exit: Option<JobExit>,
}

/// Emitted when a background job ends (the daemon may tell the model).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum JobEvent {
    Exited { job_id: JobId, session_id: SessionId, exit: JobExit },
}

struct Ring {
    buf: String,
    /// Absolute byte offset (in the job's whole output) of `buf[0]`.
    start: u64,
}

impl Ring {
    fn end(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    fn push(&mut self, s: &str) {
        self.buf.push_str(s);
        if self.buf.len() > RING_BYTES * 2 {
            let mut cut = self.buf.len() - RING_BYTES;
            while !self.buf.is_char_boundary(cut) {
                cut += 1;
            }
            self.buf.drain(..cut);
            self.start += cut as u64;
        }
    }
}

struct JobState {
    ring: Ring,
    /// Absolute offset up to which output was returned to the model.
    cursor: u64,
    exit: Option<JobExit>,
    /// 0 while its command waits for memory (`start_later`).
    pid: u32,
}

struct Job {
    info: JobInfo,
    kill: CancellationToken,
    state: Mutex<JobState>,
    exited: watch::Sender<bool>,
}

impl Job {
    fn lock(&self) -> std::sync::MutexGuard<'_, JobState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn snapshot(&self) -> JobInfo {
        let mut info = self.info.clone();
        let st = self.lock();
        (info.exit, info.pid) = (st.exit.clone(), st.pid);
        info
    }

    fn end(&self, exit: JobExit, events: &broadcast::Sender<JobEvent>) {
        self.lock().exit = Some(exit.clone());
        self.exited.send_replace(true);
        let _ = events.send(JobEvent::Exited { job_id: self.info.id.clone(), session_id: self.info.session_id.clone(), exit });
    }

    async fn wait_exit(&self, timeout: Duration) -> bool {
        let mut rx = self.exited.subscribe();
        tokio::time::timeout(timeout, rx.wait_for(|e| *e)).await.is_ok_and(|r| r.is_ok())
    }

    /// Resolves once there is output `take_new` has not given.
    async fn wait_output(&self) {
        loop {
            {
                let st = self.lock();
                if st.ring.end() > st.cursor {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// New output since the last call, and whether some was dropped from the ring meanwhile.
    fn take_new(&self) -> (String, u64) {
        let mut st = self.lock();
        let dropped = st.ring.start.saturating_sub(st.cursor);
        let from = st.cursor.max(st.ring.start);
        let idx = (from - st.ring.start) as usize;
        let text = st.ring.buf.get(idx..).unwrap_or_default().to_owned();
        st.cursor = st.ring.end();
        (text, dropped)
    }
}

/// Background shell jobs (`shell { background: true }`), shared across sessions.
pub struct JobRegistry {
    jobs: Mutex<HashMap<JobId, Arc<Job>>>,
    events: broadcast::Sender<JobEvent>,
    /// Where started jobs are recorded, so a later daemon can stop the ones a crash left behind.
    journal: Option<Arc<crate::jobjournal::JobJournal>>,
}

impl Default for JobRegistry {
    fn default() -> Self {
        Self { jobs: Mutex::new(HashMap::new()), events: broadcast::channel(256).0, journal: None }
    }
}

impl JobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry that records every job it starts in the journal file at `path` (see
    /// [`crate::jobjournal`]).
    pub fn with_journal(path: std::path::PathBuf) -> Self {
        Self {
            jobs: Mutex::new(HashMap::new()),
            events: broadcast::channel(256).0,
            journal: Some(Arc::new(crate::jobjournal::JobJournal::new(path))),
        }
    }

    /// Details of the session's jobs that are still running, oldest first.
    pub fn running(&self, session: &SessionId) -> Vec<JobInfo> {
        self.jobs(session).into_iter().filter(|j| j.exit.is_none()).collect()
    }

    /// Stops the session's running jobs (for example when it is switched to read-only mode) and
    /// returns what it stopped. The jobs stay registered, so `job_output` still shows their final
    /// output.
    pub async fn kill_running(&self, session: &SessionId) -> Vec<JobInfo> {
        let jobs: Vec<Arc<Job>> = self
            .lock()
            .values()
            .filter(|j| &j.info.session_id == session && !*j.exited.borrow())
            .cloned()
            .collect();
        let infos: Vec<JobInfo> = jobs.iter().map(|j| j.snapshot()).collect();
        kill_and_wait(jobs).await;
        infos
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<JobId, Arc<Job>>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Kills every job owned by `session` (session deleted / daemon shutdown).
    pub async fn kill_session_jobs(&self, session: &SessionId) {
        let jobs: Vec<Arc<Job>> = {
            let mut map = self.lock();
            let ids: Vec<JobId> =
                map.iter().filter(|(_, j)| &j.info.session_id == session).map(|(id, _)| id.clone()).collect();
            ids.iter().filter_map(|id| map.remove(id)).collect()
        };
        kill_and_wait(jobs).await;
    }

    pub async fn kill_all(&self) {
        let jobs: Vec<Arc<Job>> = self.lock().drain().map(|(_, j)| j).collect();
        kill_and_wait(jobs).await;
    }

    /// Stops one job, whatever session owns it (a user action from a trusted client; the
    /// `job_kill` tool checks ownership itself), killing its whole process tree, and waits up to
    /// 5 s for it to be reaped. Returns the job as it is afterwards (`exit` is still `None` when it
    /// has not exited yet), or `None` for an unknown job. A job that already ended is left as is.
    /// The job stays registered, so `job_output` still shows its final output.
    pub async fn kill(&self, id: &JobId) -> Option<JobInfo> {
        let job = self.lock().get(id).cloned()?;
        kill_one(&job).await;
        Some(job.snapshot())
    }

    pub fn list(&self, session: &SessionId) -> Vec<JobId> {
        let mut ids: Vec<JobId> =
            self.lock().values().filter(|j| &j.info.session_id == session).map(|j| j.info.id.clone()).collect();
        ids.sort();
        ids
    }

    /// Details of the session's jobs, oldest first.
    pub fn jobs(&self, session: &SessionId) -> Vec<JobInfo> {
        let mut jobs: Vec<JobInfo> =
            self.lock().values().filter(|j| &j.info.session_id == session).map(|j| j.snapshot()).collect();
        jobs.sort_by(|a, b| a.id.cmp(&b.id));
        jobs
    }

    pub fn info(&self, id: &JobId) -> Option<JobInfo> {
        self.lock().get(id).map(|j| j.snapshot())
    }

    /// Job exit notifications for every session.
    pub fn subscribe(&self) -> broadcast::Receiver<JobEvent> {
        self.events.subscribe()
    }

    /// Number of jobs still running (all sessions).
    pub fn running_count(&self) -> usize {
        self.lock().values().filter(|j| !*j.exited.borrow()).count()
    }

    /// Registers a spawned process and starts pumping its output in the background.
    pub(crate) fn start(self: &Arc<Self>, session: SessionId, command: String, shell: String, running: Running) -> JobId {
        self.adopt(session, command, shell, running, now_ms())
    }

    /// A job for a process that already runs: a shell call moved to the background
    /// (`ToolCtx::detach`). Its output from now on is the job's; `started_at` is when it started.
    pub(crate) fn adopt(
        self: &Arc<Self>,
        session: SessionId,
        command: String,
        shell: String,
        running: Running,
        started_at: i64,
    ) -> JobId {
        let pid = running.tree.pid();
        let job = self.register(session, command, shell, pid, started_at);
        let id = job.info.id.clone();
        if let Some(j) = &self.journal {
            j.record(id.as_str(), pid);
        }
        tokio::spawn(run_job(job, running, self.journal.clone(), self.events.clone()));
        id
    }

    /// A job whose command starts later: `start` waits for what it needs, then starts it. Killing the
    /// job before that drops `start`, and the command never runs.
    pub(crate) fn start_later(
        self: &Arc<Self>,
        session: SessionId,
        command: String,
        shell: String,
        start: impl Future<Output = Result<Running, String>> + Send + 'static,
    ) -> JobId {
        let job = self.register(session, command, shell, 0, now_ms());
        let id = job.info.id.clone();
        let (journal, events) = (self.journal.clone(), self.events.clone());
        tokio::spawn(async move {
            let started = tokio::select! {
                biased;
                () = job.kill.cancelled() => None,
                r = start => Some(r),
            };
            match started {
                Some(Ok(running)) => {
                    let pid = running.tree.pid();
                    job.lock().pid = pid;
                    if let Some(j) = &journal {
                        j.record(job.info.id.as_str(), pid);
                    }
                    run_job(job, running, journal, events).await;
                }
                failed => {
                    if let Some(Err(why)) = &failed {
                        job.lock().ring.push(why);
                    }
                    job.end(JobExit { code: None, killed: failed.is_none(), ended_at: now_ms(), over_memory: None }, &events);
                }
            }
        });
        id
    }

    fn register(&self, session: SessionId, command: String, shell: String, pid: u32, started_at: i64) -> Arc<Job> {
        let id = JobId::new();
        let (exited, _) = watch::channel(false);
        let job = Arc::new(Job {
            info: JobInfo {
                id: id.clone(),
                session_id: session.clone(),
                command,
                pid,
                shell,
                started_at,
                exit: None,
            },
            kill: CancellationToken::new(),
            state: Mutex::new(JobState { ring: Ring { buf: String::new(), start: 0 }, cursor: 0, exit: None, pid }),
            exited,
        });
        let mut map = self.lock();
        prune_exited(&mut map, &session);
        map.insert(id, job.clone());
        job
    }

    fn get_owned(&self, session: &SessionId, id: &str) -> Result<Arc<Job>, String> {
        let id = id.trim();
        let map = self.lock();
        match map.get(&JobId::from(id)) {
            Some(j) if &j.info.session_id == session => Ok(j.clone()),
            Some(_) => Err(format!("Error: job {id} belongs to another session.")),
            None => {
                let mut mine: Vec<&JobId> =
                    map.values().filter(|j| &j.info.session_id == session).map(|j| &j.info.id).collect();
                mine.sort();
                if mine.is_empty() {
                    Err(format!("Error: no background job {id}. This session has no background jobs (a restart of codado stops them and forgets them)."))
                } else {
                    let list: Vec<String> = mine.iter().map(|i| i.to_string()).collect();
                    Err(format!("Error: no background job {id}. This session's jobs: {}.", list.join(", ")))
                }
            }
        }
    }
}

/// Reads a job's output until its command ends.
async fn run_job(job: Arc<Job>, mut running: Running, journal: Option<Arc<crate::jobjournal::JobJournal>>, events: broadcast::Sender<JobEvent>) {
    let j = job.clone();
    let result = running
        .pump(None, &job.kill, move |chunk| {
            if !chunk.model.is_empty() {
                j.lock().ring.push(&chunk.model);
            }
        })
        .await;
    let exit = JobExit {
        code: if result.ended == Ended::Exited { result.status.and_then(|s| s.code()) } else { None },
        killed: result.ended != Ended::Exited,
        ended_at: now_ms(),
        over_memory: result.over_memory,
    };
    {
        let mut st = job.lock();
        if result.killed_leftovers && result.ended == Ended::Exited {
            st.ring.push("\n[background processes left running by the command were stopped]\n");
        }
        if let Some(why) = &exit.over_memory {
            st.ring.push(&format!("\n[{why}]\n"));
        }
    }
    if let Some(j) = &journal {
        j.remove(job.info.id.as_str());
    }
    job.end(exit, &events);
}

impl Drop for JobRegistry {
    fn drop(&mut self) {
        for job in self.lock().values() {
            job.kill.cancel();
        }
    }
}

fn prune_exited(map: &mut HashMap<JobId, Arc<Job>>, session: &SessionId) {
    let mut exited: Vec<JobId> = map
        .values()
        .filter(|j| &j.info.session_id == session && *j.exited.borrow())
        .map(|j| j.info.id.clone())
        .collect();
    if exited.len() >= KEEP_EXITED_PER_SESSION {
        exited.sort();
        let excess = exited.len() + 1 - KEEP_EXITED_PER_SESSION;
        for id in exited.into_iter().take(excess) {
            map.remove(&id);
        }
    }
}

/// Kills one job and waits for it to be reaped; true when it has exited.
async fn kill_one(job: &Job) -> bool {
    job.kill.cancel();
    job.wait_exit(KILL_WAIT).await
}

async fn kill_and_wait(jobs: Vec<Arc<Job>>) {
    for j in &jobs {
        j.kill.cancel();
    }
    futures::future::join_all(jobs.iter().map(|j| j.wait_exit(KILL_WAIT))).await;
}

fn elapsed(since_ms: i64, until_ms: i64) -> String {
    let s = (until_ms - since_ms).max(0) as f64 / 1000.0;
    if s < 120.0 { format!("{s:.1}s") } else { format!("{:.1}min", s / 60.0) }
}

fn status_line(info: &JobInfo) -> String {
    match &info.exit {
        None if info.pid == 0 => format!("Job {} waits for memory (for {}): other builds or tests are running. It starts by itself.", info.id, elapsed(info.started_at, now_ms())),
        None => format!("Job {} is still running (pid {}, for {}).", info.id, info.pid, elapsed(info.started_at, now_ms())),
        Some(e) if e.killed => format!("Job {} was killed after {}.", info.id, elapsed(info.started_at, e.ended_at)),
        Some(e) => match e.code {
            Some(code) => {
                format!("Job {} exited with code {code} after {}.", info.id, elapsed(info.started_at, e.ended_at))
            }
            None => format!("Job {} ended after {}.", info.id, elapsed(info.started_at, e.ended_at)),
        },
    }
}

fn render_new_output(text: &str, dropped: u64, cap: usize) -> (String, bool) {
    let mut out = String::new();
    if dropped > 0 {
        out.push_str(&format!("[... {dropped} bytes of older output were dropped ...]\n"));
    }
    if text.is_empty() {
        out.push_str("(no new output)");
        return (out, false);
    }
    let (body, truncated) = truncate_middle(text, cap, "");
    out.push_str(&body);
    (out, truncated)
}

/// Shared by the shell tool: output produced so far plus status, after an optional wait.
/// What a read waits for before it answers.
pub(crate) enum Wait {
    /// The job's end.
    End(Duration),
    /// Its end or output not read yet: a model asking "done yet?" in a loop pays for every answer.
    News(Duration),
}

pub(crate) async fn read_job_output(
    registry: &JobRegistry,
    session: &SessionId,
    id: &str,
    wait: Wait,
    cancel: &CancellationToken,
    cap: usize,
) -> Result<(String, JobInfo, bool), String> {
    let job = registry.get_owned(session, id)?;
    match wait {
        Wait::End(limit) if limit.is_zero() => {}
        Wait::End(limit) => tokio::select! {
            _ = job.wait_exit(limit) => {}
            _ = cancel.cancelled() => {}
        },
        Wait::News(limit) => tokio::select! {
            _ = job.wait_exit(limit) => {}
            _ = job.wait_output() => {}
            _ = cancel.cancelled() => {}
        },
    }
    let (text, dropped) = job.take_new();
    let info = job.snapshot();
    let (body, truncated) = render_new_output(&text, dropped, cap);
    Ok((format!("{}\n{body}", status_line(&info)), info, truncated))
}

pub struct JobOutputTool;

const NEWS_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);

#[derive(Deserialize)]
struct JobOutputArgs {
    job_id: String,
    #[serde(default)]
    wait_ms: Option<u64>,
}

fn job_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "job_id": {"type": "string"},
            "wait_ms": {"type": "integer", "minimum": 0, "maximum": 1800000, "description": "Wait this long for its end. Left out: new output at once, or within a minute"}
        },
        "required": ["job_id"],
        "additionalProperties": false
    })
}

const JOB_ALIASES: &[(&str, &str)] =
    &[("id", "job_id"), ("shell_id", "job_id"), ("job", "job_id"), ("wait", "wait_ms"), ("timeout_ms", "wait_ms")];

#[async_trait]
impl Tool for JobOutputTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "job_output".to_owned(),
            description: "What a background job printed since you last asked, and whether it still runs or its exit code. If your \
                next step depends on it (a build, a test run), set wait_ms, e.g. 600000: the call returns as soon as the job ends. \
                Otherwise do other work: you are told when a job ends."
                .to_owned(),
            parameters: job_output_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        job_id_of(input, &job_output_schema())
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        let id = job_id_of(input, &job_output_schema()).unwrap_or_default();
        PermissionInfo { title: format!("Read output of job {id}"), detail: id, pattern: None }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<JobOutputArgs>("job_output", input, &job_output_schema(), JOB_ALIASES)
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: JobOutputArgs = match parse_args("job_output", input, &job_output_schema(), JOB_ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let wait = args.wait_ms.map_or(Wait::News(NEWS_WAIT), |ms| Wait::End(Duration::from_millis(ms).min(LONGEST_WAIT)));
        // The wait ends on a cancel, or when a message of the user joins the turn.
        let wake = ctx.wait_over.child_token();
        let forward = {
            let (cancel, wake) = (ctx.cancel.clone(), wake.clone());
            tokio::spawn(async move {
                cancel.cancelled().await;
                wake.cancel();
            })
        };
        let read = read_job_output(&ctx.jobs, &ctx.session_id, &args.job_id, wait, &wake, ctx.limits.tool_output_chars).await;
        forward.abort();
        let steered = args.wait_ms != Some(0) && ctx.wait_over.is_cancelled();
        match read {
            Ok((mut content, info, truncated)) => {
                if steered && info.exit.is_none() {
                    content.push_str("\n[stopped waiting: the user sent a message; the job keeps running]");
                }
                let mut out = ToolOutput::ok(content).with_metadata(json!({
                    "job_id": info.id,
                    "running": info.exit.is_none(),
                    "exit_code": info.exit.as_ref().and_then(|e| e.code),
                    "killed": info.exit.as_ref().is_some_and(|e| e.killed),
                }));
                out.truncated = truncated;
                out
            }
            Err(e) => ToolOutput::error(e),
        }
    }
}

/// The job id of a call, read the way `run` reads it (aliases and key spellings included).
fn job_id_of(input: &Value, schema: &Value) -> Option<String> {
    #[derive(Deserialize)]
    struct IdOnly {
        job_id: String,
    }
    parse_args::<IdOnly>("job", input.clone(), schema, JOB_ALIASES).ok().map(|a| a.job_id)
}

pub struct JobKillTool;

#[derive(Deserialize)]
struct JobKillArgs {
    job_id: String,
}

fn job_kill_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "job_id": {"type": "string"}
        },
        "required": ["job_id"],
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for JobKillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "job_kill".to_owned(),
            description: "Stop a background job with its whole process tree; returns its last output."
                .to_owned(),
            parameters: job_kill_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        job_id_of(input, &job_kill_schema())
    }

    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let id = job_id_of(input, &job_kill_schema()).unwrap_or_default();
        let detail = match ctx.jobs.info(&JobId::from(id.trim())) {
            Some(info) if info.pid == 0 => format!("Kill job {id} (not started yet): {}", info.command),
            Some(info) => format!("Kill job {id} (pid {}): {}", info.pid, info.command),
            None => format!("Kill job {id}"),
        };
        PermissionInfo { title: format!("Kill job {id}"), detail, pattern: None }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<JobKillArgs>("job_kill", input, &job_kill_schema(), JOB_ALIASES)
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: JobKillArgs = match parse_args("job_kill", input, &job_kill_schema(), JOB_ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let job = match ctx.jobs.get_owned(&ctx.session_id, &args.job_id) {
            Ok(j) => j,
            Err(e) => return ToolOutput::error(e),
        };
        let was_running = !*job.exited.borrow();
        let reaped = kill_one(&job).await;
        let (text, dropped) = job.take_new();
        let info = job.snapshot();
        let (body, truncated) = render_new_output(&text, dropped, ctx.limits.tool_output_chars);
        let head = if !was_running {
            format!("{} Nothing to kill.", status_line(&info))
        } else if reaped {
            format!("Killed job {} (ran for {}).", info.id, elapsed(info.started_at, now_ms()))
        } else {
            format!("Sent kill to job {}, but it has not exited yet.", info.id)
        };
        let mut out = ToolOutput::ok(format!("{head}\n{body}")).with_metadata(json!({
            "job_id": info.id,
            "killed": was_running,
            "exit_code": info.exit.as_ref().and_then(|e| e.code),
        }));
        out.truncated = truncated;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_drops_old_output_on_char_boundaries() {
        let mut r = Ring { buf: String::new(), start: 0 };
        let chunk = "é".repeat(100_000);
        for _ in 0..30 {
            r.push(&chunk);
        }
        assert!(r.buf.len() <= RING_BYTES * 2);
        assert_eq!(r.end(), 30 * chunk.len() as u64);
        assert!(r.buf.chars().all(|c| c == 'é'));
    }

    #[test]
    fn new_output_rendering() {
        assert_eq!(render_new_output("", 0, 100).0, "(no new output)");
        let (s, _) = render_new_output("abc", 10, 100);
        assert!(s.starts_with("[... 10 bytes"));
        assert!(s.ends_with("abc"));
    }

    #[tokio::test]
    async fn unknown_job_lists_session_jobs() {
        let reg = JobRegistry::new();
        let s = SessionId::new();
        let err = read_job_output(&reg, &s, "job_x", Wait::End(Duration::ZERO), &CancellationToken::new(), 100)
            .await
            .unwrap_err();
        assert!(err.contains("no background jobs"), "{err}");
        assert!(reg.list(&s).is_empty());
        assert!(reg.kill(&JobId::from("job_x")).await.is_none(), "an unknown job is not an error, just absent");
        reg.kill_session_jobs(&s).await;
        reg.kill_all().await;
    }
}
