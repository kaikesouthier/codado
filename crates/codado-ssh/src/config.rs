//! Where a command goes and how to sign in there: what `ssh -G` printed, or what PuTTY's tools were
//! told, as far as a shared connection needs it.

use crate::secret::SecretId;
use crate::wire::Direct;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Two commands share a connection only when all of this is the same.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Key files that exist, in order.
    pub keys: Vec<PathBuf>,
    /// Only those keys count (no agent, no other way in): a refusal is final.
    pub only_keys: bool,
    /// The password to sign in with when no key does.
    pub password: Option<SecretId>,
    /// Not through the questions a server may ask (`PreferredAuthentications`).
    pub plain_password: bool,
    /// An agent may still do when the password is refused.
    pub agent: bool,
    pub known_hosts: Vec<PathBuf>,
    /// Host keys given outright (PuTTY): as OpenSSH writes them, and as fingerprints.
    pub host_keys: Vec<String>,
    pub fingerprints: Vec<String>,
    /// Any host key will do: the user said so, and named no file to keep it in.
    pub any_host_key: bool,
    pub connect_timeout: Patience,
    /// The server the connection goes through.
    pub jump: Option<Box<Target>>,
}

/// How long to wait for a server: no reason for a connection of one's own.
#[derive(Clone, Copy, Debug)]
pub struct Patience(pub Duration);
impl PartialEq for Patience {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for Patience {}
impl std::hash::Hash for Patience {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

impl Target {
    pub fn direct(d: &Direct) -> Result<Self, String> {
        Ok(Self {
            host: d.host.clone(),
            port: d.port,
            user: d.user.clone(),
            keys: d.keys.clone(),
            only_keys: false,
            password: None,
            plain_password: false,
            agent: false,
            known_hosts: Vec::new(),
            host_keys: d.host_keys.clone(),
            fingerprints: d.fingerprints.clone(),
            any_host_key: false,
            connect_timeout: Patience(Duration::from_secs(15)),
            jump: None,
        })
    }
}

/// The path as Windows knows it: Git Bash's ssh says `/c/Users/me`, Windows' own
/// `__PROGRAMDATA__\ssh`. `cwd` is where the command runs.
pub fn native(path: &str, cwd: &Path) -> PathBuf {
    let path = path.trim().trim_matches('"');
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"))
        && let Some(home) = std::env::home_dir()
    {
        return home.join(rest);
    }
    if cfg!(windows)
        && let Some(rest) = path.strip_prefix("__PROGRAMDATA__")
        && let Some(data) = std::env::var_os("ProgramData")
    {
        return PathBuf::from(data).join(rest.trim_start_matches(['/', '\\']));
    }
    let b = path.as_bytes();
    if cfg!(windows) && b.len() > 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/' {
        return PathBuf::from(format!("{}:{}", b[1] as char, &path[2..]));
    }
    cwd.join(path)
}

/// A program built on Cygwin (Git's): it reads paths and its command line in its own way.
pub fn cygwin(program: &Path) -> bool {
    cfg!(windows) && ["msys-2.0.dll", "cygwin1.dll"].iter().any(|d| program.with_file_name(d).is_file())
}

/// As [`native`], for a path the program `ssh` named. `None`: one that only that program can find
/// (`/tmp/key` of Git's ssh, `~someone/key`).
pub fn locate(path: &str, cwd: &Path, ssh: &Path) -> Option<PathBuf> {
    let p = path.trim().trim_matches('"');
    if p.starts_with('~') && !p.starts_with("~/") && !p.starts_with("~\\") {
        return None;
    }
    let drive = p.len() > 2 && p.as_bytes()[1].is_ascii_alphabetic() && p.as_bytes()[2] == b'/';
    if cfg!(windows) && p.starts_with('/') && !p.starts_with("//") && !drive {
        let bin = ssh.parent().filter(|_| cygwin(ssh))?;
        let root = if bin.ends_with("usr/bin") { bin.parent()?.parent()? } else { bin.parent()? };
        return p.strip_prefix("/etc/").map(|rest| root.join("etc").join(rest));
    }
    Some(native(path, cwd))
}

/// The files in a list `ssh -G` printed. It does not quote a name with spaces: such a name is put
/// together again, and has to exist to be believed.
fn files(list: &str, cwd: &Path) -> Result<Vec<String>, String> {
    let begins = |w: &str| {
        let b = w.as_bytes();
        w.starts_with(['/', '~', '"', '\\']) || w.starts_with("__PROGRAMDATA__") || (b.len() > 2 && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
    };
    if !list.split_whitespace().next().is_some_and(begins) {
        return Ok(list.split_whitespace().map(str::to_owned).collect());
    }
    let mut out: Vec<String> = Vec::new();
    for word in list.split_whitespace() {
        match out.last_mut() {
            Some(last) if !begins(word) && !nowhere(word) => {
                last.push(' ');
                last.push_str(word);
            }
            _ => out.push(word.to_owned()),
        }
    }
    // The default names two files of which the second seldom exists; its name is the first's with a 2.
    let there = |f: &str| native(f, cwd).is_file() || f.strip_suffix('2').is_some_and(|f| out.iter().any(|o| o == f));
    if out.iter().any(|f| f.contains(' ') && !there(f)) {
        return Err("a file name with spaces".to_owned());
    }
    Ok(out)
}

/// The files whose change may change what `ssh -G` says, and the folder of the keys. Not those an
/// `Include` names.
pub fn sources(ssh: &Path, target: &[String], cwd: &Path) -> Vec<PathBuf> {
    let home = std::env::home_dir().unwrap_or_default().join(".ssh");
    let mut out = match target.iter().position(|a| a == "-F").and_then(|at| target.get(at + 1)) {
        Some(f) => locate(f, cwd, ssh).into_iter().collect(),
        None => {
            let mut all = vec![home.join("config")];
            all.extend(["/etc/ssh/ssh_config", "__PROGRAMDATA__/ssh/ssh_config"].iter().filter_map(|f| locate(f, cwd, ssh)));
            all
        }
    };
    out.push(home);
    out
}

fn nowhere(p: &str) -> bool {
    matches!(p, "/dev/null" | "none" | "nul" | "NUL")
}

/// Who asked `ssh -G`, and with what at hand.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    pub ssh: &'a Path,
    pub cwd: &'a Path,
    /// A password was given (`sshpass`).
    pub password: bool,
    /// A key agent has keys.
    pub agent: bool,
}

/// What `ssh -G` printed.
#[derive(Debug)]
pub struct Parsed {
    pub target: Target,
    /// The host it goes through (`ProxyJump`), which is the caller's to look up.
    pub jump: Option<String>,
    /// Names of variables the server gets (`SendEnv`), with `*` and `?`.
    pub send_env: Vec<String>,
}

fn beside(file: &Path, end: &str) -> bool {
    let mut f = file.as_os_str().to_owned();
    f.push(end);
    Path::new(&f).is_file()
}

/// `Err` says why this is for the real ssh.
pub fn parse(text: &str, asked: Asked<'_>) -> Result<Parsed, String> {
    let Asked { ssh, cwd, password, mut agent } = asked;
    let find = |f: &str| {
        // What ssh would still fill in.
        let plain = !f.contains('%') && !f.contains("${");
        plain.then(|| locate(f, cwd, ssh)).flatten().ok_or_else(|| "a file only the real ssh finds".to_owned())
    };
    let (mut host, mut user, mut port, mut strict) = (None, None, 22u16, String::new());
    let (mut keys, mut known, mut user_known, mut send_env) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut keeps_keys, mut check_ip) = (false, false);
    let (mut only, mut batch, mut connect_timeout) = (false, false, 15);
    let (mut no_keys, mut no_password, mut no_questions, mut jump) = (false, false, false, None);
    for line in text.lines() {
        let Some((k, v)) = line.trim().split_once(' ') else { continue };
        let v = v.trim();
        let off = matches!(v, "no" | "false");
        match k.to_ascii_lowercase().as_str() {
            "hostname" => host = Some(v.to_owned()),
            "user" => user = Some(v.to_owned()),
            "port" => port = v.parse().map_err(|_| "port".to_owned())?,
            "identityfile" => keys.push(v),
            "identitiesonly" => only = v == "yes",
            "batchmode" => batch |= v == "yes",
            "stricthostkeychecking" => strict = v.to_ascii_lowercase(),
            "userknownhostsfile" => user_known.extend(files(v, cwd)?),
            "globalknownhostsfile" => known.extend(files(v, cwd)?),
            "checkhostip" => check_ip = !off,
            "sendenv" => send_env.extend(v.split_whitespace().map(str::to_owned)),
            "identityagent" if v == "none" => agent = false,
            "identityagent" if v != "SSH_AUTH_SOCK" => agent = true,
            "addkeystoagent" => keeps_keys = !off,
            // What is not done here.
            "forwardagent" | "forwardx11" | "permitlocalcommand" | "tunnel" | "stdinnull" | "forkafterauthentication" | "hostbasedauthentication" if !off => {
                return Err(k.to_owned());
            }
            "requesttty" if matches!(v, "yes" | "true" | "force") => return Err(k.to_owned()),
            "sessiontype" if v != "default" => return Err(k.to_owned()),
            "addressfamily" if v != "any" => return Err(k.to_owned()),
            "loglevel" if v.starts_with("DEBUG") || v == "VERBOSE" => return Err(k.to_owned()),
            "localforward" | "remoteforward" | "dynamicforward" => return Err(k.to_owned()),
            "connecttimeout" => connect_timeout = v.parse().unwrap_or(15),
            "pubkeyauthentication" => no_keys |= off,
            "passwordauthentication" => no_password |= off,
            "kbdinteractiveauthentication" => no_questions |= off,
            "preferredauthentications" => {
                let has = |m: &str| v.split(',').any(|x| x.trim() == m);
                no_keys |= !has("publickey");
                no_password |= !has("password");
                no_questions |= !has("keyboard-interactive");
            }
            "proxyjump" if v != "none" => jump = Some(v.to_owned()),
            "proxycommand" | "hostkeyalias" | "certificatefile" | "localcommand" | "remotecommand" | "knownhostscommand" | "bindaddress"
            | "bindinterface" | "setenv" | "revokedhostkeys" | "pkcs11provider"
                if v != "none" =>
            {
                return Err(k.to_owned());
            }
            "canonicalizehostname" if v != "false" && v != "no" => return Err(k.to_owned()),
            _ => {}
        }
    }
    // Kept nowhere, so there is nothing for the real ssh to write. What is on record still counts.
    let any = matches!(strict.as_str(), "no" | "off" | "false") && !user_known.is_empty() && user_known.iter().all(|p| nowhere(p)) && !check_ip;
    known.extend(user_known);
    if agent && !no_keys && (!only || keeps_keys) {
        return Err("a key agent".to_owned());
    }
    let mut files = Vec::new();
    for k in keys.into_iter().filter(|k| !no_keys && !nowhere(k)) {
        let file = find(k)?;
        if file.is_file() {
            if beside(&file, "-cert.pub") {
                return Err("a key with a certificate".to_owned());
            }
            files.push(file);
        } else if agent && beside(&file, ".pub") {
            return Err("a key in the agent".to_owned());
        }
    }
    let keys = files;
    if password && (batch || no_password) {
        return Err("no password sign-in".to_owned());
    }
    if keys.is_empty() && !password {
        return Err("no key file".to_owned());
    }
    let target = Target {
        host: host.filter(|h| !h.is_empty()).ok_or("no host")?,
        port,
        user: user.ok_or("no user")?,
        keys,
        only_keys: only && batch,
        password: None,
        plain_password: no_questions,
        agent: false,
        known_hosts: known.iter().filter(|p| !nowhere(p)).map(|p| find(p)).collect::<Result<_, _>>()?,
        host_keys: Vec::new(),
        fingerprints: Vec::new(),
        any_host_key: any,
        connect_timeout: Patience(Duration::from_secs(u64::clamp(connect_timeout, 1, 60))),
        jump: None,
    };
    Ok(Parsed { target, jump, send_env })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Target, String> {
        parse(text, here()).map(|p| p.target)
    }

    fn here() -> Asked<'static> {
        Asked { ssh: Path::new("ssh"), cwd: Path::new("somewhere"), password: false, agent: false }
    }

    #[test]
    fn what_ssh_says_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("k");
        std::fs::write(&key, "x").unwrap();
        let base = format!("user root\nhostname 10.0.0.9\nport 2222\nidentitiesonly yes\nbatchmode yes\nidentityfile {}\nidentityfile nowhere\nuserknownhostsfile ~/.ssh/known_hosts\nconnecttimeout 8\ncanonicalizehostname false\n", key.display());
        let t = read(&format!("{base}stricthostkeychecking true\n")).unwrap();
        assert_eq!((t.host.as_str(), t.port, t.user.as_str(), t.keys.as_slice()), ("10.0.0.9", 2222, "root", std::slice::from_ref(&key)));
        assert!(t.only_keys && !t.any_host_key && t.connect_timeout.0.as_secs() == 8);
        // "no" alone still keeps the key in a file, which is the real ssh's to write.
        assert!(!read(&format!("{base}stricthostkeychecking no\n")).unwrap().any_host_key);
        let loose = base.replace("~/.ssh/known_hosts", "/dev/null");
        assert!(read(&format!("{loose}stricthostkeychecking false\n")).unwrap().any_host_key);
        assert!(!read(&format!("{loose}stricthostkeychecking ask\n")).unwrap().any_host_key);
        // It is the user's own file that counts.
        assert!(!read(&format!("{base}globalknownhostsfile /dev/null\nstricthostkeychecking false\n")).unwrap().any_host_key);
        assert!(read(&format!("{base}proxycommand nc\n")).is_err());
        assert!(read("user root\nhostname h\nidentityfile nowhere\n").is_err());
        // Keys switched off, in either way, are not used.
        assert!(read(&format!("{base}pubkeyauthentication false\n")).is_err());
        assert!(read(&format!("{base}preferredauthentications password\n")).is_err());
        let jump = parse(&format!("{base}proxyjump me@gate\n"), here()).unwrap().jump;
        assert_eq!(jump.as_deref(), Some("me@gate"));
        // A key named from the folder the command runs in.
        let near = parse("user root\nhostname h\nidentityfile k\n", Asked { cwd: dir.path(), ..here() }).unwrap().target;
        assert_eq!(near.keys, [key]);
    }

    #[test]
    fn what_the_configuration_asks_for_and_is_not_done_here_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("k");
        std::fs::write(&key, "x").unwrap();
        let base = format!("user root\nhostname h\nidentityfile {}\nrequesttty auto\nforwardagent no\ntunnel false\nsessiontype default\nloglevel INFO\n", key.display());
        let agent = Asked { agent: true, ..here() };
        assert!(read(&base).is_ok());
        for more in [
            "forwardagent yes", "forwardagent /run/agent", "forwardx11 yes", "requesttty true", "requesttty force", "localforward 9999 [x]:1",
            "remoteforward 1 [x]:1", "dynamicforward 1080", "tunnel point-to-point", "permitlocalcommand yes", "stdinnull yes", "revokedhostkeys /r",
            "identityfile ~/.ssh/%h", "identityfile ${KEYS}/k", "identityfile ~bob/k", "identityagent /run/other", "loglevel DEBUG1",
        ] {
            assert!(read(&format!("{base}{more}\n")).is_err(), "{more}");
        }
        assert_eq!(parse(&format!("{base}sendenv LANG\nsendenv LC_*\n"), here()).unwrap().send_env, ["LANG", "LC_*"]);
        // An agent's keys come first, unless the files named are all there is, or no key counts.
        assert!(parse(&base, agent).is_err());
        assert!(parse(&format!("{base}identitiesonly yes\n"), agent).is_ok());
        assert!(parse(&format!("{base}identityagent none\n"), agent).is_ok());
        assert!(parse(&format!("{base}pubkeyauthentication false\n"), Asked { password: true, ..agent }).is_ok());
        // A certificate makes another user of the same key.
        std::fs::write(dir.path().join("k-cert.pub"), "x").unwrap();
        assert!(read(&base).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn a_path_only_gits_ssh_knows_is_not_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("usr/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ssh = bin.join("ssh.exe");
        let at = |p: &str| locate(p, Path::new("C:/work"), &ssh);
        assert_eq!(at("/etc/ssh/ssh_known_hosts"), None);
        std::fs::write(bin.join("msys-2.0.dll"), "").unwrap();
        assert_eq!(at("/etc/ssh/ssh_known_hosts").unwrap(), dir.path().join("etc/ssh/ssh_known_hosts"));
        assert_eq!((at("/tmp/k"), at("/home/me/k")), (None, None));
        assert_eq!(at("/c/k"), Some(PathBuf::from("c:/k")));
    }

    #[test]
    fn a_password_needs_no_key_but_a_way_in() {
        let with = |more: &str| parse(&format!("user root\nhostname h\nidentityfile nowhere\n{more}"), Asked { password: true, ..here() }).map(|p| p.target);
        assert!(with("").unwrap().keys.is_empty());
        assert!(!with("preferredauthentications keyboard-interactive,password\n").unwrap().plain_password);
        assert!(with("preferredauthentications password\n").unwrap().plain_password);
        assert!(with("batchmode yes\n").is_err());
        assert!(with("passwordauthentication no\n").is_err());
        assert!(with("preferredauthentications publickey\n").is_err());
    }

    #[test]
    fn a_list_of_files_with_spaces_is_taken_apart() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("John Doe");
        std::fs::create_dir(&home).unwrap();
        let file = home.join("known_hosts").display().to_string();
        std::fs::write(&file, "").unwrap();
        assert_eq!(files(&format!("{file} {file}2"), Path::new("")).unwrap(), [file.clone(), format!("{file}2")]);
        assert_eq!(files("/a /dev/null", Path::new("")).unwrap(), ["/a", "/dev/null"]);
        assert_eq!(files("a b", Path::new("")).unwrap(), ["a", "b"]);
        // Nobody can tell what this names.
        assert!(files("/no where/else", Path::new("")).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn other_ways_to_write_a_path_become_windows_ones() {
        let cwd = Path::new("C:/work");
        assert_eq!(native("/c/Users/me/.ssh/id", cwd), PathBuf::from("c:/Users/me/.ssh/id"));
        assert_eq!(native("C:/x", cwd), PathBuf::from("C:/x"));
        assert_eq!(native("k", cwd), PathBuf::from("C:/work/k"));
        assert!(native("__PROGRAMDATA__\\ssh/ssh_known_hosts", cwd).ends_with("ssh/ssh_known_hosts"));
        assert!(!native("__PROGRAMDATA__\\ssh/ssh_known_hosts", cwd).starts_with("C:/work"));
    }
}
