//! Reading an `ssh` command line: what is understood here runs over the shared connection,
//! anything else is left to the real `ssh`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    /// Options and destination, for `ssh -G`.
    pub target: Vec<String>,
    pub command: String,
    pub subsystem: bool,
    pub no_stdin: bool,
    pub quiet: bool,
}

/// `-o` options that change nothing about a command on a shared connection, or that `ssh -G`
/// resolves for us.
const OPTIONS: &[&str] = &[
    "batchmode", "checkhostip", "clearallforwardings", "compression", "connectionattempts", "connecttimeout", "controlmaster",
    "controlpath", "controlpersist", "globalknownhostsfile", "hostname", "identitiesonly", "identityfile", "kbdinteractiveauthentication",
    "loglevel", "numberofpasswordprompts", "passwordauthentication", "port", "preferredauthentications", "proxyjump", "pubkeyauthentication",
    "serveralivecountmax", "serveraliveinterval", "stricthostkeychecking", "tcpkeepalive", "updatehostkeys", "user", "userknownhostsfile",
];
/// ... and those that only switch off what is never done here.
const OFF: &[&str] = &["forwardagent", "forwardx11", "forwardx11trusted", "permitlocalcommand", "requesttty", "remotecommand", "gssapiauthentication"];

fn option_ok(o: &str) -> bool {
    let (k, v) = o.split_once(['=', ' ']).unwrap_or((o, ""));
    let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase());
    OPTIONS.contains(&k.as_str()) || (OFF.contains(&k.as_str()) && (v == "no" || v == "none"))
}

/// `None`: not for us.
pub fn parse(args: &[String]) -> Option<Parsed> {
    let mut p = Parsed { target: Vec::new(), command: String::new(), subsystem: false, no_stdin: false, quiet: false };
    let mut host = false;
    let mut i = 0;
    // Options may also follow the destination; the first other word begins the command.
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            i += 1;
            if host {
                break;
            }
            p.target.push(args.get(i)?.clone());
            host = true;
            i += 1;
            // After `-- host` nothing is an option.
            break;
        }
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) else {
            if host {
                break;
            }
            p.target.push(a.clone());
            host = true;
            i += 1;
            continue;
        };
        for (at, c) in flags.char_indices() {
            match c {
                'n' => p.no_stdin = true,
                'q' => p.quiet = true,
                's' => p.subsystem = true,
                // No terminal, no forwarding: as it is here anyway, and `ssh -G` is told, since the configuration may say otherwise.
                'T' | 'x' | 'a' => p.target.push(format!("-{c}")),
                // Not worth a connection of its own.
                'C' => {}
                'i' | 'p' | 'l' | 'o' | 'F' | 'J' => {
                    let rest = &flags[at + 1..];
                    let value = if rest.is_empty() {
                        i += 1;
                        args.get(i)?.clone()
                    } else {
                        rest.to_owned()
                    };
                    if c == 'o' && !option_ok(&value) {
                        return None;
                    }
                    p.target.push(format!("-{c}"));
                    p.target.push(value);
                    break;
                }
                _ => return None,
            }
        }
        i += 1;
    }
    p.command = args[i.min(args.len())..].join(" ");
    (host && !p.command.trim().is_empty()).then_some(p)
}

/// The `ssh -G` arguments for the host `ssh` would go through: it starts `ssh -W` with these. Only
/// the configuration file is handed on, not the other options. `None`: more than one host, or a form
/// not known here.
pub fn jump(spec: &str, target: &[String]) -> Option<Vec<String>> {
    let spec = spec.strip_prefix("ssh://").unwrap_or(spec);
    if spec.is_empty() || spec.contains([',', '/', '[', ' ', '%']) {
        return None;
    }
    let (user, rest) = spec.rsplit_once('@').map_or((None, spec), |(u, r)| (Some(u), r));
    let (host, port) = rest.split_once(':').map_or((rest, None), |(h, p)| (h, Some(p)));
    if host.is_empty() || host.starts_with('-') || port.is_some_and(|p| p.parse::<u16>().is_err()) {
        return None;
    }
    let mut out = Vec::new();
    if let Some(at) = target.iter().position(|a| a == "-F") {
        out.extend(["-F".to_owned(), target.get(at + 1)?.clone()]);
    }
    for (flag, value) in [("-l", user), ("-p", port)] {
        if let Some(v) = value {
            out.extend([flag.to_owned(), v.to_owned()]);
        }
    }
    out.push(host.to_owned());
    Some(out)
}

/// Where `sshpass` gets the password from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordFrom {
    /// The variable `SSHPASS` (`-e`; our script turns `-p` into it, so that the password does not
    /// stay in the process list).
    Env,
    /// The first line of a file (`-f`).
    File(String),
}

/// `sshpass <where> ssh ...`. `None`: not for us.
pub fn parse_sshpass(args: &[String]) -> Option<(PasswordFrom, Parsed)> {
    let (from, rest) = match args.first()?.as_str() {
        "-e" => (PasswordFrom::Env, &args[1..]),
        "-f" => (PasswordFrom::File(args.get(1)?.clone()), &args[2..]),
        a => (PasswordFrom::File(a.strip_prefix("-f")?.to_owned()), &args[1..]),
    };
    // Exactly that name: another path is another program.
    (rest.first()? == "ssh").then(|| parse(&rest[1..])).flatten().map(|p| (from, p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(line: &[&str]) -> Option<Parsed> {
        parse(&line.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn what_agents_type_is_understood() {
        let r = p(&["-i", "~/.ssh/k", "-oBatchMode=yes", "-o", "ConnectTimeout=8", "-n", "root@h", "ls -la /etc", "&&", "id"]).unwrap();
        assert_eq!(r.target, ["-i", "~/.ssh/k", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "root@h"]);
        assert_eq!(r.command, "ls -la /etc && id");
        assert!(r.no_stdin && !r.subsystem);
        // Options after the host, several in one word, and an option of the remote command.
        let r = p(&["h", "-p", "2222", "-Tq", "grep", "-n", "x"]).unwrap();
        assert_eq!((r.target.as_slice(), r.command.as_str()), (["h", "-p", "2222", "-T"].map(str::to_owned).as_slice(), "grep -n x"));
        assert!(!r.no_stdin);
        // What scp runs.
        let r = p(&["-x", "-oPermitLocalCommand=no", "-oClearAllForwardings=yes", "-oRemoteCommand=none", "-oRequestTTY=no", "-oForwardAgent=no", "-l", "root", "-s", "--", "h", "sftp"]).unwrap();
        assert!(r.subsystem && r.command == "sftp");
        assert!(!r.target.iter().any(|t| t == "--"));
    }

    #[test]
    fn the_rest_is_for_the_real_ssh() {
        for line in [
            &["h"][..],
            &["-t", "h", "top"],
            &["-L", "1:h:2", "h", "x"],
            &["-W", "h:22", "jump"],
            &["-fN", "h", "x"],
            &["-o", "ProxyCommand=nc h 22", "h", "x"],
            &["-o", "ForwardAgent=yes", "h", "x"],
            &["-V"],
            &["-G", "h", "x"],
            &["-v", "h", "x"],
            &["-i"],
            &[],
        ] {
            assert_eq!(p(line), None, "{line:?}");
        }
    }

    #[test]
    fn sshpass_around_ssh_is_understood() {
        let q = |line: &[&str]| parse_sshpass(&line.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        let (from, r) = q(&["-e", "ssh", "-p", "2222", "root@h", "id", "-u"]).unwrap();
        assert_eq!((from, r.command.as_str(), r.target.len()), (PasswordFrom::Env, "id -u", 3));
        assert_eq!(q(&["-f", "/c/pw", "ssh", "h", "id"]).unwrap().0, PasswordFrom::File("/c/pw".into()));
        assert_eq!(q(&["-fpw", "ssh", "h", "id"]).unwrap().0, PasswordFrom::File("pw".into()));
        for line in [&["-e", "scp", "a", "h:b"][..], &["-e", "/usr/bin/ssh", "h", "id"], &["-e", "ssh", "h"], &["-d", "3", "ssh", "h", "id"], &["-e"], &["-v", "-e", "ssh", "h", "id"], &[]] {
            assert!(q(line).is_none(), "{line:?}");
        }
    }

    #[test]
    fn a_jump_host_is_asked_about_as_ssh_asks() {
        let j = |spec: &str, target: &[&str]| jump(spec, &target.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).map(|v| v.join(" "));
        assert_eq!(j("me@gate:2222", &["-i", "k", "-F", "conf", "h"]).unwrap(), "-F conf -l me -p 2222 gate");
        assert_eq!(j("gate", &["-p", "22", "h"]).unwrap(), "gate");
        for spec in ["a,b", "[::1]:22", "gate:x", "-oProxyCommand=x", ""] {
            assert_eq!(j(spec, &[]), None, "{spec}");
        }
    }
}
