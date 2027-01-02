//! Running a shell script as a killable process tree, with stdout/stderr read concurrently and
//! cleaned (ANSI stripped, UTF-8 decoded, CR-normalized) per stream.
//!
//! Windows: the child is spawned suspended, put in a Job Object with KILL_ON_JOB_CLOSE, then
//! resumed, so no grandchild can start outside the job. Unix: the child leads a new process
//! group that is signalled as a whole.

use crate::text::{CleanChunk, StreamCleaner};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// After the shell exits, how long to keep reading pipes still held open by processes it left
/// running in the background before they are killed.
const EXIT_GRACE: Duration = Duration::from_millis(1000);
/// After a kill, how long to wait for the remaining buffered output.
const DRAIN_AFTER_KILL: Duration = Duration::from_millis(2000);

/// A script file in the private scratch directory (see [`crate::privdir`]), deleted on drop.
pub(crate) struct TempScript {
    pub path: PathBuf,
}

impl TempScript {
    /// Writes the script as a new file only the current user can read: the directory is verified
    /// private first, and the file is created exclusively (never through an existing file or link).
    pub(crate) fn create(id: &str, ext: &str, contents: &[u8]) -> std::io::Result<Self> {
        let dir = crate::privdir::scratch_dir()?;
        let path = dir.join(format!("{id}.{ext}"));
        crate::privdir::create_private_file(&path, contents)?;
        Ok(Self { path })
    }
}

impl Drop for TempScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whole-tree handle for a spawned child.
pub struct ProcessTree(Arc<TreeCore>);

/// The tree itself, also known to the memory guard (`memguard`), which never keeps it alive.
pub(crate) struct TreeCore {
    pid: u32,
    /// Set once the tree is known to be empty (avoids signalling a recycled process group).
    finished: AtomicBool,
    #[cfg(windows)]
    job: Option<win::JobHandle>,
    /// Why memory ended it, for the model.
    over_memory: OnceLock<String>,
}

impl ProcessTree {
    /// Takes control of a child spawned by [`spawn`]. On Windows this also resumes it.
    fn attach(child: &Child) -> Result<Self, String> {
        let pid = child.id().unwrap_or(0);
        #[cfg(windows)]
        {
            let job = win::attach_and_resume(child)?;
            Ok(Self::watched(TreeCore { pid, finished: AtomicBool::new(false), job, over_memory: OnceLock::new() }))
        }
        #[cfg(not(windows))]
        {
            Ok(Self::watched(TreeCore { pid, finished: AtomicBool::new(false), over_memory: OnceLock::new() }))
        }
    }

    fn watched(core: TreeCore) -> Self {
        let core = Arc::new(core);
        crate::memguard::watch(&core);
        Self(core)
    }

    pub fn pid(&self) -> u32 {
        self.0.pid
    }

    /// Kills every process in the tree. Idempotent.
    pub fn kill(&self) {
        self.0.kill();
    }

    /// A tree with no process in it.
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::watched(TreeCore {
            pid: 0,
            finished: AtomicBool::new(true),
            #[cfg(windows)]
            job: None,
            over_memory: OnceLock::new(),
        })
    }

    pub(crate) fn core(&self) -> &Arc<TreeCore> {
        &self.0
    }

    pub(crate) fn has_live_processes(&self) -> bool {
        self.0.has_live_processes()
    }

    pub(crate) fn mark_finished(&self) {
        self.0.finished.store(true, Ordering::Release);
    }

    /// Why memory ended this command: the guard stopped it, or it `failed` at its ceiling.
    pub(crate) fn over_memory(&self, failed: bool) -> Option<String> {
        if let Some(why) = self.0.over_memory.get() {
            return Some(why.clone());
        }
        #[cfg(windows)]
        if failed && let Some(peak) = self.0.job.as_ref().and_then(|j| j.peak_at_ceiling()) {
            return Some(crate::memguard::ceiling_note(peak));
        }
        let _ = failed;
        None
    }
}

impl TreeCore {
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// Memory of the whole tree in bytes; 0 when unknown.
    pub(crate) fn memory_used(&self) -> u64 {
        if self.finished.load(Ordering::Acquire) {
            return 0;
        }
        #[cfg(windows)]
        return self.job.as_ref().map_or(0, |j| j.memory_used());
        #[cfg(target_os = "linux")]
        return if self.pid > 0 { crate::memguard::group_memory(self.pid) } else { 0 };
        #[cfg(not(any(windows, target_os = "linux")))]
        0
    }

    pub(crate) fn set_ceiling(&self, bytes: Option<u64>) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.set_limits(bytes);
        }
        let _ = bytes;
    }

    pub(crate) fn stop_over_memory(&self, why: String) {
        let _ = self.over_memory.set(why);
        self.kill();
    }

    fn kill(&self) {
        if self.finished.load(Ordering::Acquire) {
            return;
        }
        #[cfg(windows)]
        {
            match &self.job {
                Some(job) => job.terminate(),
                None => win::taskkill_tree(self.pid),
            }
        }
        #[cfg(unix)]
        {
            if self.pid > 0 {
                // SAFETY: plain syscall; a negative/zero pgid is never passed.
                unsafe {
                    libc::killpg(self.pid as libc::pid_t, libc::SIGKILL);
                }
            }
        }
    }

    /// Whether any process of the tree is still alive (best effort; false when unknown).
    pub(crate) fn has_live_processes(&self) -> bool {
        if self.finished.load(Ordering::Acquire) {
            return false;
        }
        #[cfg(windows)]
        {
            // The console host Windows attaches to console programs lingers briefly after its
            // clients exit; it is not something the command started.
            self.job.as_ref().is_some_and(|j| {
                j.active_processes() > 0 && j.process_names().iter().any(|n| !n.is_empty() && n != "conhost.exe")
            })
        }
        #[cfg(unix)]
        {
            // SAFETY: signal 0 only checks for existence.
            self.pid > 0 && unsafe { libc::killpg(self.pid as libc::pid_t, 0) } == 0
        }
        #[cfg(not(any(windows, unix)))]
        {
            false
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        // With a job object, closing its handle would also do this (KILL_ON_JOB_CLOSE).
        self.kill();
    }
}

/// A spawned, running script.
pub(crate) struct Running {
    pub child: Child,
    pub tree: ProcessTree,
    pub rx: mpsc::Receiver<CleanChunk>,
    pub _script: TempScript,
    rx_open: bool,
    status: Option<ExitStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    Exited,
    TimedOut,
    Cancelled,
    /// Let go while still running (`pump_detachable`): nothing was killed, the caller keeps it.
    Detached,
}

#[derive(Debug)]
pub(crate) struct PumpResult {
    pub ended: Ended,
    pub status: Option<ExitStatus>,
    /// Processes the command left running had to be killed when it finished.
    pub killed_leftovers: bool,
    /// Memory ended it: why, for the model.
    pub over_memory: Option<String>,
}

pub(crate) struct SpawnRequest<'a> {
    pub program: &'a Path,
    pub args: &'a [std::ffi::OsString],
    /// Appended verbatim (Windows only; used for cmd.exe quoting).
    pub raw_args: Option<&'a str>,
    pub workdir: &'a Path,
    pub env_set: &'a [(String, String)],
    pub env_remove: &'a [std::ffi::OsString],
    pub script: TempScript,
}

/// Starts `cmd` as a tree of processes that is killed as a whole (and, on Windows, with the
/// daemon: a Job Object with kill-on-close; on Unix a process group of its own), without a
/// console window. The caller sets the program, arguments, environment, working directory and
/// pipes; this sets the creation flags and `kill_on_drop`. Dropping the returned [`ProcessTree`]
/// kills the tree. Used for long-lived children such as MCP servers.
pub fn spawn_tree(cmd: &mut Command) -> std::io::Result<(Child, ProcessTree)> {
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    match ProcessTree::attach(&child) {
        Ok(tree) => Ok((child, tree)),
        Err(e) => {
            let _ = child.start_kill();
            Err(std::io::Error::other(e))
        }
    }
}

pub(crate) fn spawn(req: SpawnRequest<'_>) -> Result<Running, String> {
    let mut cmd = Command::new(req.program);
    cmd.args(req.args);
    #[cfg(windows)]
    if let Some(raw) = req.raw_args {
        cmd.raw_arg(raw);
    }
    #[cfg(not(windows))]
    let _ = req.raw_args;
    cmd.current_dir(req.workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for name in req.env_remove {
        cmd.env_remove(name);
    }
    for (k, v) in req.env_set {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|e| {
        format!("Error: could not start {}: {e}", req.program.display())
    })?;
    let tree = match ProcessTree::attach(&child) {
        Ok(t) => t,
        Err(e) => {
            let _ = child.start_kill();
            return Err(e);
        }
    };
    let (tx, rx) = mpsc::channel(64);
    if let Some(out) = child.stdout.take() {
        tokio::spawn(read_stream(out, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(read_stream(err, tx));
    }
    Ok(Running { child, tree, rx, _script: req.script, rx_open: true, status: None })
}

/// A long-running helper with piped stdin, stdout and stderr (a language server): its own process
/// tree like a shell command's, below normal priority so its indexing never makes the machine
/// sluggish. Dropping the tree kills it.
pub(crate) struct Piped {
    pub child: Child,
    pub tree: ProcessTree,
}

pub(crate) fn spawn_piped(
    program: &Path,
    args: &[String],
    workdir: &Path,
    env_remove: &[std::ffi::OsString],
    env_set: &[(String, String)],
) -> Result<Piped, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for name in env_remove {
        cmd.env_remove(name);
    }
    for (k, v) in env_set {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
        // SAFETY: `nice` is a plain system call, safe between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::nice(10);
                Ok(())
            });
        }
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not start {}: {e}", program.display()))?;
    match ProcessTree::attach(&child) {
        Ok(tree) => Ok(Piped { child, tree }),
        Err(e) => {
            let _ = child.start_kill();
            Err(e)
        }
    }
}

async fn read_stream<R: AsyncRead + Unpin>(mut r: R, tx: mpsc::Sender<CleanChunk>) {
    let mut cleaner = StreamCleaner::default();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = cleaner.push(&buf[..n]);
                if !chunk.is_empty() && tx.send(chunk).await.is_err() {
                    return;
                }
            }
        }
    }
    let last = cleaner.finish();
    if !last.is_empty() {
        let _ = tx.send(last).await;
    }
}

impl Running {
    /// Drives the process to completion, feeding output chunks to `on_chunk` in arrival order.
    /// The whole tree is killed on timeout or cancellation, and anything still running when
    /// the shell itself exits is killed too (after a short grace period for output).
    pub(crate) async fn pump(
        &mut self,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
        on_chunk: impl FnMut(CleanChunk),
    ) -> PumpResult {
        self.pump_detachable(timeout, false, cancel, &CancellationToken::new(), Duration::ZERO, on_chunk).await
    }

    /// [`Running::pump`], and when `detach` fires the process gets `detach_grace` more to finish;
    /// still running then, it is let go of (`Ended::Detached`): nothing is killed, and the caller
    /// can hand it to a background job. One whose shell already exited (its leftovers have their
    /// short grace) finishes as usual.
    pub(crate) async fn pump_detachable(
        &mut self,
        timeout: Option<Duration>,
        detach_on_timeout: bool,
        cancel: &CancellationToken,
        detach: &CancellationToken,
        detach_grace: Duration,
        mut on_chunk: impl FnMut(CleanChunk),
    ) -> PumpResult {
        let deadline = timeout.map(|t| tokio::time::Instant::now() + t);
        let mut grace: Option<tokio::time::Instant> = None;
        let mut detach_at: Option<tokio::time::Instant> = None;
        let mut killed_leftovers = false;
        let ended = loop {
            if self.status.is_some() && !self.rx_open {
                break Ended::Exited;
            }
            let timeout_fut = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let grace_fut = async {
                match grace {
                    Some(g) => tokio::time::sleep_until(g).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let detach_fut = async {
                match detach_at {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break Ended::Cancelled,
                _ = timeout_fut, if !detach_on_timeout || self.status.is_none() => {
                    break if detach_on_timeout { Ended::Detached } else { Ended::TimedOut };
                }
                _ = detach.cancelled(), if detach_at.is_none() => {
                    detach_at = Some(tokio::time::Instant::now() + detach_grace);
                }
                _ = detach_fut, if self.status.is_none() => break Ended::Detached,
                // Before the output: a leftover process that never stops printing must not hold it up.
                _ = grace_fut => {
                    killed_leftovers = true;
                    break Ended::Exited;
                }
                chunk = self.rx.recv(), if self.rx_open => match chunk {
                    Some(c) => on_chunk(c),
                    None => self.rx_open = false,
                },
                st = self.child.wait(), if self.status.is_none() => {
                    match st {
                        Ok(s) => self.status = Some(s),
                        Err(_) => break Ended::Exited,
                    }
                    if self.rx_open {
                        grace = Some(tokio::time::Instant::now() + EXIT_GRACE);
                    }
                }
            }
        };
        if ended == Ended::Detached {
            return PumpResult { ended, status: None, killed_leftovers: false, over_memory: None };
        }
        if ended == Ended::Exited && !killed_leftovers && self.tree.has_live_processes() {
            killed_leftovers = true;
        }
        self.tree.kill();
        self.drain(&mut on_chunk).await;
        if self.status.is_none() {
            if let Ok(Ok(s)) = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await {
                self.status = Some(s);
            } else {
                let _ = self.child.start_kill();
            }
        }
        if !self.tree.has_live_processes() {
            self.tree.mark_finished();
        }
        let over_memory = if ended == Ended::Exited { self.tree.over_memory(self.status.is_some_and(|s| !s.success())) } else { None };
        PumpResult { ended, status: self.status, killed_leftovers, over_memory }
    }

    async fn drain(&mut self, on_chunk: &mut impl FnMut(CleanChunk)) {
        let until = tokio::time::Instant::now() + DRAIN_AFTER_KILL;
        while self.rx_open {
            match tokio::time::timeout_at(until, self.rx.recv()).await {
                Ok(Some(c)) => on_chunk(c),
                Ok(None) | Err(_) => self.rx_open = false,
            }
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject,
    };

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    pub(super) struct JobHandle {
        job: HANDLE,
        /// The memory ceiling the job has, in bytes; 0 for none.
        ceiling: AtomicU64,
        /// When the job was last seen at a ceiling that then moved, and its peak: a page file that
        /// grows right after a refused request raises the ceiling before the command has exited.
        met: Mutex<Option<(Instant, u64)>>,
    }

    // SAFETY: a job handle is a kernel object handle, usable from any thread.
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        pub(super) fn terminate(&self) {
            // SAFETY: valid handle owned by self.
            unsafe {
                TerminateJobObject(self.job, 1);
            }
        }

        /// What the job always has (killed when its handle closes, no error dialogs), and at most
        /// `ceiling` bytes of memory. Says whether it was set.
        pub(super) fn set_limits(&self, ceiling: Option<u64>) -> bool {
            let bytes = ceiling.unwrap_or(0);
            if let Some(peak) = self.at_ceiling() {
                *self.met.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), peak));
            }
            // SAFETY: a zeroed POD in-parameter of the documented size; our own handle.
            let set = unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
                if bytes > 0 {
                    info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                    info.JobMemoryLimit = usize::try_from(bytes).unwrap_or(usize::MAX);
                }
                SetInformationJobObject(
                    self.job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of_val(&info) as u32,
                ) != 0
            };
            if set {
                self.ceiling.store(bytes, Ordering::Relaxed);
            }
            set
        }

        /// The most memory the job had at once, if that was (almost) its ceiling, now or just before.
        pub(super) fn peak_at_ceiling(&self) -> Option<u64> {
            let met = *self.met.lock().unwrap_or_else(|e| e.into_inner());
            self.at_ceiling().or_else(|| met.filter(|(at, _)| at.elapsed() < Duration::from_secs(10)).map(|(_, peak)| peak))
        }

        fn at_ceiling(&self) -> Option<u64> {
            let ceiling = self.ceiling.load(Ordering::Relaxed);
            // SAFETY: a zeroed POD out-parameter of the documented size; our own handle.
            let peak = unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                let ok = QueryInformationJobObject(
                    self.job,
                    JobObjectExtendedLimitInformation,
                    &mut info as *mut _ as *mut c_void,
                    std::mem::size_of_val(&info) as u32,
                    std::ptr::null_mut(),
                );
                if ok == 0 { 0 } else { info.PeakJobMemoryUsed as u64 }
            };
            (ceiling > 0 && peak >= ceiling - ceiling / 20).then_some(peak)
        }

        /// Memory the job's processes have committed.
        pub(super) fn memory_used(&self) -> u64 {
            use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
            use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
            self.process_ids()
                .into_iter()
                .map(|pid| {
                    // SAFETY: the handle is checked and closed; a zeroed POD out-parameter with its size.
                    unsafe {
                        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                        if h.is_null() {
                            return 0;
                        }
                        let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
                        let ok = K32GetProcessMemoryInfo(h, &mut m, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32);
                        CloseHandle(h);
                        if ok == 0 { 0 } else { m.PagefileUsage as u64 }
                    }
                })
                .sum()
        }

        fn process_ids(&self) -> Vec<u32> {
            use windows_sys::Win32::System::JobObjects::JobObjectBasicProcessIdList;
            const MAX: usize = 1024;
            // u64 storage keeps the usize id array (at byte offset 8) aligned.
            let mut buf = vec![0u64; 1 + MAX];
            // SAFETY: the buffer is large enough for the header plus MAX ids, as declared.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job,
                    JobObjectBasicProcessIdList,
                    buf.as_mut_ptr() as *mut c_void,
                    (buf.len() * 8) as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Vec::new();
            }
            let in_list = (buf[0] >> 32) as usize;
            buf[1..=in_list.min(MAX)].iter().map(|&v| v as u32).collect()
        }

        /// Image names (file name only, lower-case) of the processes currently in the job; empty
        /// for a process that could not be opened (it usually just exited).
        pub(super) fn process_names(&self) -> Vec<String> {
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            };
            self.process_ids()
                .into_iter()
                .map(|pid| {
                    // SAFETY: handle is checked and closed; the name buffer size is passed in/out.
                    unsafe {
                        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                        if h.is_null() {
                            return String::new();
                        }
                        let mut name = [0u16; 1024];
                        let mut len = name.len() as u32;
                        let got = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, name.as_mut_ptr(), &mut len);
                        CloseHandle(h);
                        if got == 0 {
                            return String::new();
                        }
                        let full = String::from_utf16_lossy(&name[..len as usize]);
                        full.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase()
                    }
                })
                .collect()
        }

        pub(super) fn active_processes(&self) -> u32 {
            // SAFETY: zeroed POD out-parameter of the documented size.
            unsafe {
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                let ok = QueryInformationJobObject(
                    self.job,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut c_void,
                    std::mem::size_of_val(&info) as u32,
                    std::ptr::null_mut(),
                );
                if ok == 0 { 0 } else { info.ActiveProcesses }
            }
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            // SAFETY: closing our own handle once; KILL_ON_JOB_CLOSE ends the tree.
            unsafe {
                CloseHandle(self.job);
            }
        }
    }

    /// Puts the suspended child in a kill-on-close job and resumes it. The child is always
    /// resumed (or the caller kills it) so it can never hang suspended.
    pub(super) fn attach_and_resume(child: &tokio::process::Child) -> Result<Option<JobHandle>, String> {
        let Some(raw) = child.raw_handle() else {
            return Err("Error: the shell exited before it could be started".to_owned());
        };
        let process = raw as HANDLE;
        let mut job_out = None;
        // SAFETY: Win32 calls with valid arguments; the job handle is owned by JobHandle.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !job.is_null() {
                let handle = JobHandle { job, ceiling: AtomicU64::new(0), met: Mutex::new(None) };
                let set = handle.set_limits(crate::memguard::first_ceiling()) || handle.set_limits(None);
                if set && AssignProcessToJobObject(job, process) != 0 {
                    job_out = Some(handle);
                } else {
                    tracing::warn!("could not assign shell to a job object; falling back to taskkill /T");
                }
            } else {
                tracing::warn!("CreateJobObjectW failed; falling back to taskkill /T");
            }
            let status = NtResumeProcess(process);
            if status < 0 {
                return Err(format!("Error: could not resume the shell process (NTSTATUS {status:#x})"));
            }
        }
        Ok(job_out)
    }

    pub(super) fn taskkill_tree(pid: u32) {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        if pid == 0 {
            return;
        }
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        crate::childenv::scrub_std(&mut cmd, &codado_core::config::ShellConfig::default());
        let _ = cmd.spawn();
    }
}
