//! The SSH hosts the user already uses: the names in `~/.ssh/known_hosts` and `~/.ssh/config`,
//! read once when the daemon starts. Project files may be copied to them over SSH (`scp`, `sftp`,
//! `pscp`, `rsync` over ssh) without an `upload_file` stop; secrets and files from outside the
//! workspace still stop (`command.rs`, docs/security/HARD_LIMITS_PLAN.md §2.2). A host added later
//! (an agent's `ssh -o StrictHostKeyChecking=accept-new`) counts only from the next start, and
//! writing these files is itself a hit (`paths.rs`).
//!
//! * `known_hosts`: plain names, comma-separated lists, `[host]:port` (the host counts on any
//!   port), `@cert-authority` lines; `@revoked` lines never count. Hashed entries
//!   (`|1|salt|hash`, HMAC-SHA1 of the name keyed by the salt) cannot be listed: a candidate host
//!   is tested against them, as `host` and, when the command names a port other than 22,
//!   `[host]:port`. Patterns with wildcards or `!` are not hosts and are skipped.
//! * `config`: `Host` names without wildcards or `!`, and `HostName` values without `%` tokens (an
//!   alias and its `HostName` both count). `Include` is followed only to files inside `~/.ssh`
//!   (relative names, `~/.ssh/…`, wildcards in the file name only), four levels deep at most.
//!
//! Names are compared in lower case; an address as written (no resolving, no canonical form).
//! Missing or unreadable files add nothing.

use base64::Engine;
use hmac::{Hmac, Mac};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// Nested `Include`s are followed at most this deep.
const MAX_INCLUDE_DEPTH: u32 = 4;
/// Config files read at most (wildcard matches included).
const MAX_CONFIG_FILES: usize = 64;
/// A file larger than this is not read.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// The SSH hosts the user already uses (see the module docs).
#[derive(Clone, Debug, Default)]
pub struct KnownHosts {
    /// Plain names and addresses, lower case.
    names: HashSet<String>,
    /// Hashed `known_hosts` entries: (salt, HMAC-SHA1 of the name).
    hashed: Vec<(Vec<u8>, Vec<u8>)>,
    /// The files the hosts come from, and the config's `Include` patterns (absolute paths, as
    /// read): writing one makes a host known for a later start, so it is a hit.
    files: Vec<String>,
}

impl KnownHosts {
    /// Reads `known_hosts` and `config` in `ssh_dir` (`~/.ssh`), with the config's `Include`s that
    /// stay inside `ssh_dir`.
    pub fn load(ssh_dir: &Path) -> Self {
        let mut k = Self::default();
        let known = ssh_dir.join("known_hosts");
        k.files.push(known.to_string_lossy().into_owned());
        if let Some(text) = read_text(&known) {
            k.add_known_hosts(&text);
        }
        let mut seen = Vec::new();
        k.read_config(&ssh_dir.join("config"), &lexical(ssh_dir), 0, &mut seen);
        k
    }

    fn read_config(&mut self, path: &Path, ssh_dir: &Path, depth: u32, seen: &mut Vec<PathBuf>) {
        if seen.iter().any(|p| p == path) || seen.len() >= MAX_CONFIG_FILES {
            return;
        }
        seen.push(path.to_path_buf());
        self.files.push(path.to_string_lossy().into_owned());
        let Some(text) = read_text(path) else { return };
        for arg in self.add_ssh_config(&text) {
            let Some(pattern) = include_path(&arg, ssh_dir) else { continue };
            self.files.push(pattern.to_string_lossy().into_owned());
            if depth < MAX_INCLUDE_DEPTH {
                for file in expand(&pattern) {
                    self.read_config(&file, ssh_dir, depth + 1, seen);
                }
            }
        }
    }

    /// Adds the hosts of a `known_hosts` file's text.
    pub fn add_known_hosts(&mut self, text: &str) {
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let Some(mut names) = fields.next() else { continue };
            if names.starts_with('#') {
                continue;
            }
            if let Some(marker) = names.strip_prefix('@') {
                // A revoked key's line never makes its hosts known (nor does a marker ssh would
                // not understand).
                if !marker.eq_ignore_ascii_case("cert-authority") {
                    continue;
                }
                let Some(n) = fields.next() else { continue };
                names = n;
            }
            // A host key line has the key's type and the key after the names.
            if fields.take(2).count() < 2 {
                continue;
            }
            for pattern in names.split(',') {
                self.add_known_pattern(pattern);
            }
        }
    }

    fn add_known_pattern(&mut self, pattern: &str) {
        if let Some(rest) = pattern.strip_prefix("|1|") {
            let b64 = base64::engine::general_purpose::STANDARD;
            if let Some((salt, hash)) = rest.split_once('|')
                && let (Ok(salt), Ok(hash)) = (b64.decode(salt), b64.decode(hash))
                && !salt.is_empty()
                && hash.len() == 20
            {
                self.hashed.push((salt, hash));
            }
            return;
        }
        // `[host]:port` and `[host]`: the host, on any port.
        let name = match pattern.strip_prefix('[') {
            Some(v) => v.split(']').next().unwrap_or(""),
            None => pattern,
        };
        self.add_name(name);
    }

    /// Adds the hosts of an SSH client config's text; returns its `Include` arguments.
    pub fn add_ssh_config(&mut self, text: &str) -> Vec<String> {
        let mut includes = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // `Keyword args`, `Keyword=args`, `Keyword = args`.
            let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
            let (key, rest) = line.split_at(end);
            let rest = rest.trim_start();
            let rest = rest.strip_prefix('=').unwrap_or(rest);
            let args = config_args(rest);
            match key.to_ascii_lowercase().as_str() {
                "host" => {
                    for a in &args {
                        self.add_name(a);
                    }
                }
                "hostname" => {
                    if let Some(a) = args.first().filter(|a| !a.contains('%')) {
                        self.add_name(a);
                    }
                }
                "include" => includes.extend(args),
                _ => {}
            }
        }
        includes
    }

    /// A host name or address; patterns (wildcards, negations) are not hosts.
    fn add_name(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() || name.starts_with('!') || name.contains(['*', '?', '/', '\\', '%']) || name.chars().any(char::is_whitespace) {
            return;
        }
        self.names.insert(name.to_lowercase());
    }

    /// Whether `host` is one of the user's: by name, or through a hashed entry (as `host` and, for
    /// a `port` other than 22, `[host]:port`).
    pub fn contains(&self, host: &str, port: Option<u16>) -> bool {
        let host = host.trim().to_lowercase();
        if host.is_empty() {
            return false;
        }
        if self.names.contains(&host) {
            return true;
        }
        let mut candidates = vec![host.clone()];
        if let Some(p) = port.filter(|p| *p != 22) {
            candidates.push(format!("[{host}]:{p}"));
        }
        self.hashed.iter().any(|(salt, hash)| candidates.iter().any(|c| hmac_sha1_is(salt, c.as_bytes(), hash)))
    }

    /// How many hosts and hashed entries there are.
    pub fn len(&self) -> usize {
        self.names.len() + self.hashed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The files the hosts come from and the config's `Include` patterns (absolute, as read).
    pub fn files(&self) -> &[String] {
        &self.files
    }
}

/// Whether HMAC-SHA1(`key`, `msg`) is `mac` (compared in constant time).
fn hmac_sha1_is(key: &[u8], msg: &[u8], mac: &[u8]) -> bool {
    let Ok(mut m) = Hmac::<sha1::Sha1>::new_from_slice(key) else { return false };
    m.update(msg);
    m.verify_slice(mac).is_ok()
}

/// A config line's arguments: split at whitespace, `"…"` keeps spaces, `#` starts a comment.
fn config_args(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in rest.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '#' if !quoted && !started => break,
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// Where an `Include` argument points, when that is inside `ssh_dir` (wildcards in the file name
/// only); `None` otherwise.
fn include_path(arg: &str, ssh_dir: &Path) -> Option<PathBuf> {
    let p = if let Some(rest) = arg.strip_prefix("~/").or_else(|| arg.strip_prefix("~\\")) {
        ssh_dir.parent()?.join(rest)
    } else if Path::new(arg).is_absolute() {
        PathBuf::from(arg)
    } else {
        ssh_dir.join(arg)
    };
    let p = lexical(&p);
    let parent_glob = p.parent().is_some_and(|d| d.to_string_lossy().contains(['*', '?', '[']));
    (p.starts_with(ssh_dir) && p != ssh_dir && !parent_glob).then_some(p)
}

/// The files an `Include` pattern names: the file itself, or the matches of a wildcard name.
fn expand(pattern: &Path) -> Vec<PathBuf> {
    let name = pattern.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !name.contains(['*', '?', '[']) {
        return vec![pattern.to_path_buf()];
    }
    let Some(dir) = pattern.parent() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()) && super::paths::glob_name(&name, &e.file_name().to_string_lossy().to_lowercase()))
        .map(|e| e.path())
        .collect();
    out.sort();
    out.truncate(MAX_CONFIG_FILES);
    out
}

/// `p` with `.` and `..` resolved by its text.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn read_text(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway ed25519 public key (the key itself plays no part in the checks).
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAII8XQRgd5NErng9P+2DXAZUPoAZHc9BaZsjWOd3cRrSt";

    /// Made by `ssh-keygen -H` from plain lines for `hashed.example.net`,
    /// `[hashed.example.net]:2222` and `203.0.113.9`; checked with `ssh-keygen -F` and with
    /// Python's `hmac` (HMAC-SHA1 of the name, keyed by the decoded salt).
    const HASHED: [&str; 3] = [
        "|1|oUOiIdeeXdnS5FzzsBuSDwn/1hI=|ZI87nm/OWY++y2tFN+kqAi8wZaE=",
        "|1|QlAqiUQGHrBarwlX7AkqzUprJFc=|YgPftHsloZ12CbjLkE7HcwFxPUk=",
        "|1|uRn/2QtehI5nAauDu1g6TaFtsDA=|TGeThG0PwYcQFzG+ILRqJrCZZgQ=",
    ];

    #[test]
    fn hmac_sha1_matches_rfc_2202() {
        // RFC 2202, test case 1: key 0x0b × 20, "Hi There".
        let mac: Vec<u8> = (0..20).map(|i| u8::from_str_radix(&"b617318655057264e28bc0b6fb378c8ef146be00"[i * 2..i * 2 + 2], 16).unwrap()).collect();
        assert!(hmac_sha1_is(&[0x0b; 20], b"Hi There", &mac));
        assert!(!hmac_sha1_is(&[0x0b; 20], b"Hi there", &mac));
    }

    #[test]
    fn known_hosts_lines() {
        let mut k = KnownHosts::default();
        k.add_known_hosts(&format!(
            "# a comment\n\
             Deploy.Example.com,203.0.113.7 {KEY}\n\
             [git.example.org]:2222 {KEY} comment\n\
             [2001:db8::1]:22 {KEY}\n\
             @cert-authority ca-host.example.com,*.corp.example.com {KEY}\n\
             @revoked revoked.example.com {KEY}\n\
             !neg.example.com,ba?.example.com {KEY}\n\
             nokey.example.com ssh-ed25519\n\
             \n   indented.example.com {KEY}\n"
        ));
        for host in ["deploy.example.com", "DEPLOY.example.COM", "203.0.113.7", "git.example.org", "2001:db8::1", "ca-host.example.com", "indented.example.com"] {
            assert!(k.contains(host, None), "{host}");
        }
        // A port in `[host]:port` does not matter for a plain entry.
        assert!(k.contains("git.example.org", Some(22)) && k.contains("git.example.org", Some(2222)));
        for host in ["revoked.example.com", "neg.example.com", "bar.example.com", "x.corp.example.com", "nokey.example.com", "example.com", "", "203.0.113.70"] {
            assert!(!k.contains(host, None), "{host}");
        }
    }

    #[test]
    fn hashed_entries() {
        let mut k = KnownHosts::default();
        k.add_known_hosts(&HASHED.iter().map(|h| format!("{h} {KEY}\n")).collect::<String>());
        k.add_known_hosts(&format!("|1|not base64|x {KEY}\n|1|oUOiIdeeXdnS5FzzsBuSDwn/1hI= {KEY}\n"));
        assert_eq!(k.len(), 3, "malformed hashed entries are skipped");
        assert!(k.contains("hashed.example.net", None));
        assert!(k.contains("Hashed.Example.NET", Some(22)), "names are hashed in lower case");
        assert!(k.contains("203.0.113.9", None));
        // `[host]:port` only matches when the command names that port.
        let mut only_port = KnownHosts::default();
        only_port.add_known_hosts(&format!("{} {KEY}\n", HASHED[1]));
        assert!(only_port.contains("hashed.example.net", Some(2222)));
        assert!(!only_port.contains("hashed.example.net", None));
        assert!(!only_port.contains("hashed.example.net", Some(2200)));
        assert!(!k.contains("other.example.net", None) && !k.contains("203.0.113.90", Some(2222)));
        // A revoked hashed line never counts.
        let mut revoked = KnownHosts::default();
        revoked.add_known_hosts(&format!("@revoked {} {KEY}\n", HASHED[0]));
        assert!(revoked.is_empty());
    }

    #[test]
    fn config_names() {
        let mut k = KnownHosts::default();
        let includes = k.add_ssh_config(
            "# hosts\n\
             Host prod staging-1  # a comment\n\
             \tHostName prod-1.Example.net\n\
             \tUser deploy\n\
             Host=box\n\
             HostName = 198.51.100.4\n\
             Host *.internal !bad.internal web?\n\
             \x20 HostName %h.internal.example.com\n\
             Host \"quoted host\" plain-two\n\
             Match host x.example.com\n\
             \x20 HostName matched.example.com\n\
             Include config.d/* ~/.ssh/extra \"with space\"\n",
        );
        assert_eq!(includes, ["config.d/*", "~/.ssh/extra", "with space"]);
        for host in ["prod", "staging-1", "prod-1.example.net", "box", "198.51.100.4", "plain-two", "matched.example.com"] {
            assert!(k.contains(host, None), "{host}");
        }
        for host in ["x.internal", "bad.internal", "web1", "web?", "%h.internal.example.com", "quoted host", "deploy", "a", "comment", "#"] {
            assert!(!k.contains(host, None), "{host}");
        }
    }

    #[test]
    fn loads_the_ssh_folder() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("known_hosts"), format!("server.example.com {KEY}\r\n{} {KEY}\r\n", HASHED[0])).unwrap();
        std::fs::write(
            ssh.join("config"),
            "Host alias\r\n  HostName alias-target.example.com\r\nInclude config.d/*.conf extra ../outside ~/.ssh/home-form /etc/ssh/elsewhere\r\n",
        )
        .unwrap();
        std::fs::write(ssh.join("config.d/a.conf"), "Host from-glob\nInclude config.d/nested\n").unwrap();
        std::fs::write(ssh.join("config.d/nested"), "Host nested-host\nInclude config\n").unwrap();
        std::fs::write(ssh.join("config.d/skip.txt"), "Host not-included\n").unwrap();
        std::fs::write(ssh.join("extra"), "Host extra-host\n").unwrap();
        std::fs::write(ssh.join("home-form"), "Host home-form-host\n").unwrap();
        std::fs::write(home.path().join("outside"), "Host outside-host\n").unwrap();
        let k = KnownHosts::load(&ssh);
        for host in ["server.example.com", "hashed.example.net", "alias", "alias-target.example.com", "from-glob", "nested-host", "extra-host", "home-form-host"] {
            assert!(k.contains(host, None), "{host}");
        }
        // Only files inside ~/.ssh are followed, and only those the pattern names.
        assert!(!k.contains("outside-host", None) && !k.contains("not-included", None));
        let files: Vec<String> = k.files().iter().map(|f| f.replace('\\', "/")).collect();
        let ssh_s = ssh.to_string_lossy().replace('\\', "/");
        for f in ["known_hosts", "config", "config.d/*.conf", "config.d/a.conf", "config.d/nested", "extra", "home-form"] {
            assert!(files.contains(&format!("{ssh_s}/{f}")), "{f}: {files:?}");
        }
        assert!(!files.iter().any(|f| f.contains("outside") || f.contains("elsewhere")), "{files:?}");
        // Missing files: no hosts.
        let empty = tempfile::tempdir().unwrap();
        let k = KnownHosts::load(&empty.path().join(".ssh"));
        assert!(k.is_empty() && !k.contains("server.example.com", None));
    }
}
