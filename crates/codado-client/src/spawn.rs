//! Starting the daemon as a background process that outlives whoever started it.

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// A process started by [`spawn_detached`] or [`spawn_daemon`]. It mirrors the parts of
/// `std::process::Child` callers use. Dropping it neither waits for nor kills the process; it only
/// releases this handle to it.
///
/// It is not a `std::process::Child` because, on Windows, std cannot start a process that
/// inherits only the handles it is given (see `imp::create_process`).
#[derive(Debug)]
pub struct DetachedChild {
    inner: imp::Process,
}

impl DetachedChild {
    /// The OS process id.
    pub fn id(&self) -> u32 {
        self.inner.id()
    }

    /// The exit status if the process has exited, without blocking.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.inner.try_wait()
    }

    /// Blocks until the process exits.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.inner.wait()
    }

    /// Forcibly terminates the process. A process that already exited is not an error.
    pub fn kill(&mut self) -> io::Result<()> {
        self.inner.kill()
    }
}

/// Starts `exe args` fully detached: no console window, its own process group (Ctrl+C in the
/// caller's terminal does not reach it), null stdio, working directory = codado's data dir
/// (so it never pins the caller's project directory), and on Windows outside the caller's job
/// object when the job allows it. The child inherits no handle of the caller except its null
/// stdio, so a pipe the caller holds (e.g. the stdout of `codado run … | tee`, or a pipe the
/// caller itself inherited) reaches EOF when the caller exits, not when the daemon does.
pub fn spawn_detached(exe: &Path, args: &[String]) -> io::Result<DetachedChild> {
    imp::spawn_detached(exe, args).map(|inner| DetachedChild { inner })
}

/// Like [`spawn_detached`], but on Windows runs a private copy of the executable (kept under
/// `<data_dir>/bin`) so the long-lived daemon does not lock the original file: rebuilding
/// codado and running `codado upgrade` must keep working while the old daemon runs. An `exe`
/// that already is such a copy (a daemon restarted on its own build) runs as it is.
pub fn spawn_daemon(exe: &Path, args: &[String]) -> io::Result<DetachedChild> {
    #[cfg(windows)]
    if !imp::is_private_copy(exe) {
        match imp::shadow_copy(exe) {
            Ok(copy) => match spawn_detached(&copy, args) {
                Ok(child) => return Ok(child),
                Err(e) => tracing::debug!("spawning daemon copy {} failed: {e}; using original", copy.display()),
            },
            Err(e) => tracing::debug!("could not copy {} for the daemon: {e}; using original", exe.display()),
        }
    }
    spawn_detached(exe, args)
}

/// Reaps a spawned child without blocking (Unix zombies); on Windows the handle is just closed.
pub(crate) fn release(child: DetachedChild) {
    #[cfg(unix)]
    {
        let mut child = child;
        let _ = std::thread::Builder::new().name("codado-reap".into()).spawn(move || {
            let _ = child.wait();
        });
    }
    #[cfg(not(unix))]
    drop(child);
}

/// codado's data dir (created owner-only if needed), the child's working directory; `None` if it
/// cannot be created or is not ours, in which case the child keeps the caller's working directory.
fn working_dir() -> Option<PathBuf> {
    let dir = codado_core::paths::data_dir();
    codado_core::paths::ensure_private_dir(&dir).is_ok().then_some(dir)
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::fs;
    use std::io;
    use std::marker::PhantomData;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::os::windows::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::process::ExitStatus;
    use std::ptr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::UNIX_EPOCH;
    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateProcessW, DETACHED_PROCESS,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject,
    };

    const ERROR_ACCESS_DENIED: i32 = 5;

    #[derive(Debug)]
    pub(super) struct Process {
        handle: OwnedHandle,
        pid: u32,
    }

    impl Process {
        pub(super) fn id(&self) -> u32 {
            self.pid
        }

        pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.wait_ms(0)
        }

        pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
            self.wait_ms(INFINITE)?.ok_or_else(|| io::Error::other("waiting for the process returned early"))
        }

        pub(super) fn kill(&mut self) -> io::Result<()> {
            // SAFETY: `self.handle` is the open process handle CreateProcessW returned (all access).
            if unsafe { TerminateProcess(self.raw(), 1) } != 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            // TerminateProcess fails on a process that already exited; like std, that is fine.
            match self.wait_ms(0) {
                Ok(Some(_)) => Ok(()),
                _ => Err(err),
            }
        }

        fn raw(&self) -> HANDLE {
            self.handle.as_raw_handle() as HANDLE
        }

        fn wait_ms(&self, timeout_ms: u32) -> io::Result<Option<ExitStatus>> {
            // SAFETY: `self.handle` is an open process handle.
            match unsafe { WaitForSingleObject(self.raw(), timeout_ms) } {
                WAIT_OBJECT_0 => {
                    let mut code = 0u32;
                    // SAFETY: as above; `code` is a valid out pointer.
                    if unsafe { GetExitCodeProcess(self.raw(), &mut code) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    pub(super) fn spawn_detached(exe: &Path, args: &[String]) -> io::Result<Process> {
        let flags = CREATE_NO_WINDOW | DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        match create_process(exe, args, flags | CREATE_BREAKAWAY_FROM_JOB) {
            // The caller's job object forbids breakaway; the daemon then lives as long as the job.
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => create_process(exe, args, flags),
            other => other,
        }
    }

    /// CreateProcessW whose child inherits exactly one handle: NUL, as its stdin, stdout and
    /// stderr.
    ///
    /// std's `Command` always passes `bInheritHandles = TRUE` without a handle list (the
    /// attribute API is unstable), which hands the child EVERY inheritable handle of this
    /// process. Our own std handles are only part of that: a capturing parent's pipe that we
    /// inherited as an extra handle (PowerShell and .NET hosts, `cmd /c "a | b"`, CI runners)
    /// would go along too. A long-lived daemon holding the write end of such a pipe keeps the
    /// parent from ever seeing EOF, so the pipeline or CI step hangs until the daemon exits.
    /// PROC_THREAD_ATTRIBUTE_HANDLE_LIST limits inheritance to the handles listed.
    fn create_process(exe: &Path, args: &[String], flags: u32) -> io::Result<Process> {
        let application = application_name(exe)?;
        let mut command_line = command_line(exe.as_os_str(), args)?;
        let cwd = match super::working_dir() {
            Some(dir) => Some(to_wide(std::path::absolute(&dir).unwrap_or(dir).as_os_str())?),
            None => None,
        };

        // std opens files non-inheritable; a handle list may only name inheritable handles.
        let nul = fs::OpenOptions::new().read(true).write(true).open(r"\\.\NUL")?;
        let nul_handle = nul.as_raw_handle() as HANDLE;
        // SAFETY: `nul_handle` is open (owned by `nul`, which lives until the end of this
        // function); this only sets its inheritance flag.
        if unsafe { SetHandleInformation(nul_handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let inherit = [nul_handle];
        let attributes = AttributeList::with_handle_list(&inherit)?;

        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: nul_handle,
                hStdOutput: nul_handle,
                hStdError: nul_handle,
                ..STARTUPINFOW::default()
            },
            lpAttributeList: attributes.as_ptr(),
        };
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: every pointer is valid for the duration of the call: NUL-terminated wide
        // strings (the command line is mutable, as CreateProcessW requires), a fully initialised
        // STARTUPINFOEXW (announced by EXTENDED_STARTUPINFO_PRESENT and `cb`) whose attribute
        // list and the handle array it references outlive the call, and an out pointer.
        let ok = unsafe {
            CreateProcessW(
                application.as_ref().map_or(ptr::null(), |a| a.as_ptr()),
                command_line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1, // inherit handles, restricted to the handle list
                flags | EXTENDED_STARTUPINFO_PRESENT,
                ptr::null(), // the caller's environment
                cwd.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
                (&raw const startup).cast(),
                &mut info,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateProcessW succeeded, so both handles are open and owned by us now.
        let (process, thread) = unsafe {
            (
                OwnedHandle::from_raw_handle(info.hProcess as RawHandle),
                OwnedHandle::from_raw_handle(info.hThread as RawHandle),
            )
        };
        drop(thread);
        drop(attributes);
        drop(nul);
        Ok(Process { handle: process, pid: info.dwProcessId })
    }

    /// The program path for CreateProcessW, so it runs exactly that file; `None` for a bare
    /// program name, which CreateProcessW then looks up (adding `.exe`) from the command line.
    fn application_name(exe: &Path) -> io::Result<Option<Vec<u16>>> {
        if exe.parent().is_none_or(|p| p.as_os_str().is_empty()) {
            return Ok(None);
        }
        to_wide(exe.as_os_str()).map(Some)
    }

    fn to_wide(s: &OsStr) -> io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = s.encode_wide().collect();
        if wide.contains(&0) {
            return Err(nul_in_command());
        }
        wide.push(0);
        Ok(wide)
    }

    fn nul_in_command() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, "nul character in the program path or an argument")
    }

    /// The NUL-terminated command line, built like std builds it so the child's argv is exactly
    /// `exe args` (CommandLineToArgvW / MSVCRT rules): the program is always quoted and taken
    /// verbatim (paths cannot contain quotes); an argument is quoted when empty or containing a
    /// space or tab, and backslashes are doubled only where they precede a quote.
    fn command_line(exe: &OsStr, args: &[String]) -> io::Result<Vec<u16>> {
        const QUOTE: u16 = b'"' as u16;
        const BACKSLASH: u16 = b'\\' as u16;
        const SPACE: u16 = b' ' as u16;
        const TAB: u16 = b'\t' as u16;
        let program: Vec<u16> = exe.encode_wide().collect();
        if program.contains(&0) {
            return Err(nul_in_command());
        }
        if program.contains(&QUOTE) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the program path contains a quote"));
        }
        let mut line = Vec::with_capacity(program.len() + 3);
        line.push(QUOTE);
        line.extend(program);
        line.push(QUOTE);
        for arg in args {
            let arg: Vec<u16> = arg.encode_utf16().collect();
            if arg.contains(&0) {
                return Err(nul_in_command());
            }
            line.push(SPACE);
            let quote = arg.is_empty() || arg.iter().any(|&c| c == SPACE || c == TAB);
            if quote {
                line.push(QUOTE);
            }
            let mut backslashes = 0;
            for &c in &arg {
                if c == BACKSLASH {
                    backslashes += 1;
                } else {
                    if c == QUOTE {
                        // n backslashes before a literal quote become 2n + 1.
                        line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
                    }
                    backslashes = 0;
                }
                line.push(c);
            }
            if quote {
                // n backslashes before the closing quote become 2n.
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
                line.push(QUOTE);
            }
        }
        line.push(0);
        Ok(line)
    }

    /// A PROC_THREAD_ATTRIBUTE_LIST holding one PROC_THREAD_ATTRIBUTE_HANDLE_LIST. The list only
    /// points at the handle array, so it borrows it.
    struct AttributeList<'a> {
        list: LPPROC_THREAD_ATTRIBUTE_LIST,
        /// Pointer-aligned backing storage of `list`.
        _storage: Vec<usize>,
        _handles: PhantomData<&'a [HANDLE]>,
    }

    impl<'a> AttributeList<'a> {
        fn with_handle_list(handles: &'a [HANDLE]) -> io::Result<Self> {
            let mut size = 0usize;
            // SAFETY: a null list only asks for the required size (the call "fails" with
            // ERROR_INSUFFICIENT_BUFFER by design and writes `size`).
            unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size) };
            if size == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
            let list: LPPROC_THREAD_ATTRIBUTE_LIST = storage.as_mut_ptr().cast();
            // SAFETY: `list` points to at least `size` writable, pointer-aligned bytes.
            if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // From here on, dropping `this` deletes the list (moving the Vec keeps its buffer).
            let this = Self { list, _storage: storage, _handles: PhantomData };
            // SAFETY: the list is initialised for one attribute; the handle array is borrowed
            // for the lifetime of `this`, and the size covers the whole array.
            let ok = unsafe {
                UpdateProcThreadAttribute(
                    this.list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handles.as_ptr().cast(),
                    std::mem::size_of_val(handles),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(this)
        }

        fn as_ptr(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.list
        }
    }

    impl Drop for AttributeList<'_> {
        fn drop(&mut self) {
            // SAFETY: `list` was initialised in `with_handle_list` and is deleted only here.
            unsafe { DeleteProcThreadAttributeList(self.list) };
        }
    }

    /// Whether `exe` lives in `<data_dir>/bin`, where [`shadow_copy`] puts its copies.
    pub(super) fn is_private_copy(exe: &Path) -> bool {
        let dir = codado_core::paths::data_dir().join("bin");
        match (exe.parent().map(fs::canonicalize), fs::canonicalize(&dir)) {
            (Some(Ok(parent)), Ok(dir)) => parent == dir,
            _ => false,
        }
    }

    /// Copies `exe` to `<data_dir>/bin/<stem>-<size>-<mtime>.exe` (reused when present) and
    /// removes stale copies that are no longer running.
    pub(super) fn shadow_copy(exe: &Path) -> io::Result<PathBuf> {
        let meta = fs::metadata(exe)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("codado");
        let dir = codado_core::paths::data_dir().join("bin");
        codado_core::paths::ensure_private_dir(&dir)?;
        let name = format!("{stem}-{:x}-{mtime:x}.exe", meta.len());
        let target = dir.join(&name);
        // The name and the length say nothing about what the file holds: a copy is reused only
        // after its bytes were compared with the source (LP-09).
        let up_to_date = fs::metadata(&target).map(|m| m.len() == meta.len()).unwrap_or(false) && same_content(exe, &target);
        if !up_to_date {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!("{name}.{}-{seq}.tmp", std::process::id()));
            fs::copy(exe, &tmp)?;
            if let Err(e) = fs::rename(&tmp, &target) {
                let _ = fs::remove_file(&tmp);
                // A concurrent spawner may have won the race; its copy is identical, which is
                // checked: a different file here is never run (the caller starts the original).
                if !same_content(exe, &target) {
                    return Err(e);
                }
            }
            remove_stale_copies(&dir, stem, &name);
        }
        Ok(target)
    }

    /// Whether the two files hold the same bytes (read in chunks; any read error is "no").
    fn same_content(a: &Path, b: &Path) -> bool {
        use std::io::Read;
        let (Ok(mut a), Ok(mut b)) = (fs::File::open(a), fs::File::open(b)) else { return false };
        let (mut left, mut right) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
        loop {
            let n = match read_full(&mut a, &mut left) {
                Ok(n) => n,
                Err(_) => return false,
            };
            let m = match read_full(&mut b, &mut right) {
                Ok(m) => m,
                Err(_) => return false,
            };
            if n != m || left[..n] != right[..m] {
                return false;
            }
            if n == 0 {
                return true;
            }
        }

        /// Fills `buf` as far as the file goes (a short read is not the end of the file).
        fn read_full(file: &mut fs::File, buf: &mut [u8]) -> io::Result<usize> {
            let mut filled = 0;
            while filled < buf.len() {
                match file.read(&mut buf[filled..])? {
                    0 => break,
                    n => filled += n,
                }
            }
            Ok(filled)
        }
    }

    fn remove_stale_copies(dir: &Path, stem: &str, keep: &str) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        let prefix = format!("{stem}-");
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else { continue };
            if file_name.starts_with(&prefix) && file_name.ends_with(".exe") && file_name != keep {
                // Fails while that daemon still runs, which is exactly what we want.
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::command_line;
        use std::ffi::OsStr;

        fn line(exe: &str, args: &[&str]) -> String {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            let wide = command_line(OsStr::new(exe), &args).unwrap();
            assert_eq!(wide.last(), Some(&0));
            String::from_utf16(&wide[..wide.len() - 1]).unwrap()
        }

        #[test]
        fn command_line_quotes_like_std() {
            assert_eq!(line(r"C:\Program Files\codado.exe", &[]), r#""C:\Program Files\codado.exe""#);
            assert_eq!(
                line(r"C:\x\codado.exe", &["daemon", "--port", "4242", "--test-threads=1"]),
                r#""C:\x\codado.exe" daemon --port 4242 --test-threads=1"#
            );
            assert_eq!(line("c.exe", &["", "a b", "tab\there", "ü"]), "\"c.exe\" \"\" \"a b\" \"tab\there\" ü");
            // Backslashes are literal unless they precede a quote.
            assert_eq!(line("c.exe", &[r"C:\dir\", r"C:\a dir\"]), r#""c.exe" C:\dir\ "C:\a dir\\""#);
            assert_eq!(line("c.exe", &[r#"say "hi""#, r#"a\"b"#]), r#""c.exe" "say \"hi\"" a\\\"b"#);
        }

        #[test]
        fn command_line_rejects_nul_and_quoted_program() {
            assert!(command_line(OsStr::new("c.exe"), &["a\0b".to_owned()]).is_err());
            assert!(command_line(OsStr::new("c\"x.exe"), &[]).is_err());
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::io;
    use std::path::Path;
    use std::process::{Child, Command, ExitStatus, Stdio};

    #[derive(Debug)]
    pub(super) struct Process(Child);

    impl Process {
        pub(super) fn id(&self) -> u32 {
            self.0.id()
        }

        pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.0.try_wait()
        }

        pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
            self.0.wait()
        }

        pub(super) fn kill(&mut self) -> io::Result<()> {
            self.0.kill()
        }
    }

    /// Only the null stdio reaches the child. Rust opens its own descriptors close-on-exec, but a
    /// parent can leak us others: Electron hands every process it spawns through Node about a
    /// hundred (Chromium's sockets, its cache files, the test runner's pipes), and a daemon started
    /// by the desktop app would hold them for life. The child marks everything from 3 up
    /// close-on-exec before it execs.
    pub(super) fn spawn_detached(exe: &Path, args: &[String]) -> io::Result<Process> {
        let mut cmd = Command::new(exe);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(dir) = super::working_dir() {
            cmd.current_dir(dir);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
            // SAFETY: runs in the forked child before exec and makes only async-signal-safe calls
            // (close_range, getrlimit, fcntl); it allocates nothing and takes no lock.
            unsafe {
                cmd.pre_exec(|| {
                    cloexec_from(3);
                    Ok(())
                });
            }
        }
        cmd.spawn().map(Process)
    }

    /// Marks every descriptor from `first` up close-on-exec. Async-signal-safe.
    #[cfg(unix)]
    fn cloexec_from(first: libc::c_int) {
        // Linux 5.11+: one close_range(CLOSE_RANGE_CLOEXEC). A raw syscall, so the binary needs no
        // newer glibc; an older kernel answers ENOSYS or EINVAL and the loop below does it.
        #[cfg(target_os = "linux")]
        {
            // SAFETY: a plain syscall with integer arguments.
            let r = unsafe { libc::syscall(libc::SYS_close_range, first as libc::c_uint, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_uint) };
            if r == 0 {
                return;
            }
        }
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: getrlimit writes the local struct; fcntl takes integers and fails with EBADF on
        // a descriptor that is not open.
        let end = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 { limit.rlim_cur.min(65_536) as libc::c_int } else { 1024 };
        for fd in first..end {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
                unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
            }
        }
    }
}
