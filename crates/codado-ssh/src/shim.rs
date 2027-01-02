//! The stand-in: what runs when an agent types `ssh`. Small and blocking; it holds no key and
//! decides nothing but "for us" or "for the real ssh".

use crate::args::PasswordFrom;
use crate::secret::Secret;
use crate::wire::{self, Hello, frame};
use crate::{ENV, args};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

/// A file with this name marks a folder with stand-ins, whichever codado made it: two that took each
/// other's for the real programs would call each other without end.
pub(crate) const MARK: &str = ".codado-ssh";

/// The program a stand-in stands for, and what it was given.
pub(crate) struct Real {
    pub program: PathBuf,
    pub given: Vec<OsString>,
    /// The same as Windows handed it over, for a program that takes it apart in its own way.
    pub line: Option<OsString>,
    /// The name it was called by, which it may repeat in its messages, and the `PATH` on which that
    /// name is the real program.
    pub called: Option<(OsString, OsString)>,
}

/// Runs as `ssh` or `sshpass`: what our scripts start. `args`: the real program, then the command.
/// `None`: not one of the names.
pub fn run(name: &str, args: Vec<OsString>) -> Option<ExitCode> {
    let mut args = args.into_iter();
    let real = |program: Option<OsString>, args: std::vec::IntoIter<OsString>| {
        Some(Real { program: PathBuf::from(program?), given: args.collect(), line: None, called: None })
    };
    Some(exit(match name {
        "ssh-stand-in" => ssh(&real(args.next(), args)?),
        "sshpass-stand-in" => {
            let program = PathBuf::from(args.next()?);
            sshpass(&program, &real(args.next(), args)?)
        }
        _ => return None,
    }))
}

impl Real {
    fn words(&self) -> Option<Vec<String>> {
        self.given.iter().map(|a| a.to_str().map(str::to_owned)).collect()
    }

    /// This program with other arguments.
    #[cfg(windows)]
    pub fn command(&self, args: &[String]) -> Command {
        let mut c = plain(&self.program);
        pass(&mut c, &args.iter().map(OsString::from).collect::<Vec<_>>(), crate::config::cygwin(&self.program));
        c
    }

    /// Does what would have happened without us. `shares`: the programs it starts may ask the daemon.
    pub fn run(&self, shares: bool) -> i32 {
        let mut c = match &self.called {
            Some((name, path)) => {
                let mut c = Command::new(name);
                c.env("PATH", path);
                c
            }
            None => Command::new(&self.program),
        };
        if !shares {
            private(&mut c);
        }
        match &self.line {
            #[cfg(windows)]
            Some(line) => drop(std::os::windows::process::CommandExt::raw_arg(&mut c, line)),
            _ => pass(&mut c, &self.given, crate::config::cygwin(&self.program)),
        }
        let name = self.program.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let failed = |e: std::io::Error| {
            eprintln!("{name}: {}: {e}", self.program.display());
            255
        };
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            failed(c.exec())
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            // ERROR_BAD_EXE_FORMAT: in Git Bash the real one can be a script.
            let started = match c.spawn() {
                Err(e) if e.raw_os_error() == Some(193) => {
                    let script = self.program.to_string_lossy().replace('\\', "/");
                    let mut sh = plain(Path::new("sh"));
                    pass(&mut sh, &[&[OsString::from(script)], &self.given[..]].concat(), true);
                    sh.spawn()
                }
                other => other,
            };
            let mut child = match started {
                Ok(c) => c,
                Err(e) => return failed(e),
            };
            let leash = crate::win::Leash::tie(child.as_raw_handle());
            let code = child.wait().map_or_else(failed, |s| s.code().unwrap_or(255));
            if let Some(l) = leash {
                l.release();
            }
            code
        }
    }
}

/// Whose manners to use when something goes wrong.
#[derive(Clone, Copy, PartialEq)]
enum Like {
    Ssh,
    Sshpass,
    #[cfg_attr(not(windows), allow(dead_code))]
    Plink,
}

pub(crate) fn ssh(real: &Real) -> i32 {
    real.words()
        .and_then(|w| {
            let p = args::parse(&w)?;
            let hello = hello(&p, &real.program);
            shared(&real.program, hello, None, p.no_stdin, Like::Ssh)
        })
        .unwrap_or_else(|| real.run(false))
}

fn hello(p: &args::Parsed, program: &Path) -> Hello {
    Hello {
        target: p.target.clone(),
        command: p.command.clone(),
        subsystem: p.subsystem,
        program: program.to_string_lossy().into_owned(),
        cwd: std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
        agent: !p.target.iter().any(|o| o.to_ascii_lowercase().replace([' ', '='], "") == "identitiesonlyyes") && crate::agent::of_ssh(program),
        ..Hello::default()
    }
}

/// `ssh`: the real one that `sshpass` would start.
fn sshpass(program: &Path, given: &Real) -> i32 {
    // Here the first word is the real ssh and the rest is what sshpass got.
    let (ssh, real) = (&given.program, Real { program: program.to_owned(), given: given.given.clone(), line: None, called: None });
    real.words()
        .and_then(|w| {
            let (from, p) = args::parse_sshpass(&w)?;
            let password = match from {
                PasswordFrom::Env => std::env::var("SSHPASS").ok()?.into_bytes(),
                PasswordFrom::File(f) => crate::putty::first_line(&crate::config::locate(&f, Path::new(""), ssh)?)?,
            };
            shared(ssh, hello(&p, ssh), Secret::new(password), p.no_stdin, Like::Sshpass)
        })
        .unwrap_or_else(|| real.run(false))
}

#[cfg(windows)]
pub(crate) fn plink(real: &Real) -> i32 {
    real.words()
        .and_then(|w| {
            let p = crate::putty::plink(&w)?;
            let (hello, password) = putty_hello(p.line)?;
            shared(&real.program, Hello { command: p.command, ..hello }, password, false, Like::Plink)
        })
        .unwrap_or_else(|| real.run(false))
}

#[cfg(windows)]
pub(crate) fn pscp(real: &Real) -> i32 {
    let go = || {
        let mut p = crate::putty::pscp(&real.words()?)?;
        let (hello, password) = putty_hello(std::mem::take(&mut p.line))?;
        let hello = Hello { command: "sftp".to_owned(), subsystem: true, confirm: true, ..hello };
        match begin(&real.program, hello, password, Like::Plink)? {
            Begun::Runs(s) => crate::pscp::run(real, &p, s),
            Begun::Over(code) => Some(code),
        }
    };
    go().unwrap_or_else(|| real.run(false))
}

/// `None` also where a person could be asked something: they answer the real program.
#[cfg(windows)]
fn putty_hello(mut line: crate::putty::Line) -> Option<(Hello, Option<Secret>)> {
    use std::io::IsTerminal;
    // PuTTY's own variable, for another protocol than SSH.
    let other = std::env::var_os("PLINK_PROTOCOL").is_some_and(|p| p != "ssh");
    if other || (!line.batch && std::io::stdin().is_terminal()) {
        return None;
    }
    let (direct, agent) = line.resolve(&crate::win::Registry::user())?;
    let agent = agent && crate::win::pageant_has_keys();
    // With a key file named, PuTTY uses no other from Pageant; otherwise those come first.
    if agent && direct.keys.is_empty() {
        return None;
    }
    let password = match line.password.take() {
        Some(p) => Some(Secret::new(p)?),
        None => None,
    };
    Some((Hello { direct: Some(direct), agent, ..Hello::default() }, password))
}

pub(crate) fn plain(program: &Path) -> Command {
    let mut c = Command::new(program);
    private(&mut c);
    c
}

/// Takes away what is meant for this program only.
fn private(c: &mut Command) {
    c.env_remove(ENV);
    // Our scripts set these, and say what they were.
    for (ours, theirs) in [("CODADO_ARG_CONV", "MSYS2_ARG_CONV_EXCL"), ("CODADO_ENV_CONV", "MSYS2_ENV_CONV_EXCL")] {
        match std::env::var_os(ours) {
            Some(was) if was.is_empty() => drop(c.env_remove(theirs)),
            Some(was) => drop(c.env(theirs, was)),
            None => {}
        }
        c.env_remove(ours);
    }
}

/// Every argument in quotes: Rust quotes only those with spaces, and a program built on Cygwin
/// (`cygwin`: Git's ssh) expands `*` in the others. In quotes that one also takes every backslash
/// for the first half of a pair, where others do so only before a quote.
#[cfg(windows)]
fn pass(c: &mut Command, args: &[OsString], cygwin: bool) {
    use std::os::windows::process::CommandExt;
    for a in args {
        let Some(s) = a.to_str() else {
            c.arg(a);
            continue;
        };
        let mut q = String::from("\"");
        let mut slashes = 0;
        for ch in s.chars() {
            match ch {
                '\\' => slashes += 1,
                '"' => {
                    q.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                    slashes = 0;
                    q.push('"');
                    continue;
                }
                _ => {
                    q.extend(std::iter::repeat_n('\\', if cygwin { slashes * 2 } else { slashes }));
                    slashes = 0;
                    q.push(ch);
                    continue;
                }
            }
        }
        q.extend(std::iter::repeat_n('\\', slashes * 2));
        q.push('"');
        c.raw_arg(q);
    }
}

#[cfg(not(windows))]
fn pass(c: &mut Command, args: &[OsString], _cygwin: bool) {
    c.args(args);
}

/// Ends with the whole code: Windows programs use more than a byte of it.
#[cfg(windows)]
fn exit(code: i32) -> ExitCode {
    std::process::exit(code)
}

#[cfg(not(windows))]
fn exit(code: i32) -> ExitCode {
    ExitCode::from(code.clamp(0, 255) as u8)
}

fn read(s: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    s.read_exact(&mut head)?;
    let mut data = vec![0; wire::length(&head)?];
    s.read_exact(&mut data)?;
    Ok((head[0], data))
}

enum Begun {
    /// The command runs at the other end of this.
    Runs(TcpStream),
    /// The server said no; the message is out.
    Over(i32),
}

/// `None`: nothing ran, use the real program.
fn begin(ssh: &Path, hello: Hello, password: Option<Secret>, like: Like) -> Option<Begun> {
    let at = std::env::var(ENV).ok()?;
    let (addr, secret) = at.split_once('/')?;
    let addr: std::net::SocketAddr = addr.parse().ok().filter(|a: &std::net::SocketAddr| a.ip().is_loopback())?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    s.set_nodelay(true).ok()?;
    // The port may be another program's by now: nothing is said to one that does not know the secret.
    let challenge = crate::secret::random()?;
    s.write_all(&frame(wire::CHALLENGE, &challenge)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let (wire::PROOF, proof) = read(&mut s).ok()? else { return None };
    if !wire::same(&proof, &wire::proof(secret, &challenge)) {
        return None;
    }
    s.set_read_timeout(None).ok()?;
    // What `ssh -G` may be asked: about this command, then about the jump host its answer names.
    let mut expected = Some(hello.target.clone());
    let target = hello.target.clone();
    let hello = Hello { secret: secret.to_owned(), password: password.is_some(), ..hello };
    let hello = serde_json::to_vec(&hello).ok().filter(|h| h.len() <= wire::MAX_FRAME)?;
    s.write_all(&frame(wire::HELLO, &hello)).ok()?;
    if let Some(p) = password {
        s.write_all(&zeroize::Zeroizing::new(frame(wire::PASSWORD, p.reveal().as_bytes()))).ok()?;
    }
    loop {
        match read(&mut s).ok()? {
            (wire::NEED_CONFIG, about) => {
                let about: Vec<String> = serde_json::from_slice(&about).ok()?;
                if expected.take().as_ref() != Some(&about) {
                    return None;
                }
                let mut c = plain(ssh);
                let mut args: Vec<OsString> = vec!["-G".into()];
                args.extend(about.iter().map(OsString::from));
                pass(&mut c, &args, crate::config::cygwin(ssh));
                let out = c.stdin(Stdio::null()).stderr(Stdio::null()).output().ok().filter(|o| o.status.success())?;
                expected = String::from_utf8_lossy(&out.stdout).lines().find_map(|l| args_jump(l, &target));
                s.write_all(&frame(wire::CONFIG, &out.stdout)).ok()?;
            }
            (wire::NEED_ENV, names) => {
                let names: Vec<String> = serde_json::from_slice(&names).ok()?;
                let env = serde_json::to_vec(&variables(&names, crate::config::cygwin(ssh))?).ok()?;
                s.write_all(&frame(wire::ENV, &env)).ok()?;
            }
            (wire::STARTED, _) => return Some(Begun::Runs(s)),
            (wire::DENIED, text) => {
                let (paused, why) = text.split_first()?;
                let why = String::from_utf8_lossy(why);
                return Some(Begun::Over(denied(like, *paused == 1, &why)));
            }
            _ => return None,
        }
    }
}

fn args_jump(line: &str, target: &[String]) -> Option<Vec<String>> {
    args::jump(line.trim().strip_prefix("proxyjump ")?.trim(), target)
}

/// The variables `SendEnv` names. `None`: the real ssh would send something else.
fn variables(names: &[String], cygwin: bool) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (k, v) in std::env::vars_os() {
        let k = k.to_string_lossy();
        if !names.iter().any(|n| like(n.as_bytes(), k.as_bytes())) {
            continue;
        }
        // These have other values inside Git Bash.
        if cygwin && matches!(&*k, "PATH" | "HOME" | "TMP" | "TEMP" | "TMPDIR" | "LD_LIBRARY_PATH") || k.starts_with("CODADO_") {
            return None;
        }
        out.push((k.into_owned(), v.into_string().ok()?));
    }
    Some(out)
}

/// ssh's patterns: `*` and `?`.
fn like(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|n| like(rest, &name[n..])),
        Some((b'?', rest)) => !name.is_empty() && like(rest, &name[1..]),
        Some((c, rest)) => name.first() == Some(c) && like(rest, &name[1..]),
    }
}

/// As the real program says it, unless there is more to say.
fn denied(like: Like, paused: bool, why: &str) -> i32 {
    match like {
        Like::Sshpass if !paused => eprint!("Permission denied, please try again.\r\n"),
        Like::Plink if !paused => eprint!("Access denied\r\nFATAL ERROR: Configured password was not accepted\r\n"),
        _ => eprintln!("{why}"),
    }
    match like {
        Like::Ssh => 255,
        Like::Sshpass => 5,
        Like::Plink => 1,
    }
}

/// The exit code for a command that did not end by itself.
fn ended(like: Like, code: i32, how: &str) -> i32 {
    if like != Like::Plink || how.is_empty() {
        return code;
    }
    // PuTTY has no numbers for signals on Windows.
    if how == wire::LOST { 1 } else { 128 }
}

/// `None`: nothing ran, use the real program.
fn shared(ssh: &Path, hello: Hello, password: Option<Secret>, no_stdin: bool, like: Like) -> Option<i32> {
    let mut s = match begin(ssh, hello, password, like)? {
        Begun::Runs(s) => s,
        Begun::Over(code) => return Some(code),
    };
    // From here on the command runs; the real ssh would run it twice.
    let mut up = s.try_clone().ok()?;
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        if !no_stdin {
            loop {
                match std::io::stdin().lock().read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if up.write_all(&frame(wire::STDIN, &buf[..n])).is_err() {
                            return;
                        }
                    }
                }
            }
        }
        let _ = up.write_all(&frame(wire::STDIN_END, &[]));
    });
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    loop {
        match read(&mut s) {
            // Nobody reads any more (`| head`): stop, as ssh does.
            Ok((wire::STDOUT, d)) => {
                if out.write_all(&d).and_then(|()| out.flush()).is_err() {
                    return Some(255);
                }
            }
            Ok((wire::STDERR, d)) => {
                let _ = err.write_all(&d);
            }
            Ok((wire::EXIT, d)) => {
                let (code, how) = d.split_first_chunk::<4>().map_or((255, &[][..]), |(c, how)| (i32::from_le_bytes(*c), how));
                return Some(ended(like, code, &String::from_utf8_lossy(how)));
            }
            _ => {
                eprintln!("ssh: codado stopped while the command ran (it may have run in part).");
                return Some(ended(like, 255, wire::LOST));
            }
        }
    }
}

/// Writes the scripts named `ssh` and `scp` that shells find first. `codado` is the program that
/// answers to `ssh-stand-in`. Returns the folder for the front of `PATH`. In it, `pass` holds
/// `sshpass`, for shells that have a real one, and `win` the programs for Windows' own shells.
pub fn install(dir: &Path, codado: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let me = shell_path(codado).replace('\'', "'\\''");
    // The real one is the next of its name on PATH that is not codado's, this one's or another's.
    let find = format!(
        "find_real() {{ real=; IFS=:; for p in $PATH; do [ -e \"$p/{MARK}\" ] && continue; [ -x \"$p/$1\" ] && {{ real=\"$p/$1\"; break; }}; done; unset IFS; }}\n"
    );
    let missing = |name: &str| format!("[ -n \"$real\" ] || {{ echo \"{name}: command not found\" >&2; exit 127; }}\n");
    // On Windows the command line of our program is a Windows one. What does not survive that goes
    // to the real program from here: long lines (Windows takes 32,767 characters, and quoting may
    // double them). So does everything for a real program that is not one of this shell's, since the
    // shell translates paths for it. Neither arguments nor
    // variables are translated for ours, which puts the person's own settings back for the real one.
    let (fits, kin, raw) = if cfg!(windows) {
        (
            "fits() { [ ${#1} -lt 15000 ]; }\n",
            "kin() { [ -e \"${1%/*}/msys-2.0.dll\" ] || [ -e \"${1%/*}/cygwin1.dll\" ]; }\nw() { cygpath -w \"$1\"; }\n",
            "CODADO_ARG_CONV=\"$MSYS2_ARG_CONV_EXCL\" CODADO_ENV_CONV=\"$MSYS2_ENV_CONV_EXCL\" MSYS2_ARG_CONV_EXCL='*' MSYS2_ENV_CONV_EXCL='*' ",
        )
    } else {
        ("fits() { :; }\n", "kin() { :; }\nw() { echo \"$1\"; }\n", "")
    };
    let ssh = format!(
        "#!/bin/sh\n# codado: one connection per server for all agents; anything unusual goes to the real ssh.\n{find}{fits}{kin}find_real ssh\n{}\
         [ -n \"${ENV}\" ] && [ -x '{me}' ] && kin \"$real\" && fits \"$*\" || exec \"$real\" \"$@\"\n\
         {raw}exec '{me}' ssh-stand-in \"$(w \"$real\")\" \"$@\"\n",
        missing("ssh")
    );
    let scp = format!(
        "#!/bin/sh\n# codado: scp over the shared connection (see ssh next to this).\n{find}d=$(cd \"$(dirname \"$0\")\" && pwd)\nfind_real scp\n{}exec \"$real\" -S \"$d/ssh\" \"$@\"\n",
        missing("scp")
    );
    // -p becomes -e: a command line can be read by everybody on the computer, a variable cannot.
    // A password file is read here only when it is one: a pipe can be read once, by the real one.
    let sshpass = format!(
        "#!/bin/sh\n# codado: sshpass for ssh over the shared connection; anything else goes to the real one.\n{find}{fits}{kin}\
         find_real ssh; ssh=$real; find_real sshpass\n{}\
         [ -n \"${ENV}\" ] && [ -x '{me}' ] && [ -n \"$ssh\" ] && kin \"$ssh\" && {{ kin \"$real\" || [ ! -e \"$real.exe\" ]; }} && fits \"$*\" || exec \"$real\" \"$@\"\n\
         case \"$1\" in\n-p) [ $# -gt 1 ] || exec \"$real\" \"$@\"; SSHPASS=$2; export SSHPASS; shift 2; set -- -e \"$@\";;\n\
         -p?*) SSHPASS=${{1#-p}}; export SSHPASS; shift; set -- -e \"$@\";;\n-e) ;;\n-f) [ -f \"$2\" ] || exec \"$real\" \"$@\";;\n\
         -f*) [ -f \"${{1#-f}}\" ] || exec \"$real\" \"$@\";;\n*) exec \"$real\" \"$@\";;\nesac\n\
         {raw}exec '{me}' sshpass-stand-in \"$(w \"$real\")\" \"$(w \"$ssh\")\" \"$@\"\n",
        missing("sshpass")
    );
    std::fs::create_dir_all(dir.join("pass"))?;
    for d in [dir.to_owned(), dir.join("pass")] {
        std::fs::write(d.join(MARK), "")?;
    }
    #[cfg(windows)]
    for (folder, names) in [(crate::win::DIR, &crate::win::NAMES[..]), (crate::win::PUTTY_DIR, &crate::win::NAMES[2..])] {
        if let Err(e) = crate::win::install(&dir.join(folder), names, codado) {
            tracing::warn!("no shared ssh outside Bash: {e}");
        }
    }
    for (name, text) in [("ssh", ssh), ("scp", scp), ("pass/sshpass", sshpass)] {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).is_ok_and(|t| t == text) {
            continue;
        }
        std::fs::write(&path, text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(dir.to_owned())
}

/// A path as a POSIX shell on this system writes it (`/c/Users/me`).
pub fn shell_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let b = s.as_bytes();
    if cfg!(windows) && b.len() > 2 && b[1] == b':' && b[2] == b'/' {
        return format!("/{}{}", (b[0] as char).to_ascii_lowercase(), &s[2..]);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_matched_as_ssh_does() {
        for (p, n, yes) in [("LC_*", "LC_ALL", true), ("LANG", "LANGUAGE", false), ("L?NG", "LANG", true), ("*", "X", true), ("LC_*", "LANG", false)] {
            assert_eq!(like(p.as_bytes(), n.as_bytes()), yes, "{p} {n}");
        }
    }

    /// Git's `printf` and Windows' own rules stand for the two kinds of programs.
    #[test]
    #[cfg(windows)]
    fn arguments_arrive_as_they_were_given() {
        use std::os::windows::process::CommandExt;
        let printf = Path::new(r"C:\Program Files\Git\usr\bin\printf.exe");
        if !printf.is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "from a file").unwrap();
        let out = |fill: &dyn Fn(&mut Command)| {
            let mut c = Command::new(printf);
            c.current_dir(dir.path()).creation_flags(0x0800_0000).arg("%s|");
            fill(&mut c);
            String::from_utf8(c.output().unwrap().stdout).unwrap()
        };
        let mut n = 7u32;
        let mut pick = |from: &[&str], most: u32| {
            let mut next = || {
                n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (n >> 16) % 32_768
            };
            (0..=next() % most).map(|_| from[next() as usize % from.len()]).collect::<String>()
        };
        let parts = ["\\", "\\", "\\\\", "\"", "'", " ", "a", "*", "?", "@a", "$x", "{a,b}", "~", "é", "\n", "%", "^", "(", "["];
        for _ in 0..40 {
            let words: Vec<OsString> = (0..12).map(|_| pick(&parts, 9).into()).collect();
            let expected: String = words.iter().map(|w| format!("{}|", w.to_str().unwrap())).collect();
            assert_eq!(out(&|c| pass(c, &words, true)), expected);
        }
        // A line from PowerShell or cmd that is not handed on must mean the same to both kinds.
        let parts = ["\\", "\"", "\"", "\\\"", " ", " ", "a", "b", "*", "'", "@a", "~", "\"a b\"", "C:\\x"];
        let mut same = 0;
        for _ in 0..400 {
            let line = pick(&parts, 9);
            if line.matches('"').count() % 2 == 1 || crate::win::changes_words(printf, line.as_ref()) {
                continue;
            }
            same += 1;
            let expected: String = crate::win::words(&line).iter().map(|w| format!("{w}|")).collect();
            let got = out(&|c| {
                c.raw_arg(&line);
            });
            assert_eq!(got, if expected.is_empty() { "|".to_owned() } else { expected }, "{line}");
        }
        assert!(same > 40, "{same}");
    }
}
