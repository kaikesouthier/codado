//! Windows: programs named `ssh.exe`, `scp.exe`, `plink.exe` and `pscp.exe` for PowerShell, cmd and
//! everything that starts programs by name there. A script would not do: these shells run `.exe`
//! files themselves, with exact arguments, binary pipes and exit codes, and a batch file in between
//! would change all three. Each is a second name (hard link) of the codado program.

use crate::putty::{Store, munge};
use crate::shim;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::System::Environment::GetCommandLineW;
use windows_sys::Win32::System::JobObjects as job;
use windows_sys::Win32::System::Registry as reg;
use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;

pub const NAMES: [&str; 4] = ["ssh", "scp", "plink", "pscp"];
/// The folder inside the one with the POSIX scripts.
pub const DIR: &str = "win";
/// One with PuTTY's programs only, for Git Bash. Its own `ssh.exe` is handed paths as they are
/// typed; Bash would translate them for ours (`ls /etc` too).
pub const PUTTY_DIR: &str = "putty";

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Makes the programs in `dir`, each only when the real one is there to be found: a name that
/// answers although nothing is installed would mislead.
pub fn install(dir: &Path, names: &[&str], codado: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(shim::MARK), "")?;
    // What an earlier daemon could not delete because it still ran.
    for old in std::fs::read_dir(dir)?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("old-")) {
        let _ = std::fs::remove_file(old.path());
    }
    let mut made: Option<PathBuf> = None;
    for name in names {
        let file = dir.join(format!("{name}.exe"));
        if next_on_path(name, dir).is_none() {
            clear(&file, dir, name);
            continue;
        }
        if !same(&file, codado) {
            clear(&file, dir, name);
            // On another drive only a copy will do: one, which the other names then share.
            let from = made.as_deref().unwrap_or(codado);
            if std::fs::hard_link(from, &file).is_err() && std::fs::hard_link(codado, &file).is_err() {
                std::fs::copy(codado, &file)?;
            }
        }
        made = Some(file);
    }
    Ok(())
}

/// A link, or a copy, of the program as it is now.
fn same(a: &Path, b: &Path) -> bool {
    let about = |p: &Path| std::fs::metadata(p).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
    about(a).is_some_and(|x| Some(x) == about(b))
}

/// A running program cannot be deleted, but renamed.
fn clear(file: &Path, dir: &Path, name: &str) {
    if file.exists() && std::fs::remove_file(file).is_err() {
        let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_nanos());
        let _ = std::fs::rename(file, dir.join(format!("old-{name}-{now}.exe")));
    }
}

/// The program a shell would have found without us. `None` also when that is a script of the
/// person's own, which then stays the one that runs.
fn next_on_path(name: &str, own: &Path) -> Option<PathBuf> {
    let own = own.canonicalize().ok();
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        if dir.as_os_str().is_empty() || dir.join(shim::MARK).exists() || (own.is_some() && dir.canonicalize().ok() == own) {
            continue;
        }
        let exe = dir.join(format!("{name}.exe"));
        if ["com", "bat", "cmd", "ps1"].iter().any(|e| dir.join(format!("{name}.{e}")).is_file()) && !exe.is_file() {
            return None;
        }
        if exe.is_file() {
            return Some(exe);
        }
    }
    None
}

fn path_without(own: &Path) -> Option<OsString> {
    let own = own.canonicalize().ok();
    std::env::join_paths(std::env::split_paths(&std::env::var_os("PATH")?).filter(|d| !d.join(shim::MARK).exists() && (own.is_none() || d.canonicalize().ok() != own))).ok()
}

/// Runs as the program this one is named after. `None`: it goes by its own name.
pub fn by_name() -> Option<i32> {
    let me = std::env::current_exe().ok()?;
    let name = me.file_stem()?.to_str()?.to_ascii_lowercase();
    if !NAMES.contains(&name.as_str()) {
        return None;
    }
    let dir = me.parent()?;
    let Some(real) = next_on_path(&name, dir) else {
        eprintln!("{name}: command not found");
        return Some(127);
    };
    let tail = command_line();
    let mut args = std::env::args_os();
    let called = args.next().filter(|n| !n.to_string_lossy().contains(['/', '\\', ':'])).and_then(|n| Some((n, path_without(dir)?)));
    let real = shim::Real { program: real, given: args.collect(), line: Some(tail.clone()), called };
    Some(match name.as_str() {
        "scp" => {
            // The real scp, with its connections made by the ssh next to this program.
            let mut line = OsString::from(format!("-S \"{}\" ", dir.join("ssh.exe").display().to_string().replace('\\', "/")));
            line.push(tail);
            shim::Real { line: Some(line), ..real }.run(true)
        }
        // Git's ssh would change these words before it read them.
        "ssh" if changes_words(&real.program, &tail) => real.run(false),
        "ssh" => shim::ssh(&real),
        "plink" => shim::plink(&real),
        _ => shim::pscp(&real),
    })
}

/// The command line after the program's name, exactly as it was given.
fn command_line() -> OsString {
    // SAFETY: the system's own string for this process, ended by a zero.
    let all = unsafe {
        let p = GetCommandLineW();
        let n = (0..).take_while(|i| *p.add(*i) != 0).count();
        std::slice::from_raw_parts(p, n)
    };
    OsString::from_wide(after_name(all))
}

fn after_name(line: &[u16]) -> &[u16] {
    let space = |c: &u16| *c == u16::from(b' ') || *c == u16::from(b'\t');
    let mut quoted = false;
    let end = line
        .iter()
        .position(|c| {
            quoted ^= *c == u16::from(b'"');
            !quoted && space(c)
        })
        .unwrap_or(line.len());
    let rest = &line[end..];
    &rest[rest.iter().take_while(|c| space(c)).count()..]
}

/// Programs built on Cygwin (Git's) expand patterns and take quotes away in the words they get from
/// a Windows program, outside double quotes, and have rules of their own for `\\`, `""` and a `\"`
/// outside quotes.
pub(crate) fn changes_words(program: &Path, line: &OsStr) -> bool {
    if !crate::config::cygwin(program) {
        return false;
    }
    let text = line.to_string_lossy();
    if text.contains("\\\\") || text.contains("\"\"") {
        return true;
    }
    let (mut quoted, mut slash) = (false, false);
    // In this word: a quote, and a backslash outside quotes, which it then takes away.
    let (mut quotes, mut loose) = (false, false);
    text.chars().any(|c| {
        let literal = c == '"' && slash;
        slash = c == '\\';
        if literal {
            return !quoted;
        }
        quoted ^= c == '"';
        if !quoted && matches!(c, ' ' | '\t') {
            (quotes, loose) = (false, false);
        }
        quotes |= c == '"';
        loose |= !quoted && slash;
        (quotes && loose) || !quoted && matches!(c, '*' | '?' | '[' | '{' | '}' | '(' | ')' | '\'' | '~')
    }) || line.to_string_lossy().split_whitespace().any(|w| w.starts_with(['@', '"']) && w.trim_start_matches('"').starts_with('@'))
}

/// Ends the real program with the stand-in, should somebody end that: whoever stops a tunnel knows
/// only the process they started.
pub struct Leash(OwnedHandle);

impl Leash {
    pub fn tie(child: RawHandle) -> Option<Self> {
        // SAFETY: plain calls on a job this function owns and a process handle the caller holds.
        unsafe {
            let h = job::CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return None;
            }
            let leash = Self(OwnedHandle::from_raw_handle(h as RawHandle));
            leash.limit(job::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE);
            (job::AssignProcessToJobObject(h, child as HANDLE) != 0).then_some(leash)
        }
    }

    fn limit(&self, flags: u32) {
        // SAFETY: a zeroed structure is a valid one, and its size is given.
        unsafe {
            let mut info: job::JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = flags;
            job::SetInformationJobObject(
                self.0.as_raw_handle() as HANDLE,
                job::JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            );
        }
    }

    /// It ended by itself: what it left running (`ssh -f`) may stay.
    pub fn release(self) {
        self.limit(0);
    }
}

/// Whether Pageant runs and has keys. `true` also when it does not say (before version 0.75).
pub fn pageant_has_keys() -> bool {
    let name = wide("Pageant");
    // SAFETY: two strings ended by zeros.
    if unsafe { FindWindowW(name.as_ptr(), name.as_ptr()) }.is_null() {
        return false;
    }
    let pipes = crate::pscp::pipes("pageant", "Pageant");
    let mut there = pipes.iter().map(Path::new).filter(|p| p.exists()).peekable();
    there.peek().is_none() || there.any(crate::agent::has_keys)
}

/// A command line taken apart by Windows' own rules.
#[cfg(test)]
pub(crate) fn words(line: &str) -> Vec<String> {
    let line = wide(format!("x {line}"));
    let mut n = 0;
    // SAFETY: a string ended by a zero; the list has `n` strings of the same kind.
    unsafe {
        let all = windows_sys::Win32::UI::Shell::CommandLineToArgvW(line.as_ptr(), &mut n);
        (1..n as usize).map(|i| String::from_utf16_lossy(std::slice::from_raw_parts(*all.add(i), (0..).take_while(|c| *(*all.add(i)).add(*c) != 0).count()))).collect()
    }
}

/// PuTTY's part of the registry, as this process sees it: the same view the real program gets, also
/// where an app has a copy of its own.
pub struct Registry {
    root: reg::HKEY,
}

const PUTTY: &str = "Software\\SimonTatham\\PuTTY";

impl Registry {
    pub fn user() -> Self {
        Self { root: reg::HKEY_CURRENT_USER }
    }

    fn get(&self, key: &str, name: &str, kind: u32) -> Option<Vec<u8>> {
        let (key, name) = (wide(format!("{PUTTY}\\{key}")), wide(name));
        let mut size = 0u32;
        // SAFETY: strings ended by zeros; the second call gets a buffer of the size the first told.
        unsafe {
            let ask = |buf: *mut u8, size: &mut u32| {
                reg::RegGetValueW(self.root, key.as_ptr(), name.as_ptr(), kind, std::ptr::null_mut(), buf.cast(), size) == ERROR_SUCCESS
            };
            if !ask(std::ptr::null_mut(), &mut size) {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            if !ask(buf.as_mut_ptr(), &mut size) {
                return None;
            }
            buf.truncate(size as usize);
            Some(buf)
        }
    }

    fn string(&self, key: &str, name: &str) -> Option<String> {
        let raw = self.get(key, name, reg::RRF_RT_REG_SZ)?;
        let units: Vec<u16> = raw.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|c| *c != 0).collect();
        String::from_utf16(&units).ok()
    }
}

impl Store for Registry {
    fn has_session(&self, name: &str) -> bool {
        let key = wide(format!("{PUTTY}\\Sessions\\{}", munge(name)));
        let mut h = std::ptr::null_mut();
        // SAFETY: a string ended by a zero, and a handle that is closed again.
        unsafe { reg::RegOpenKeyExW(self.root, key.as_ptr(), 0, reg::KEY_READ, &mut h) == ERROR_SUCCESS && reg::RegCloseKey(h) == ERROR_SUCCESS }
    }
    fn text(&self, session: &str, name: &str) -> Option<String> {
        self.string(&format!("Sessions\\{}", munge(session)), name)
    }
    fn number(&self, session: &str, name: &str) -> Option<u32> {
        let raw = self.get(&format!("Sessions\\{}", munge(session)), name, reg::RRF_RT_REG_DWORD)?;
        Some(u32::from_le_bytes(raw.try_into().ok()?))
    }
    fn host_key(&self, name: &str) -> Option<String> {
        self.string("SshHostKeys", name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rest(line: &str) -> String {
        String::from_utf16(after_name(&line.encode_utf16().collect::<Vec<_>>())).unwrap()
    }

    #[test]
    fn the_command_line_is_kept_as_it_is() {
        assert_eq!(rest(r#""C:\a b\ssh.exe"  h "x  \"y\"" *"#), r#"h "x  \"y\"" *"#);
        assert_eq!(rest("ssh h id"), "h id");
        assert_eq!(rest("ssh"), "");
    }

    #[test]
    fn words_gits_ssh_would_change_are_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join("ssh.exe");
        assert!(!changes_words(&ssh, OsStr::new("h ls *")));
        std::fs::write(dir.path().join("msys-2.0.dll"), "").unwrap();
        for (line, yes) in [("h ls *", true), (r#"h "ls *.txt 'a'""#, false), ("h 'a b'", true), ("h @list", true), (r#"h "@list""#, true), (r"-i C:\k -p 22 h id", false)] {
            assert_eq!(changes_words(&ssh, OsStr::new(line)), yes, "{line}");
        }
    }

    /// A registry of the test's own (a hive in a file): the person's is never written to.
    #[test]
    fn puttys_registry_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = wide(dir.path().join("hive"));
        unsafe {
            let mut root = std::ptr::null_mut();
            assert_eq!(reg::RegLoadAppKeyW(file.as_ptr(), &mut root, reg::KEY_ALL_ACCESS, 0, 0), ERROR_SUCCESS);
            let set = |key: &str, name: &str, kind: u32, data: &[u8]| {
                let (key, name) = (wide(format!("{PUTTY}\\{key}")), wide(name));
                assert_eq!(reg::RegSetKeyValueW(root, key.as_ptr(), name.as_ptr(), kind, data.as_ptr().cast(), data.len() as u32), ERROR_SUCCESS);
            };
            let text = |s: &str| wide(s).iter().flat_map(|u| u.to_le_bytes()).collect::<Vec<u8>>();
            set("Sessions\\my%20web", "HostName", reg::REG_SZ, &text("me@10.0.0.9"));
            set("Sessions\\my%20web", "PortNumber", reg::REG_DWORD, &2200u32.to_le_bytes());
            set("SshHostKeys", "ssh-ed25519@2200:10.0.0.9", reg::REG_SZ, &text("0x1,0x2"));
            let r = Registry { root };
            assert!(r.has_session("my web") && !r.has_session("other"));
            assert_eq!(r.text("my web", "HostName").as_deref(), Some("me@10.0.0.9"));
            assert_eq!((r.number("my web", "PortNumber"), r.number("my web", "HostName")), (Some(2200), None));
            assert_eq!(r.host_key("ssh-ed25519@2200:10.0.0.9").as_deref(), Some("0x1,0x2"));
            assert_eq!(r.host_key("rsa2@2200:10.0.0.9"), None);
            reg::RegCloseKey(root);
        }
    }
}
