//! PuTTY's command lines (`plink`, `pscp`) and what PuTTY keeps in the registry: saved sessions and
//! the host keys it knows. Read, never written. Whatever is not understood is `None`: the real
//! program's.

use crate::wire::Direct;
use russh::keys::PublicKey;
use std::path::{Path, PathBuf};

/// What the options said. The password is the command line's own text or a file's first line.
#[derive(Default)]
pub struct Line {
    host: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    session: Option<String>,
    key: Option<String>,
    /// Keys the command accepts, whatever is on record.
    only_these: bool,
    host_keys: Vec<String>,
    fingerprints: Vec<String>,
    pub password: Option<Vec<u8>>,
    script: Option<String>,
    pub batch: bool,
    no_agent: bool,
    /// Options for `pscp` itself.
    keep: Vec<String>,
}

pub struct Plink {
    pub line: Line,
    pub command: String,
}

pub struct Pscp {
    pub line: Line,
    /// What the real `pscp` still gets, with `name` in place of the server.
    args: Vec<String>,
    files: Vec<String>,
    remote: usize,
}

/// PuTTY's storage, so that tests need no registry.
pub trait Store {
    fn has_session(&self, name: &str) -> bool;
    fn text(&self, session: &str, name: &str) -> Option<String>;
    fn number(&self, session: &str, name: &str) -> Option<u32>;
    fn host_key(&self, name: &str) -> Option<String>;
}

const DEFAULT: &str = "Default Settings";

/// One option at `args[i]` that both programs share. `Some(n)`: it took `n` words.
fn option(line: &mut Line, args: &[String], i: usize) -> Option<usize> {
    let value = || args.get(i + 1).cloned();
    match args[i].as_str() {
        // What is so here anyway.
        "-ssh" | "-2" | "-C" | "-x" | "-a" | "-T" => {}
        "-batch" => line.batch = true,
        "-noagent" => line.no_agent = true,
        "-P" => {
            line.port = Some(value()?.parse().ok().filter(|p| *p > 0)?);
            return Some(2);
        }
        "-l" => {
            line.user = Some(value()?);
            return Some(2);
        }
        "-i" => {
            line.key = Some(value()?);
            return Some(2);
        }
        "-load" => {
            line.session = Some(value()?);
            return Some(2);
        }
        "-pw" => {
            line.password = Some(value()?.into_bytes());
            return Some(2);
        }
        "-pwfile" => {
            line.password = Some(first_line(Path::new(&value().filter(|f| f != "-")?))?);
            return Some(2);
        }
        "-hostkey" => {
            line.only_these = true;
            host_key_option(line, &value()?)?;
            return Some(2);
        }
        _ => return None,
    }
    Some(1)
}

/// The first line of a password file, without its end. `None` also for an empty one, and for a pipe:
/// it can be read only once, by the real program.
pub(crate) fn first_line(file: &Path) -> Option<Vec<u8>> {
    if !std::fs::metadata(file).ok()?.is_file() {
        return None;
    }
    let mut all = zeroize::Zeroizing::new(std::fs::read(file).ok()?);
    let n = all.iter().position(|b| *b == b'\n').unwrap_or(all.len());
    all.truncate(n);
    if all.last() == Some(&b'\r') {
        all.pop();
    }
    (!all.is_empty()).then(|| all.to_vec())
}

/// `-hostkey`: a SHA-256 fingerprint or a whole key, with or without the words PuTTY shows before
/// it. An MD5 fingerprint is for the real program.
fn host_key_option(line: &mut Line, text: &str) -> Option<()> {
    let last = text.split_whitespace().last()?;
    if last.strip_prefix("SHA256:").is_some_and(|f| f.len() == 43) {
        line.fingerprints.push(last.to_owned());
        return Some(());
    }
    // The key's first field is its own kind: four bytes of length, then the name.
    let kind = ["ssh-ed25519", "ssh-rsa", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521"];
    let key = kind.iter().find_map(|k| PublicKey::from_openssh(&format!("{k} {last}")).ok())?;
    line.host_keys.push(key.to_openssh().ok()?);
    Some(())
}

pub fn plink(args: &[String]) -> Option<Plink> {
    let mut line = Line::default();
    let mut i = 0;
    while i < args.len() {
        if let Some(n) = option(&mut line, args, i) {
            i += n;
        } else if args[i] == "-m" {
            line.script = Some(args.get(i + 1)?.clone());
            i += 2;
        } else if args[i].starts_with('-') || args[i].is_empty() {
            return None;
        } else if line.host.is_none() && line.session.is_none() {
            line.host = Some(args[i].clone());
            i += 1;
        } else {
            break;
        }
    }
    let mut command = args[i..].join(" ");
    if let Some(file) = &line.script {
        if !command.is_empty() {
            return None;
        }
        command = std::fs::read_to_string(file).ok()?.replace("\r\n", "\n");
    }
    (!command.trim().is_empty()).then_some(Plink { line, command })
}

/// Where a word names a file on a server, the place of its colon. PuTTY's own rule: one letter
/// before the colon is a drive.
fn colon(word: &str) -> Option<usize> {
    if word.as_bytes().get(1) == Some(&b':') || word.starts_with([':', '[']) {
        return None;
    }
    let at = word.find([':', '/', '\\'])?;
    (word.as_bytes()[at] == b':').then_some(at)
}

pub fn pscp(args: &[String]) -> Option<Pscp> {
    let mut line = Line::default();
    let mut i = 0;
    let mut list = false;
    while i < args.len() && args[i].starts_with('-') {
        if let Some(n) = option(&mut line, args, i) {
            i += n;
            continue;
        }
        match args[i].as_str() {
            "-p" | "-q" | "-r" | "-unsafe" | "-sftp" => {}
            "-ls" => list = true,
            _ => return None,
        }
        line.keep.push(args[i].clone());
        i += 1;
    }
    let files = args[i..].to_vec();
    let far: Vec<usize> = (0..files.len()).filter(|n| colon(&files[*n]).is_some()).collect();
    let [remote] = far[..] else { return None };
    let fits = if list { files.len() == 1 } else { files.len() == 2 || (files.len() > 2 && remote == files.len() - 1) };
    if !fits || line.session.is_some() {
        return None;
    }
    line.host = Some(files[remote][..colon(&files[remote])?].to_owned());
    let mut keep = std::mem::take(&mut line.keep);
    if line.batch {
        keep.push("-batch".to_owned());
    }
    Some(Pscp { line, args: keep, files, remote })
}

impl Pscp {
    pub fn args_for(&self, user: &str, name: &str) -> Vec<String> {
        let mut out = self.args.clone();
        out.extend(["-share", "-P", "22", "-l", user].map(str::to_owned));
        for (n, f) in self.files.iter().enumerate() {
            out.push(if n == self.remote { format!("{name}{}", &f[colon(f).unwrap_or(0)..]) } else { f.clone() });
        }
        out
    }
}

/// Only what these settings say, when they ask for nothing that is not done here.
fn plain(store: &dyn Store, session: &str) -> bool {
    const EMPTY: &[&str] = &["RemoteCommand", "PortForwardings", "LogHost", "DetachedCertificate", "Environment", "SSHManualHostKeys"];
    const ZERO: &[&str] =
        &["ProxyMethod", "LogType", "AgentFwd", "X11Forward", "SshNoShell", "ConnectionSharing", "AddressFamily", "UserNameFromEnvironment"];
    store.text(session, "Protocol").is_none_or(|p| p == "ssh")
        && EMPTY.iter().all(|n| store.text(session, n).is_none_or(|v| v.is_empty()))
        && ZERO.iter().all(|n| store.number(session, n).unwrap_or(0) == 0)
}

fn split_user(host: &str) -> (Option<String>, String) {
    host.rsplit_once('@').map_or((None, host.to_owned()), |(u, h)| (Some(u.to_owned()), h.to_owned()))
}

impl Line {
    /// The destination, and whether a key agent plays a part.
    pub fn resolve(&self, store: &dyn Store) -> Option<(Direct, bool)> {
        let (named_user, named) = split_user(self.session.as_deref().or(self.host.as_deref())?);
        let saved = store.has_session(&named) && store.text(&named, "HostName").is_some_and(|h| !h.trim().is_empty());
        if self.session.is_some() && (!saved || named_user.is_some() || self.host.is_some()) {
            return None;
        }
        // A session's name after `user@`: which of the two users counts is PuTTY's to say.
        if saved && named_user.is_some() {
            return None;
        }
        let from = if saved { named.as_str() } else { DEFAULT };
        if !plain(store, from) {
            return None;
        }
        let text = |n: &str| store.text(from, n).filter(|v| !v.is_empty());
        let (saved_user, host) = if saved { split_user(text("HostName")?.trim()) } else { (None, named.clone()) };
        if host.is_empty() || host.contains([':', '[', ']', ' ', '/', '\\']) {
            return None;
        }
        let user = match (&self.user, named_user.or(saved_user)) {
            (Some(a), Some(b)) if *a != b => return None,
            (Some(a), _) => a.clone(),
            (None, Some(b)) => b,
            (None, None) => text("UserName")?,
        };
        let port = match self.port {
            Some(p) => p,
            None => u16::try_from(store.number(from, "PortNumber").unwrap_or(22)).ok()?,
        };
        let keys = match self.key.clone().or_else(|| text("PublicKeyFile")) {
            None => Vec::new(),
            Some(file) => vec![ppk(&file)?],
        };
        if user.is_empty() || (keys.is_empty() && self.password.is_none()) {
            return None;
        }
        let host_keys = if self.only_these { self.host_keys.clone() } else { on_record(store, &host, port) };
        let agent = !self.no_agent && store.number(from, "TryAgent").unwrap_or(1) != 0;
        Some((Direct { host, port, user, keys, host_keys, fingerprints: self.fingerprints.clone() }, agent))
    }
}

/// A key in PuTTY's own form; the real program says what it thinks of any other.
fn ppk(file: &str) -> Option<PathBuf> {
    let path = std::path::absolute(file).ok()?;
    let text = zeroize::Zeroizing::new(std::fs::read(&path).ok()?);
    text.starts_with(b"PuTTY-User-Key-File-").then_some(path)
}

/// A name as PuTTY writes it in the registry.
pub fn munge(name: &str) -> String {
    let mut out = String::new();
    for (i, b) in name.bytes().enumerate() {
        if matches!(b, b' ' | b'\\' | b'*' | b'?' | b'%') || !(b' '..=b'~').contains(&b) || (b == b'.' && i == 0) {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

fn on_record(store: &dyn Store, host: &str, port: u16) -> Vec<String> {
    ["ssh-ed25519", "rsa2", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521"]
        .iter()
        .filter_map(|kind| decode(kind, &store.host_key(&format!("{kind}@{port}:{}", munge(host)))?))
        .collect()
}

fn hex(number: &str) -> Option<Vec<u8>> {
    let digits = number.trim().strip_prefix("0x")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let even = if digits.len() % 2 == 1 { format!("0{digits}") } else { digits.to_owned() };
    let mut out: Vec<u8> = (0..even.len()).step_by(2).map(|i| u8::from_str_radix(&even[i..i + 2], 16)).collect::<Result<_, _>>().ok()?;
    let zeros = out.iter().take_while(|b| **b == 0).count();
    out.drain(..zeros);
    Some(out)
}

fn padded(number: &str, size: usize) -> Option<Vec<u8>> {
    let n = hex(number)?;
    let mut out = vec![0; size.checked_sub(n.len())?];
    out.extend(n);
    Some(out)
}

/// PuTTY's text for a host key, as OpenSSH writes it. It keeps the numbers of a key, in hex: a
/// point's two coordinates, or an RSA key's exponent and modulus.
fn decode(kind: &str, text: &str) -> Option<String> {
    let mut blob = Vec::new();
    let mut field = |b: &[u8]| {
        blob.extend_from_slice(&(b.len() as u32).to_be_bytes());
        blob.extend_from_slice(b);
    };
    match kind {
        "ssh-ed25519" => {
            let (x, y) = text.split_once(',')?;
            let mut y = padded(y, 32)?;
            y.reverse();
            y[31] |= (padded(x, 32)?[31] & 1) << 7;
            field(kind.as_bytes());
            field(&y);
        }
        "rsa2" => {
            let (e, n) = text.split_once(',')?;
            field(b"ssh-rsa");
            for number in [e, n] {
                let mut v = hex(number)?;
                if v.first().is_some_and(|b| b & 0x80 != 0) {
                    v.insert(0, 0);
                }
                field(&v);
            }
        }
        _ => {
            let curve = kind.strip_prefix("ecdsa-sha2-")?;
            let size = match curve {
                "nistp256" => 32,
                "nistp384" => 48,
                "nistp521" => 66,
                _ => return None,
            };
            let mut parts = text.split(',');
            if parts.next()? != curve {
                return None;
            }
            let mut point = vec![4];
            point.extend(padded(parts.next()?, size)?);
            point.extend(padded(parts.next()?, size)?);
            field(kind.as_bytes());
            field(curve.as_bytes());
            field(&point);
        }
    }
    PublicKey::from_bytes(&blob).ok()?.to_openssh().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake(HashMap<(String, String), String>);
    impl Fake {
        fn with(mut self, session: &str, name: &str, value: &str) -> Self {
            self.0.insert((session.into(), name.into()), value.into());
            self
        }
    }
    impl Store for Fake {
        fn has_session(&self, name: &str) -> bool {
            self.0.keys().any(|(s, _)| s == name)
        }
        fn text(&self, session: &str, name: &str) -> Option<String> {
            self.0.get(&(session.into(), name.into())).cloned()
        }
        fn number(&self, session: &str, name: &str) -> Option<u32> {
            self.text(session, name)?.parse().ok()
        }
        fn host_key(&self, name: &str) -> Option<String> {
            self.text("keys", name)
        }
    }

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    const PRINT: &str = "SHA256:pzwQbTSTNIYLCPqxH3NL6j2L/Ogs2qwXXsw2pCq/cAY";

    #[test]
    fn what_agents_type_for_plink_is_understood() {
        let p = plink(&words(&format!("-ssh -batch -P 2222 -pw s3cret -hostkey {PRINT} root@h -T ls -la /etc"))).unwrap();
        assert_eq!((p.command.as_str(), p.line.password.as_deref(), p.line.batch), ("ls -la /etc", Some(&b"s3cret"[..]), true));
        let (d, agent) = p.line.resolve(&Fake::default()).unwrap();
        assert_eq!((d.host.as_str(), d.port, d.user.as_str(), d.fingerprints.as_slice()), ("h", 2222, "root", [PRINT.to_owned()].as_slice()));
        assert!(agent && d.host_keys.is_empty());
        for line in [
            "root@h",
            "-t root@h top",
            "-L 1:h:2 root@h x",
            "-N root@h",
            "-v root@h x",
            "-telnet h x",
            "-pwfile - root@h x",
            "-pwfile /nowhere/at/all root@h x",
            "-hostkey aa:bb:cc root@h x",
            "-P x root@h id",
            "-pw",
        ] {
            assert!(plink(&words(line)).is_none(), "{line}");
        }
        // No way to sign in, or nobody to sign in as.
        assert!(plink(&words("root@h id")).unwrap().line.resolve(&Fake::default()).is_none());
        assert!(plink(&words("-pw x h id")).unwrap().line.resolve(&Fake::default()).is_none());
    }

    #[test]
    fn files_with_a_password_or_a_script_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let (pw, script) = (dir.path().join("pw"), dir.path().join("do"));
        std::fs::write(&pw, "s3 cret\r\nmore\n").unwrap();
        std::fs::write(&script, "cd /tmp\r\nls\r\n").unwrap();
        let p = plink(&["-pwfile".into(), pw.display().to_string(), "-m".into(), script.display().to_string(), "u@h".into()]).unwrap();
        assert_eq!((p.line.password.as_deref(), p.command.as_str()), (Some(&b"s3 cret"[..]), "cd /tmp\nls\n"));
    }

    #[test]
    fn a_saved_session_says_where_to_go() {
        let store = Fake::default().with("web", "HostName", "me@10.0.0.9").with("web", "PortNumber", "2200").with("web", "Protocol", "ssh");
        let go = |line: &str, store: &Fake| plink(&words(line)).unwrap().line.resolve(store).map(|(d, _)| format!("{}@{}:{}", d.user, d.host, d.port));
        assert_eq!(go("-pw x web id", &store).unwrap(), "me@10.0.0.9:2200");
        assert_eq!(go("-pw x -load web id", &store).unwrap(), "me@10.0.0.9:2200");
        assert_eq!(go("-pw x -P 22 web id", &store).unwrap(), "me@10.0.0.9:22");
        assert_eq!(go("-pw x other@web id", &store), None);
        assert_eq!(go("-pw x -load nothing id", &store), None);
        // What is not done here is the real program's, in the defaults too.
        for (name, value) in [("ProxyMethod", "3"), ("PortForwardings", "L1=h:2"), ("Protocol", "telnet"), ("AgentFwd", "1"), ("RemoteCommand", "top"), ("LogType", "2")] {
            let store = Fake::default().with("web", "HostName", "me@h").with("web", name, value).with(DEFAULT, name, value);
            assert_eq!((go("-pw x web id", &store), go("-pw x me@h id", &store)), (None, None), "{name}");
        }
        let store = Fake::default().with(DEFAULT, "UserName", "root").with(DEFAULT, "PortNumber", "2022");
        assert_eq!(go("-pw x h id", &store).unwrap(), "root@h:2022");
    }

    #[test]
    fn pscp_keeps_what_is_about_the_files() {
        let p = pscp(&words("-batch -r -p -pw x -P 2222 C:\\a b me@h:/tmp/x:y")).unwrap();
        let (d, _) = p.line.resolve(&Fake::default()).unwrap();
        assert_eq!((d.host.as_str(), d.port, d.user.as_str()), ("h", 2222, "me"));
        assert_eq!(p.args_for("u", "name").join(" "), "-r -p -batch -share -P 22 -l u C:\\a b name:/tmp/x:y");
        assert!(pscp(&words("-ls me@h:/tmp")).is_some());
        for line in ["a b", "me@h:a me@h:b", "me@h:a me@g:b c", "-scp a me@h:b", "-v a me@h:b", "me@h:a", "[::1]:a b", "me@h:a b c", "-ls a me@h:b"] {
            assert!(pscp(&words(line)).is_none(), "{line}");
        }
    }

    /// Keys made by OpenSSH; their numbers, as PuTTY keeps them, worked out separately.
    #[test]
    fn host_keys_in_puttys_form_are_read() {
        for (kind, text, key) in include!("putty_keys.in") {
            assert_eq!(decode(kind, text).as_deref(), Some(key), "{kind}");
            let store = Fake::default().with("keys", &format!("{kind}@22:h"), text);
            assert_eq!(on_record(&store, "h", 22), [key]);
            assert!(on_record(&store, "h", 23).is_empty());
            // Not half a key.
            assert_eq!(decode(kind, &text[..text.len() / 2].replace(',', "")), None);
        }
        assert_eq!(munge(".a b%*"), "%2Ea%20b%25%2A");
    }
}
