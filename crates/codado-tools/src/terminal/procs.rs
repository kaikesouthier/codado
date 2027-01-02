//! Whether a shell runs a program right now.

use crate::shell::ShellKind;

/// (pid, parent, lower-case name) of every process.
#[cfg(windows)]
fn processes() -> Vec<(u32, u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    let mut out = Vec::new();
    // SAFETY: the entry's size is set as the API asks, and the snapshot is closed below.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut e);
        while more != 0 {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase()));
            more = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

#[cfg(target_os = "linux")]
fn processes() -> Vec<(u32, u32, String)> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|d| {
            let pid: u32 = d.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(d.path().join("stat")).ok()?;
            // `pid (name) state ppid …`; the name may hold spaces and brackets.
            let (head, rest) = stat.rsplit_once(')')?;
            let mut f = rest.split_whitespace();
            let (state, parent) = (f.next()?, f.next()?.parse().ok()?);
            (state != "Z").then(|| (pid, parent, head.split_once('(').map_or_else(String::new, |(_, n)| n.to_lowercase())))
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn processes() -> Vec<(u32, u32, String)> {
    Vec::new()
}

pub(super) fn has_children(shell: u32, kind: ShellKind) -> bool {
    runs_something(&processes(), shell, kind)
}

fn runs_something(all: &[(u32, u32, String)], shell: u32, kind: ShellKind) -> bool {
    let children = |of: u32| all.iter().filter(move |(pid, parent, name)| *parent == of && *pid != of && name != "conhost.exe");
    if cfg!(windows) && matches!(kind, ShellKind::Bash | ShellKind::Sh) {
        // Git's `bin\bash.exe` only starts the real one, and waits.
        let mut inner = children(shell);
        return match (inner.next(), inner.next()) {
            (Some((pid, _, name)), None) if name == "bash.exe" => children(*pid).next().is_some(),
            (None, _) => false,
            _ => true,
        };
    }
    children(shell).next().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_with_a_program_is_busy() {
        let p = |a: &[(u32, u32, &str)]| a.iter().map(|(x, y, n)| (*x, *y, (*n).to_owned())).collect::<Vec<_>>();
        let ps = ShellKind::WindowsPowerShell;
        assert!(!runs_something(&p(&[(10, 1, "powershell.exe"), (11, 10, "conhost.exe"), (12, 1, "node.exe")]), 10, ps));
        assert!(runs_something(&p(&[(10, 1, "powershell.exe"), (12, 10, "node.exe")]), 10, ps));
        if cfg!(windows) {
            let git = p(&[(10, 1, "bash.exe"), (11, 10, "bash.exe")]);
            assert!(!runs_something(&git, 10, ShellKind::Bash), "the launcher and its shell");
            let mut busy = git.clone();
            busy.push((12, 11, "sleep.exe".into()));
            assert!(runs_something(&busy, 10, ShellKind::Bash));
        }
    }
}
