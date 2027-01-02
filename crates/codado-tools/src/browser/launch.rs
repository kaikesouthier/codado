//! Finding a Chromium-family browser and starting it with the DevTools pipe.
//!
//! The protocol runs over two anonymous pipes the browser finds as file descriptors 3 (commands
//! in) and 4 (replies out). On Windows they reach it through the C runtime's handle inheritance
//! (`lpReserved2` of `STARTUPINFO`, the same layout Playwright and Node use), with an explicit
//! handle list so nothing else is inherited, and the browser runs in a Job Object that kills it
//! when the daemon goes away. On Linux and macOS they are `dup2`ed into place after `fork`, and
//! the browser runs in its own process group (on Linux it also gets SIGTERM when the daemon dies).
//! Either way the browser exits on its own when the pipe closes.

use super::cdp::{Connection, EventHandler};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A browser found on this machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Chrome, Edge, Brave, Chromium, Chrome for Testing.
    pub name: String,
    pub path: PathBuf,
    /// `setting` (`[browser] path`), `installed`, `downloaded` (codado's Chrome for Testing).
    pub source: &'static str,
}

/// Where codado keeps its own Chrome for Testing.
pub fn downloaded_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("browser").join("chrome")
}

/// The executable inside codado's Chrome for Testing folder.
pub(crate) fn downloaded_exe(data_dir: &Path) -> PathBuf {
    let dir = downloaded_dir(data_dir);
    if cfg!(windows) {
        dir.join("chrome-win64").join("chrome.exe")
    } else if cfg!(target_os = "macos") {
        let sub = if cfg!(target_arch = "aarch64") { "chrome-mac-arm64" } else { "chrome-mac-x64" };
        dir.join(sub).join("Google Chrome for Testing.app").join("Contents").join("MacOS").join("Google Chrome for Testing")
    } else {
        dir.join("chrome-linux64").join("chrome")
    }
}

fn name_for(path: &Path) -> String {
    let p = path.to_string_lossy().to_lowercase();
    if p.contains("chrome for testing") || p.contains("chrome-win64") || p.contains("chrome-linux64") {
        "Chrome for Testing".into()
    } else if p.contains("msedge") || p.contains("microsoft-edge") || p.contains("microsoft edge") {
        "Edge".into()
    } else if p.contains("brave") {
        "Brave".into()
    } else if p.contains("chromium") {
        "Chromium".into()
    } else if p.contains("vivaldi") {
        "Vivaldi".into()
    } else if p.contains("opera") {
        "Opera".into()
    } else {
        "Chrome".into()
    }
}

/// The installed browsers this platform has in its usual places, in order of preference.
fn installed_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(windows)]
    {
        let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
        let roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "LOCALAPPDATA"].iter().filter_map(|k| env(k)).collect();
        for rel in [
            r"Google\Chrome\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
            r"Chromium\Application\chrome.exe",
        ] {
            for root in &roots {
                out.push(root.join(rel));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for app in ["Google Chrome", "Microsoft Edge", "Brave Browser", "Chromium"] {
            out.push(PathBuf::from(format!("/Applications/{app}.app/Contents/MacOS/{app}")));
            if let Some(home) = std::env::var_os("HOME") {
                out.push(PathBuf::from(home).join(format!("Applications/{app}.app/Contents/MacOS/{app}")));
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let names = ["google-chrome-stable", "google-chrome", "microsoft-edge-stable", "microsoft-edge", "brave-browser", "brave", "chromium", "chromium-browser"];
        let path = std::env::var_os("PATH").unwrap_or_default();
        for name in names {
            for dir in std::env::split_paths(&path) {
                out.push(dir.join(name));
            }
        }
        for p in ["/opt/google/chrome/chrome", "/opt/microsoft/msedge/msedge", "/opt/brave.com/brave/brave", "/snap/bin/chromium"] {
            out.push(PathBuf::from(p));
        }
    }
    out
}

fn is_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// The browser codado uses: `[browser] path` when set, else the first installed one, else
/// codado's downloaded Chrome for Testing. `source`: `config`, `installed` or `codado`.
pub fn find(config_path: &str, data_dir: &Path) -> Option<Found> {
    let configured = config_path.trim();
    if !configured.is_empty() {
        let p = PathBuf::from(configured);
        return is_file(&p).then(|| Found { name: name_for(&p), path: p, source: "config" });
    }
    all_found("", data_dir).into_iter().next()
}

/// Every browser codado could use, in the order it prefers them (Settings lists them).
pub fn all_found(config_path: &str, data_dir: &Path) -> Vec<Found> {
    let mut out = Vec::new();
    let configured = config_path.trim();
    if !configured.is_empty() && is_file(Path::new(configured)) {
        let p = PathBuf::from(configured);
        out.push(Found { name: name_for(&p), path: p, source: "config" });
    }
    for p in installed_candidates() {
        if is_file(&p) && !out.iter().any(|f| f.path == p) {
            out.push(Found { name: name_for(&p), path: p, source: "installed" });
        }
    }
    let own = downloaded_exe(data_dir);
    if is_file(&own) {
        out.push(Found { name: "Chrome for Testing".into(), path: own, source: "codado" });
    }
    out
}

/// The command line, without the program. `offline` (tests): no host name but `localhost`
/// resolves (and `public.test`, to this machine too: a site that is not a local development
/// page), and the browser's own background traffic is off, so nothing leaves the machine.
/// `insecure`: `[browser] insecure`.
pub(crate) fn flags(profile: &Path, headless: bool, offline: bool, insecure: bool) -> Vec<String> {
    // One switch, never two: a later `--disable-features=` would replace an earlier one.
    let mut features_off: Vec<&str> = Vec::new();
    let mut f = vec![
        "--remote-debugging-pipe".to_owned(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        // The daemon may end the browser without a goodbye: no "restore pages?" bubble then.
        "--hide-crash-restore-bubble".to_owned(),
        // Attached over the DevTools protocol, Chromium reports itself as automation-controlled
        // (`navigator.webdriver` is true), and a browser check treats it as a robot even when a
        // person is clicking. codado's input reaches the page as the system's own, so the flag
        // that says "driven by WebDriver" is turned off. Nothing else about the browser changes.
        "--disable-blink-features=AutomationControlled".to_owned(),
        // Without a GPU, Chromium refuses to create WebGL contexts from M139 on unless software
        // rendering is allowed; sites that draw (or check for a canvas) see a browser that cannot.
        // A visible browser on a GPU-less machine (a VM, a remote desktop) needs it too.
        "--enable-unsafe-swiftshader".to_owned(),
    ];
    if headless {
        // The new headless mode: the same engine as the visible browser, not the old headless
        // shell (which reports itself as HeadlessChrome).
        f.push("--headless=new".to_owned());
        f.push("--window-size=1280,900".to_owned());
    } else {
        // Each session opens its own window when it first browses.
        f.push("--no-startup-window".to_owned());
        // A window parked off screen for the app's pane, or covered by other windows, keeps
        // drawing and keeps its timers running: Chromium otherwise stops a window it thinks
        // nobody sees, and a page waiting on timers (a browser check, a spinner) stalls.
        f.push("--disable-backgrounding-occluded-windows".to_owned());
        f.push("--disable-renderer-backgrounding".to_owned());
        f.push("--disable-background-timer-throttling".to_owned());
        features_off.extend(["CalculateNativeWinOcclusion", "IntensiveWakeUpThrottling"]);
    }
    if insecure {
        f.push("--ignore-certificate-errors".to_owned());
        f.push("--allow-running-insecure-content".to_owned());
        // The page that asks before a plain `http` site, and the silent move to `https`.
        features_off.extend(["HttpsUpgrades", "HttpsFirstModeV2", "HttpsFirstBalancedMode", "HttpsFirstBalancedModeAutoEnable", "HttpsFirstModeV2ForTypicallySecureUsers"]);
    }
    if !features_off.is_empty() {
        f.push(format!("--disable-features={}", features_off.join(",")));
    }
    if offline {
        f.push("--host-resolver-rules=MAP public.test 127.0.0.1 , MAP * ~NOTFOUND , EXCLUDE localhost , EXCLUDE 127.0.0.1".to_owned());
        f.push("--disable-background-networking".to_owned());
        f.push("--disable-component-update".to_owned());
        f.push("--disable-sync".to_owned());
        f.push("--no-pings".to_owned());
    }
    if cfg!(all(unix, not(target_os = "macos"))) {
        // No keyring prompt on a desktop without one; cookies stay encrypted by the browser.
        f.push("--password-store=basic".to_owned());
        #[cfg(unix)]
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            // Chromium refuses to start as root with its sandbox (containers, CI).
            f.push("--no-sandbox".to_owned());
        }
    }
    f
}

/// A running browser: dropping it ends the process (and on Windows everything it started).
pub(crate) struct Process {
    #[cfg(windows)]
    job: win::Owned,
    #[cfg(windows)]
    process: win::Owned,
    #[cfg(unix)]
    child: std::process::Child,
}

impl Process {
    /// The browser's process id.
    pub(crate) fn pid(&self) -> u32 {
        #[cfg(windows)]
        // SAFETY: the process handle is owned and valid.
        unsafe {
            windows_sys::Win32::System::Threading::GetProcessId(self.process.0)
        }
        #[cfg(unix)]
        {
            self.child.id()
        }
    }

    /// Ends the browser now.
    pub(crate) fn kill(&mut self) {
        #[cfg(windows)]
        // SAFETY: the job handle is owned and valid.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job.0, 1);
        }
        #[cfg(unix)]
        {
            let pid = self.child.id() as i32;
            // SAFETY: signalling our own child's process group.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Whether it has exited, waiting up to `ms` for that.
    pub(crate) fn wait_exit(&mut self, ms: u32) -> bool {
        #[cfg(windows)]
        // SAFETY: the process handle is owned and valid.
        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(self.process.0, ms) == 0
        }
        #[cfg(unix)]
        {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(u64::from(ms));
            loop {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return true;
                }
                if std::time::Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.wait_exit(0) {
            self.kill();
        }
    }
}

pub(crate) struct Launched {
    pub conn: Arc<Connection>,
    pub process: Process,
}

/// Starts the browser at `exe` on `profile`, its output going to `log`, with one more switch (`extra`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn launch(exe: &Path, profile: &Path, headless: bool, offline: bool, insecure: bool, log: &Path, extra: Option<String>, on_event: EventHandler) -> Result<Launched, String> {
    std::fs::create_dir_all(profile).map_err(|e| format!("Error: could not create the browser profile folder {}: {e}", profile.display()))?;
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut args = flags(profile, headless, offline, insecure);
    args.extend(extra);
    let (reader, writer, process) = spawn(exe, &args, log).map_err(|e| format!("Error: could not start {}: {e}", exe.display()))?;
    let conn = Connection::new(reader, writer, on_event);
    Ok(Launched { conn, process })
}

/// The browser's environment: codado's own, minus every credential (provider and solver keys
/// included).
fn child_env() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let remove: Vec<String> = crate::childenv::removals(&codado_core::config::ShellConfig::default())
        .into_iter()
        .map(|n| n.to_string_lossy().to_uppercase())
        .collect();
    std::env::vars_os().filter(|(k, _)| !remove.contains(&k.to_string_lossy().to_uppercase())).collect()
}

type Spawned = (Box<dyn std::io::Read + Send>, Box<dyn std::io::Write + Send>, Process);

#[cfg(unix)]
fn spawn(exe: &Path, args: &[String], log: &Path) -> std::io::Result<Spawned> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0; 2];
        // SAFETY: fds is a valid two-element array.
        #[cfg(target_os = "macos")]
        let rc = unsafe {
            let rc = libc::pipe(fds.as_mut_ptr());
            if rc == 0 {
                libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
                libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
            }
            rc
        };
        #[cfg(not(target_os = "macos"))]
        // SAFETY: fds is a valid two-element array.
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: both descriptors were just created and are owned by nobody else.
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    // Commands: we write `cmd_w`, the browser reads fd 3. Replies: it writes fd 4, we read `out_r`.
    let (cmd_r, cmd_w) = pipe()?;
    let (out_r, out_w) = pipe()?;
    let log_file = std::fs::File::create(log)?;
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(log_file.try_clone()?).stderr(log_file).env_clear().envs(child_env()).process_group(0);
    let (a, b) = (cmd_r.as_raw_fd(), out_w.as_raw_fd());
    // SAFETY: only async-signal-safe calls (fcntl, dup2, prctl) between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            // Move both out of the way first: either may already sit on 3 or 4.
            let a2 = libc::fcntl(a, libc::F_DUPFD, 10);
            let b2 = libc::fcntl(b, libc::F_DUPFD, 10);
            if a2 < 0 || b2 < 0 || libc::dup2(a2, 3) < 0 || libc::dup2(b2, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(a2);
            libc::close(b2);
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    drop(cmd_r);
    drop(out_w);
    let reader = std::fs::File::from(out_r);
    let writer = std::fs::File::from(cmd_w);
    Ok((Box::new(reader), Box::new(writer), Process { child }))
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

    /// A handle closed on drop.
    pub(crate) struct Owned(pub HANDLE);

    // SAFETY: kernel object handles are usable from any thread.
    unsafe impl Send for Owned {}
    unsafe impl Sync for Owned {}

    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: owned, valid handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    /// The C runtime's inherited-descriptor block: a count, one flag byte per descriptor, then one
    /// handle per descriptor, packed (no alignment).
    pub(crate) fn crt_block(handles: &[HANDLE]) -> Vec<u8> {
        const FOPEN: u8 = 0x01;
        const FPIPE: u8 = 0x08;
        let n = handles.len();
        let mut b = Vec::with_capacity(4 + n + n * size_of::<usize>());
        b.extend_from_slice(&(n as i32).to_ne_bytes());
        for h in handles {
            b.push(if h.is_null() || *h as isize == -1 { 0 } else { FOPEN | FPIPE });
        }
        for h in handles {
            b.extend_from_slice(&(*h as usize).to_ne_bytes());
        }
        b
    }
}

#[cfg(windows)]
fn spawn(exe: &Path, args: &[String], log: &Path) -> std::io::Result<Spawned> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use win::Owned;
    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    };

    let err = std::io::Error::last_os_error;
    let pipe = || -> std::io::Result<(Owned, Owned)> {
        let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: out-pointers to locals; default (non-inheritable) security.
        if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 1 << 20) } == 0 {
            return Err(err());
        }
        Ok((Owned(r), Owned(w)))
    };
    // Commands: we write `cmd_w`, the browser reads fd 3 (`cmd_r`). Replies: fd 4 (`out_w`) to `out_r`.
    let (cmd_r, cmd_w) = pipe()?;
    let (out_r, out_w) = pipe()?;
    let log_file = std::fs::File::create(log)?;
    let nul = std::fs::File::open("NUL")?;
    let log_h = log_file.as_raw_handle() as HANDLE;
    let nul_h = nul.as_raw_handle() as HANDLE;
    let inherit = [cmd_r.0, out_w.0, log_h, nul_h];
    let set_inherit = |on: bool| {
        for h in inherit {
            // SAFETY: valid handles owned by this function.
            unsafe {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, if on { HANDLE_FLAG_INHERIT } else { 0 });
            }
        }
    };

    let mut crt = win::crt_block(&[nul_h, log_h, log_h, cmd_r.0, out_w.0]);
    let quote = |s: &str| -> String {
        if !s.is_empty() && !s.contains([' ', '\t', '"']) {
            return s.to_owned();
        }
        let mut q = String::from("\"");
        let mut slashes = 0;
        for ch in s.chars() {
            match ch {
                '\\' => slashes += 1,
                '"' => {
                    q.push_str(&"\\".repeat(slashes * 2 + 1));
                    q.push('"');
                    slashes = 0;
                }
                c => {
                    q.push_str(&"\\".repeat(slashes));
                    q.push(c);
                    slashes = 0;
                }
            }
        }
        q.push_str(&"\\".repeat(slashes * 2));
        q.push('"');
        q
    };
    let mut line = quote(&exe.to_string_lossy());
    for a in args {
        line.push(' ');
        line.push_str(&quote(a));
    }
    let mut line_w: Vec<u16> = std::ffi::OsStr::new(&line).encode_wide().chain([0]).collect();
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut env_w: Vec<u16> = Vec::new();
    for (k, v) in child_env() {
        env_w.extend(k.encode_wide());
        env_w.push(u16::from(b'='));
        env_w.extend(v.encode_wide());
        env_w.push(0);
    }
    env_w.push(0);
    if env_w.len() == 1 {
        env_w.push(0);
    }

    // The handle list: only these four reach the browser.
    let mut size = 0usize;
    // SAFETY: the documented size query (fails with ERROR_INSUFFICIENT_BUFFER, sets `size`).
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
    }
    let mut attrs = vec![0u8; size];
    let list = attrs.as_mut_ptr().cast();
    // SAFETY: the buffer has the size the system asked for.
    if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
        return Err(err());
    }
    struct ListGuard(*mut core::ffi::c_void);
    impl Drop for ListGuard {
        fn drop(&mut self) {
            // SAFETY: initialized above, deleted once.
            unsafe { DeleteProcThreadAttributeList(self.0) }
        }
    }
    let _guard = ListGuard(list);
    // SAFETY: `inherit` outlives the CreateProcessW call below.
    if unsafe {
        UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, inherit.as_ptr().cast(), size_of_val(&inherit), std::ptr::null_mut(), std::ptr::null())
    } == 0
    {
        return Err(err());
    }

    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = nul_h;
    si.StartupInfo.hStdOutput = log_h;
    si.StartupInfo.hStdError = log_h;
    si.StartupInfo.cbReserved2 = crt.len() as u16;
    si.StartupInfo.lpReserved2 = crt.as_mut_ptr();
    si.lpAttributeList = list;
    let mut pi = PROCESS_INFORMATION::default();

    // The job first, so the browser is in it before its first instruction runs.
    // SAFETY: anonymous job, default security.
    let job = Owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) });
    if job.0.is_null() {
        return Err(err());
    }
    // SAFETY: zeroed POD of the documented size.
    unsafe {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const info).cast(), size_of_val(&info) as u32);
    }

    set_inherit(true);
    // SAFETY: every pointer is to a live, NUL-terminated buffer or initialized struct above.
    let ok = unsafe {
        CreateProcessW(
            exe_w.as_ptr(),
            line_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env_w.as_ptr().cast(),
            std::ptr::null(),
            (&raw const si).cast(),
            &mut pi,
        )
    };
    set_inherit(false);
    if ok == 0 {
        return Err(err());
    }
    let process = Owned(pi.hProcess);
    let thread = Owned(pi.hThread);
    // SAFETY: valid handles from CreateProcessW.
    unsafe {
        if AssignProcessToJobObject(job.0, process.0) == 0 {
            let e = err();
            TerminateProcess(process.0, 1);
            return Err(e);
        }
        ResumeThread(thread.0);
    }
    // The browser holds its own copies now.
    drop((cmd_r, out_w, log_file, nul));
    let _ = INVALID_HANDLE_VALUE;
    let take = |o: Owned| {
        let h = o.0;
        std::mem::forget(o);
        // SAFETY: ownership of the handle moves into the File.
        unsafe { std::fs::File::from_raw_handle(h as _) }
    };
    let reader = take(out_r);
    let writer = take(cmd_w);
    Ok((Box::new(reader), Box::new(writer), Process { job, process }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_and_names() {
        let f = flags(Path::new("/data/browser/profile"), true, false, false);
        assert!(f.contains(&"--remote-debugging-pipe".to_owned()));
        assert!(f.contains(&"--headless=new".to_owned()) && !f.contains(&"--headless".to_owned()), "the new headless mode, not HeadlessChrome");
        assert!(!f.iter().any(|a| a.contains("enable-automation")), "not launched as automation (no bubble, no banner)");
        // ...but the browser must not report itself as WebDriver-driven (`navigator.webdriver`
        // false otherwise), or a page's bot check treats it as a robot.
        assert!(f.contains(&"--disable-blink-features=AutomationControlled".to_owned()));
        assert!(f.iter().filter(|a| a.starts_with("--disable-blink-features=")).count() == 1, "one switch only");
        // WebGL exists without a GPU (a page that draws, or checks that it can), headless or not.
        assert!(f.contains(&"--enable-unsafe-swiftshader".to_owned()));
        for headless in [true, false] {
            let f = flags(Path::new("/p"), headless, false, true);
            assert!(f.contains(&"--ignore-certificate-errors".to_owned()));
            let off: Vec<&String> = f.iter().filter(|a| a.starts_with("--disable-features=")).collect();
            assert!(off.len() == 1 && off[0].contains("HttpsUpgrades") && off[0].contains("CalculateNativeWinOcclusion") != headless, "{off:?}");
        }
        let f = flags(Path::new("/p"), false, false, false);
        assert!(!f.iter().any(|a| a.contains("certificate") || a.contains("insecure") || a.contains("Https")), "only when the user turned it on: {f:?}");
        assert!(!f.iter().any(|a| a.starts_with("--host-resolver-rules")));
        assert!(f.contains(&"--enable-unsafe-swiftshader".to_owned()), "a visible browser on a GPU-less machine too");
        assert!(flags(Path::new("/p"), true, true, false).iter().any(|a| a.starts_with("--host-resolver-rules=") && a.contains("MAP * ~NOTFOUND")));
        assert!(f.contains(&"--no-startup-window".to_owned()) && !f.iter().any(|a| a.starts_with("--headless")));
        // A parked window keeps drawing and its timers keep running; one switch only (a second
        // `--disable-features=` would replace this one).
        let features: Vec<&String> = f.iter().filter(|a| a.starts_with("--disable-features=")).collect();
        assert_eq!(features.len(), 1, "{features:?}");
        assert!(features[0].contains("CalculateNativeWinOcclusion") && features[0].contains("IntensiveWakeUpThrottling"), "{}", features[0]);
        for flag in ["--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding", "--disable-background-timer-throttling"] {
            assert!(f.contains(&flag.to_owned()), "{flag}");
        }
        assert_eq!(name_for(Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe")), "Chrome");
        assert_eq!(name_for(Path::new(r"C:\x\Microsoft\Edge\Application\msedge.exe")), "Edge");
        assert_eq!(name_for(Path::new("/usr/bin/brave-browser")), "Brave");
        assert_eq!(name_for(Path::new("/usr/bin/chromium")), "Chromium");
        assert_eq!(name_for(&downloaded_exe(Path::new("/d"))), "Chrome for Testing");
    }

    #[test]
    fn a_configured_path_wins_and_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("my-chromium");
        assert_eq!(find(&exe.to_string_lossy(), dir.path()), None);
        std::fs::write(&exe, b"").unwrap();
        let f = find(&exe.to_string_lossy(), dir.path()).unwrap();
        assert_eq!((f.source, f.path), ("config", exe));
    }

    #[cfg(windows)]
    #[test]
    fn crt_block_layout() {
        let h = [std::ptr::null_mut(), 0x10 as _, 0x24 as _];
        let b = win::crt_block(&h);
        assert_eq!(b.len(), 4 + 3 + 3 * 8);
        assert_eq!(&b[..4], &3i32.to_ne_bytes());
        assert_eq!(&b[4..7], &[0, 0x09, 0x09]);
        assert_eq!(&b[7 + 8..7 + 16], &0x10usize.to_ne_bytes());
    }
}
