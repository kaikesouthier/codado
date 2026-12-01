//! Terminal capability checks.

use std::io::{self, IsTerminal};

/// Whether stdout and stderr end up in the same place: one terminal, or one file or pipe (as with
/// `2>&1`). Their output then interleaves and must be laid out so the two never glue together.
pub fn stdout_stderr_shared() -> bool {
    if io::stdout().is_terminal() && io::stderr().is_terminal() {
        return true;
    }
    same_object(&io::stdout(), &io::stderr())
}

#[cfg(windows)]
fn same_object(a: &impl std::os::windows::io::AsRawHandle, b: &impl std::os::windows::io::AsRawHandle) -> bool {
    use windows_sys::Win32::Foundation::{CompareObjectHandles, HANDLE, INVALID_HANDLE_VALUE};
    let (a, b) = (a.as_raw_handle() as HANDLE, b.as_raw_handle() as HANDLE);
    if [a, b].iter().any(|h| h.is_null() || *h == INVALID_HANDLE_VALUE) {
        return false;
    }
    // SAFETY: both are this process's standard handles; the call only compares the kernel
    // objects they refer to (a `2>&1` duplicate refers to the same file or pipe object).
    unsafe { CompareObjectHandles(a, b) != 0 }
}

#[cfg(unix)]
fn same_object(a: &impl std::os::fd::AsFd, b: &impl std::os::fd::AsFd) -> bool {
    use std::os::unix::fs::MetadataExt;
    let meta = |fd: std::os::fd::BorrowedFd<'_>| {
        let file = std::fs::File::from(fd.try_clone_to_owned().ok()?);
        file.metadata().ok()
    };
    match (meta(a.as_fd()), meta(b.as_fd())) {
        (Some(x), Some(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(not(any(windows, unix)))]
fn same_object<A, B>(_a: &A, _b: &B) -> bool {
    false
}

/// Whether ANSI styling may be written to stderr: it is a terminal, `NO_COLOR` is unset, and (on
/// Windows) virtual-terminal processing could be enabled for the console.
pub fn stderr_color() -> bool {
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    if !io::stderr().is_terminal() {
        return false;
    }
    enable_vt(&io::stderr())
}

#[cfg(windows)]
fn enable_vt(stream: &impl std::os::windows::io::AsRawHandle) -> bool {
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode,
    };
    let handle = stream.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    let mut mode: CONSOLE_MODE = 0;
    // SAFETY: `handle` is this process's stderr console handle; the calls only query/update its mode.
    unsafe {
        if GetConsoleMode(handle, &mut mode) == 0 {
            return false;
        }
        mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
            || SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

#[cfg(not(windows))]
fn enable_vt<T>(_stream: &T) -> bool {
    true
}
