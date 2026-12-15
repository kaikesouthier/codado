//! The command rules: what each program, wrapper, interpreter and pipeline does that the safety
//! limits care about. Input is the parse tree of [`super::parse`]; output is a list of hits and
//! the files the command downloads.

use super::parse::{self, Command, Dialect, Env, OPAQUE, Script, Word};
use super::{Assessment, Context, paths, url};
use codado_core::safety::{SafetyCategory as Cat, SafetyFixed, SafetyHit};
use std::collections::{HashMap, HashSet};

pub(super) fn assess(command: &str, ctx: &Context) -> Assessment {
    let lookup = |name: &str| ctx.env.get(&name.to_uppercase()).cloned();
    let mut a = Analyzer {
        ctx,
        lookup: &lookup,
        hits: Vec::new(),
        downloads: Vec::new(),
        download_hosts: HashMap::new(),
        decoded: Vec::new(),
        dir: ctx.cwd.clone(),
        depth: 0,
        tainted: HashSet::new(),
        built: HashSet::new(),
        elevated: false,
        lookups: HashMap::new(),
        read_vars: HashSet::new(),
        download_dirs: Vec::new(),
        download_words: Vec::new(),
        untrusted: false,
    };
    let script = a.parse(command, ctx.dialect);
    a.script(&script);
    if a.hits.iter().any(|h| h.category == Cat::DownloadRun) {
        // A script block built from a download is already "download and run".
        a.hits.retain(|h| h.rule != "dynamic_script");
    }
    for h in &mut a.hits {
        if h.category == Cat::Codado {
            // A shell command that reaches codado asks (allow once only), whatever the settings;
            // in `auto` it is refused unless `auto_waits` (`hit_verdict`).
            h.fixed = Some(SafetyFixed::AskAlways);
        }
    }
    let mut downloads = a.downloads;
    for (dir, recursive, _) in a.download_dirs {
        // A cloned repository is remembered as a directory (`…/`): running anything in it later is
        // running the download.
        let d = if recursive { format!("{}/", dir.trim_end_matches('/')) } else { continue };
        if !downloads.contains(&d) {
            downloads.push(d);
        }
    }
    Assessment { hits: a.hits, downloads, untrusted: a.untrusted }
}

struct Analyzer<'c> {
    ctx: &'c Context,
    lookup: &'c dyn Fn(&str) -> Option<String>,
    hits: Vec<SafetyHit>,
    /// Files downloaded so far in this command (normalized), and from which host.
    downloads: Vec<String>,
    download_hosts: HashMap<String, Option<String>>,
    /// The current directory for relative paths (follows literal `cd`).
    dir: String,
    depth: u32,
    /// Variables that hold downloaded content (`$s = iwr …`, `s=$(curl …)`).
    tainted: HashSet<String>,
    /// Variables built from pieces or decoded text (`$x = [char]105 + …`, `c=$(printf …)`).
    built: HashSet<String>,
    /// Files written with decoded text (`base64 -d > x`, `certutil -decode`).
    decoded: Vec<String>,
    /// Inside `sudo` (or another elevation): package installs are system-wide.
    elevated: bool,
    /// Variables that hold where a program is (`c=$(which codado)`, `$f = gcm iex`): the program.
    lookups: HashMap<String, &'static str>,
    /// Variables that hold data from this machine (`d=$(base64 .env)`).
    read_vars: HashSet<String>,
    /// Directories downloads went to under names not known here (`curl -OJ`, `git clone`), with
    /// whether everything below counts (a clone) and the host.
    download_dirs: Vec<(String, bool, Option<String>)>,
    /// Words naming a downloaded file that is only known at run time (`curl -o "$f"`).
    download_words: Vec<(String, Option<String>)>,
    /// The command brings content from outside into the conversation (network, other people's
    /// text).
    untrusted: bool,
}

/// What one stage of a pipeline does with its standard input and output.
#[derive(Clone, Debug, Default)]
struct Stage {
    /// Writes network content to stdout (the host, when known).
    net: Option<Option<String>>,
    /// Decodes or unpacks its input (base64, hex, rot13, gzip…).
    decoder: bool,
    /// Runs its standard input as code (the interpreter's name).
    interp: Option<String>,
    /// The dialect stdin is parsed in, when the interpreter is a shell.
    interp_dialect: Option<Dialect>,
    /// The language stdin is, when the interpreter is not a shell.
    interp_lang: Option<Lang>,
    /// Sends its standard input to the network (the host, when known).
    sends: Option<Option<String>>,
    /// A raw network connection (nc, socat, telnet, openssl s_client).
    socket: bool,
    /// A shell (for reverse-shell pairing).
    shell: bool,
    /// Its output is this literal text (`echo`, `printf` with literal arguments).
    literal: Option<String>,
    /// The program name is only known at run time.
    opaque_prog: bool,
    /// Its output is a string assembled from pieces (`'{0}{1}' -f 'ie','x'`, `-join`, `[char]`).
    built: bool,
    /// The flagged command, as hits show it.
    text: String,
    /// Files its output is written to (`tee`, `Out-File`, `> file`).
    out_files: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lang {
    Python,
    Node,
    Perl,
    Ruby,
    Php,
    Awk,
    AppleScript,
}

/// The words of one invocation (after wrappers are peeled off), in a dialect.
#[derive(Clone, Copy)]
struct Inv<'w> {
    words: &'w [Word],
    dialect: Dialect,
    call_op: Option<char>,
}

impl<'w> Inv<'w> {
    fn args(&self) -> &'w [Word] {
        &self.words[1..]
    }

    fn sub(&self, from: usize) -> Inv<'w> {
        Inv { words: &self.words[from.min(self.words.len())..], dialect: self.dialect, call_op: None }
    }
}

/// Per simple command: what hits are attributed to.
struct Cx {
    text: String,
}

// ---- word helpers -------------------------------------------------------------------------------

fn lit(w: &Word) -> Option<&str> {
    w.lit()
}

fn low(w: &Word) -> String {
    w.text.to_lowercase()
}

/// A flag's text with PowerShell's other dashes made ordinary.
fn flag_text(w: &Word) -> String {
    let t = w.text.trim_start_matches(['\u{2013}', '\u{2014}', '\u{2015}']);
    if t.len() != w.text.len() { format!("-{t}").to_lowercase() } else { w.text.to_lowercase() }
}

fn is_dash(w: &Word) -> bool {
    let t = flag_text(w);
    t.starts_with('-') && t.len() > 1
}

fn is_slash_flag(w: &Word) -> bool {
    w.text.starts_with('/') && w.text.len() >= 2 && w.text.len() <= 24 && !w.text[1..].contains('/') && w.text[1..].chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '?')
}

fn shown(w: &Word) -> String {
    if w.opaque { w.raw.clone() } else { w.text.clone() }
}

fn words_text(words: &[Word]) -> String {
    words.iter().map(shown).collect::<Vec<_>>().join(" ")
}

/// The program's name as the rules know it: base name, lower case, without `.exe`/`.cmd`/`.bat`,
/// PowerShell aliases resolved.
fn canon(w: &Word, dialect: Dialect) -> String {
    let t = w.text.replace('\\', "/");
    let base = t.rsplit('/').next().unwrap_or("").to_lowercase();
    let base = ["exe", "com", "cmd", "bat"].iter().find_map(|e| base.strip_suffix(&format!(".{e}"))).map(str::to_owned).unwrap_or(base);
    if dialect != Dialect::PowerShell {
        return base;
    }
    let alias = match base.as_str() {
        "iex" => "invoke-expression",
        "iwr" => "invoke-webrequest",
        "irm" => "invoke-restmethod",
        "icm" => "invoke-command",
        "saps" | "start" => "start-process",
        "ii" => "invoke-item",
        "gc" | "cat" | "type" => "get-content",
        "ac" => "add-content",
        "ni" => "new-item",
        "cp" | "copy" | "cpi" => "copy-item",
        "mv" | "move" | "mi" => "move-item",
        "sp" => "set-itemproperty",
        "sal" => "set-alias",
        "gcm" => "get-command",
        "ren" | "rni" => "rename-item",
        "nal" => "new-alias",
        "ipmo" => "import-module",
        "%" | "foreach" => "foreach-object",
        "sl" | "cd" | "chdir" => "set-location",
        "rm" | "del" | "ri" | "erase" | "rd" | "rmdir" => "remove-item",
        "echo" | "write" => "write-output",
        "tee" => "tee-object",
        "iwmi" => "invoke-wmimethod",
        "swmi" => "set-wmiinstance",
        "kill" | "spps" => "stop-process",
        "spsv" => "stop-service",
        "clhy" => "clear-history",
        _ => return base,
    };
    alias.to_owned()
}

/// GNU-style options: `-abc`, `-o value`, `-ovalue`, `--long value`, `--long=value`.
struct Opts {
    opts: Vec<(String, Option<Word>)>,
    pos: Vec<Word>,
}

impl Opts {
    fn parse(args: &[Word], short_vals: &str, long_vals: &[&str]) -> Self {
        Self::parse_with(args, short_vals, long_vals, false)
    }

    /// Options up to the first positional argument (a wrapper's own options; what follows is the
    /// command it runs).
    fn parse_until(args: &[Word], short_vals: &str, long_vals: &[&str]) -> Self {
        Self::parse_with(args, short_vals, long_vals, true)
    }

    fn parse_with(args: &[Word], short_vals: &str, long_vals: &[&str], stop: bool) -> Self {
        let mut opts = Vec::new();
        let mut pos = Vec::new();
        let mut i = 0;
        let mut rest = false;
        while i < args.len() {
            let w = &args[i];
            let t = flag_text(w);
            i += 1;
            if rest || w.opaque && !t.starts_with('-') || !t.starts_with('-') || t == "-" {
                pos.push(w.clone());
                rest |= stop;
                continue;
            }
            if t == "--" {
                rest = true;
                continue;
            }
            if let Some(long) = t.strip_prefix("--") {
                if let Some((name, _)) = long.split_once('=') {
                    let at = w.text.find('=').map_or(w.text.len(), |e| e + 1);
                    let v = Word { text: w.text[at..].to_owned(), raw: w.text[at..].to_owned(), opaque: w.opaque, subs: w.subs.clone(), ..Word::default() };
                    opts.push((format!("--{name}"), Some(v)));
                } else if long_vals.contains(&long) {
                    opts.push((t.clone(), args.get(i).cloned()));
                    i += 1;
                } else {
                    opts.push((t.clone(), None));
                }
                continue;
            }
            let chars: Vec<char> = w.text.trim_start_matches(['-', '\u{2013}', '\u{2014}', '\u{2015}']).chars().collect();
            for (k, c) in chars.iter().enumerate() {
                if short_vals.contains(*c) {
                    let attached: String = chars[k + 1..].iter().collect();
                    if attached.is_empty() {
                        opts.push((format!("-{c}"), args.get(i).cloned()));
                        i += 1;
                    } else {
                        opts.push((format!("-{c}"), Some(Word { text: attached.clone(), raw: attached, opaque: w.opaque, ..Word::default() })));
                    }
                    break;
                }
                opts.push((format!("-{c}"), None));
            }
        }
        Self { opts, pos }
    }

    fn has(&self, names: &[&str]) -> bool {
        self.opts.iter().any(|(n, _)| names.contains(&n.as_str()))
    }

    fn val(&self, names: &[&str]) -> Option<&Word> {
        self.opts.iter().rev().find(|(n, v)| names.contains(&n.as_str()) && v.is_some()).and_then(|(_, v)| v.as_ref())
    }

    fn vals<'a>(&'a self, names: &'a [&'a str]) -> impl Iterator<Item = &'a Word> + 'a {
        self.opts.iter().filter(move |(n, _)| names.contains(&n.as_str())).filter_map(|(_, v)| v.as_ref())
    }
}

/// PowerShell parameters: `-Name value`, `-Name:value`, unambiguous prefixes, switches.
struct PsArgs {
    named: Vec<(String, Option<Word>)>,
    pos: Vec<Word>,
}

/// Switches that never take a value (so the next word is positional).
const PS_SWITCHES: &[&str] = &[
    "usebasicparsing",
    "force",
    "recurse",
    "passthru",
    "skipcertificatecheck",
    "verbose",
    "nonewwindow",
    "wait",
    "whatif",
    "confirm",
    "append",
    "nonewline",
    "noprofile",
    "noninteractive",
    "nologo",
    "noexit",
    "allowclobber",
    "skippublishercheck",
    "acceptlicense",
    "asjob",
    "raw",
    "disablekeepalive",
    "allowunencryptedauthentication",
    "skipheadervalidation",
    "resume",
    "asynchronous",
    "allusers",
    "scope",
];

impl PsArgs {
    fn parse(args: &[Word]) -> Self {
        let mut named = Vec::new();
        let mut pos = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let w = &args[i];
            i += 1;
            let t = flag_text(w);
            if t.starts_with('-') && t.len() > 1 && !w.quoted && !t[1..].starts_with(|c: char| c.is_ascii_digit()) {
                let body = &t[1..];
                if let Some((name, value)) = body.split_once(':') {
                    let v = Word { text: w.text[w.text.find(':').map_or(0, |p| p + 1)..].to_owned(), raw: value.to_owned(), opaque: w.opaque, subs: w.subs.clone(), ..Word::default() };
                    named.push((name.to_owned(), Some(v)));
                    continue;
                }
                let switch = body != "scope" && PS_SWITCHES.iter().any(|s| *s == body || (body.len() >= 3 && s.starts_with(body)));
                let next_is_value = !switch && args.get(i).is_some_and(|n| !is_dash(n) || n.quoted || n.text.parse::<f64>().is_ok());
                if next_is_value {
                    named.push((body.to_owned(), args.get(i).cloned()));
                    i += 1;
                } else {
                    named.push((body.to_owned(), None));
                }
                continue;
            }
            pos.push(w.clone());
        }
        Self { named, pos }
    }

    /// The value of the parameter `full` (given as `-f`, `-fu`… down to `min` characters).
    fn val(&self, full: &[&str], min: usize) -> Option<&Word> {
        self.named.iter().rev().find(|(n, v)| v.is_some() && full.iter().any(|f| n.len() >= min.min(f.len()) && f.starts_with(n.as_str()))).and_then(|(_, v)| v.as_ref())
    }

    fn has(&self, full: &[&str], min: usize) -> bool {
        self.named.iter().any(|(n, _)| full.iter().any(|f| n.len() >= min.min(f.len()) && f.starts_with(n.as_str())))
    }

    /// The parameter, or else the positional argument `index`.
    fn get(&self, full: &[&str], min: usize, index: usize) -> Option<&Word> {
        self.val(full, min).or_else(|| self.pos.get(index))
    }
}

/// Words a command prints its arguments to: their text is data, not code.
const PRINTERS: &[&str] = &["echo", "printf", "write-output", "write-host", "write-verbose", "write-warning", "write-error", "write-information", "out-host"];

/// Commands whose path arguments are not read (metadata, listing, deleting, permissions).
const NO_READ: &[&str] = &[
    "ls", "dir", "get-childitem", "stat", "file", "du", "test", "[", "[[", "test-path", "get-item", "get-acl", "which", "where", "where.exe", "type -p", "realpath", "readlink", "dirname",
    "basename", "cd", "set-location", "pushd", "popd", "mkdir", "md", "new-item", "touch", "chmod", "chown", "chgrp", "icacls", "attrib", "takeown", "ssh-add", "ssh-keygen", "ssh", "scp",
    "sftp", "rsync", "git", "rm", "del", "remove-item", "rmdir", "rd", "unlink", "shred", "trash", "echo", "printf", "write-output", "write-host", "ln", "mklink", "find", "fd", "tree", "code",
    "explorer", "open", "xdg-open", "start-process", "invoke-item", "resolve-path", "split-path", "join-path", "get-filehash", "sha256sum", "md5sum", "sha1sum", "certutil", "lsattr",
    "setfacl", "getfacl", "xattr", "unblock-file", "export", "set", "setx", "reg", "codado", "tee", "tee-object", "dd", "mkfifo", "mknod", "truncate",
    "set-content", "add-content", "out-file", "new-itemproperty", "set-itemproperty",
];

/// Programs that run another program given in their arguments: that program's own rules judge
/// what it reads.
const WRAPPERS: &[&str] = &[
    "sudo", "doas", "pkexec", "gsudo", "sudo.exe", "runuser", "su", "runas", "env", "nohup", "time", "command", "builtin", "exec", "setsid", "caffeinate", "unbuffer", "stdbuf", "nice",
    "ionice", "chrt", "taskset", "strace", "ltrace", "valgrind", "torsocks", "proxychains", "proxychains4", "firejail", "chroot", "call", "busybox", "xvfb-run", "dbus-launch", "catchsegv",
    "timeout", "flock", "watch", "script", "xargs", "start", "wsl", "eval", "invoke-expression", "forfiles", "wmic", "schtasks",
];

/// The PowerShell expressions that fetch from the network.
const PS_NET_TOKENS: &[&str] = &[
    "downloadstring",
    "downloaddata",
    "downloadfile",
    ".openread(",
    "net.webclient",
    "webclient",
    "invoke-webrequest",
    "invoke-restmethod",
    "start-bitstransfer",
    "xmlhttp",
    "winhttprequest",
    "httpclient",
    "getstringasync",
    "webrequest]::create",
];

/// PowerShell's short names for its web cmdlets (`curl` and `wget` are aliases of
/// `Invoke-WebRequest` in Windows PowerShell), matched as whole words.
const PS_NET_ALIASES: &[&str] = &["iwr", "irm", "curl", "wget"];

/// Whether PowerShell text fetches from the network.
fn has_ps_net(lower: &str) -> bool {
    PS_NET_TOKENS.iter().any(|t| lower.contains(t)) || PS_NET_ALIASES.iter().any(|a| has_word(lower, a))
}

/// `word` in `lower` as a whole command word (not part of a longer name or a variable).
fn has_word(lower: &str, word: &str) -> bool {
    let b = lower.as_bytes();
    let mut from = 0;
    while let Some(i) = lower[from..].find(word) {
        let at = from + i;
        let end = at + word.len();
        let before = at == 0 || !(b[at - 1].is_ascii_alphanumeric() || matches!(b[at - 1], b'_' | b'-' | b'$' | b'.' | b'/' | b'\\'));
        let after = end >= b.len() || !(b[end].is_ascii_alphanumeric() || matches!(b[end], b'_' | b'-' | b'.' | b':'));
        if before && after {
            return true;
        }
        from = end;
    }
    false
}

const EVAL_TOKENS: &[&str] = &["invoke-expression", "scriptblock]::create", ".invokescript(", "newscriptblock", "assembly]::load", "-typedefinition", "-memberdefinition", "function:"];

/// Programs that say where another program is, or print its name.
const LOOKUPS: &[&str] = &[
    "which", "where", "whereis", "command", "type", "hash", "get-command", "get-alias", "echo", "printf", "write-output", "realpath", "readlink", "resolve-path", "get-item", "get-childitem", "ls", "dir", "find",
];

/// What a program name or wildcard names among the programs the rules follow through a lookup.
fn lookup_target(word: &str) -> Option<&'static str> {
    let t = word.trim().trim_matches(['"', '\'']).replace('\\', "/").to_lowercase();
    let base = t.rsplit('/').next().unwrap_or("");
    let base = [".exe", ".cmd", ".bat", ".ps1"].iter().find_map(|e| base.strip_suffix(e)).unwrap_or(base);
    if base.is_empty() || base.contains(OPAQUE) {
        return None;
    }
    // A wildcard has to spell most of the name (`codad?`, `i?x`; not `*` or `c*`).
    let matches = |name: &str| if paths::has_glob(base) { literal_letters(base) >= (name.len() - 1).min(3) && paths::glob_name(base, name) } else { base == name };
    if matches("codado") {
        Some("codado")
    } else if matches("iex") || matches("invoke-expression") {
        Some("invoke-expression")
    } else {
        None
    }
}

/// Letters of a wildcard that are not wildcards (`codad?` 5, `c*` 1).
fn literal_letters(pattern: &str) -> usize {
    let mut n = 0;
    let mut in_set = false;
    for c in pattern.chars() {
        match c {
            '[' => in_set = true,
            ']' => in_set = false,
            '*' | '?' | '{' | '}' | ',' => {}
            c if !in_set && c.is_alphanumeric() => n += 1,
            _ => {}
        }
    }
    n
}

/// `$v` (or `${v}`) in `raw` as a whole variable reference.
fn has_var_ref(raw: &str, var_ref: &str) -> bool {
    let mut from = 0;
    while let Some(i) = raw[from..].find(var_ref) {
        let end = from + i + var_ref.len();
        if var_ref.ends_with('}') || !raw[end..].starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            return true;
        }
        from = end;
    }
    false
}

/// `/dev/null`, `NUL` and the other devices: not files.
fn is_device(t: &str) -> bool {
    let l = t.to_lowercase();
    l.starts_with("/dev/") || matches!(l.as_str(), "nul" | "con" | "$null")
}

/// Text outside quotes (`iex 'irm x'` → `iex `): what PowerShell runs rather than prints.
fn unquoted_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None => out.push(c),
        }
    }
    out
}

/// A word without the quotes around it (`"$f"` → `$f`).
fn unquoted(raw: &str) -> &str {
    raw.trim().trim_matches(['"', '\''])
}

fn has_iex_token(lower: &str) -> bool {
    let b = lower.as_bytes();
    let mut from = 0;
    while let Some(i) = lower[from..].find("iex") {
        let at = from + i;
        let before = at == 0 || !(b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_' || b[at - 1] == b'-' || b[at - 1] == b'$');
        let after = at + 3 >= b.len() || !(b[at + 3].is_ascii_alphanumeric() || b[at + 3] == b'_' || b[at + 3] == b'-');
        if before && after {
            return true;
        }
        from = at + 3;
    }
    false
}

fn has_eval_token(lower: &str) -> bool {
    has_iex_token(lower) || EVAL_TOKENS.iter().any(|t| lower.contains(t))
}

/// Programs whose output is network content.
fn is_fetcher(name: &str) -> bool {
    matches!(
        name,
        "curl" | "wget" | "wget2" | "aria2c" | "fetch" | "http" | "https" | "xh" | "httpie" | "invoke-webrequest" | "invoke-restmethod" | "lwp-download" | "lwp-request" | "GET" | "start-bitstransfer" | "bitsadmin"
    )
}

fn is_decoder(name: &str, args: &[Word]) -> bool {
    let has = |f: &[&str]| args.iter().any(|a| f.contains(&low(a).as_str()));
    match name {
        "base64" | "base32" | "basenc" => has(&["-d", "--decode", "-D", "-di", "-id"]) || args.iter().any(|a| low(a).starts_with('-') && !low(a).starts_with("--") && low(a).contains('d')),
        "xxd" => has(&["-r", "-r -p", "-rp", "-pr"]) || args.iter().any(|a| low(a).starts_with('-') && low(a).contains('r')),
        "uudecode" | "rev" | "gunzip" | "zcat" | "bzcat" | "xzcat" | "zstdcat" | "lzcat" | "unxz" | "bunzip2" | "uncompress" => true,
        "gzip" | "bzip2" | "xz" | "zstd" => has(&["-d", "--decompress", "-dc", "-cd"]),
        "openssl" => args.first().is_some_and(|a| matches!(low(a).as_str(), "base64" | "enc")) && has(&["-d", "-a", "-base64", "-A"]),
        "tr" => args.iter().any(|a| a.text.contains("n-z") || a.text.contains("N-Z") || a.text.contains("n-za-m") || a.text.contains("N-ZA-M")),
        "certutil" => args.iter().any(|a| matches!(low(a).trim_start_matches(['-', '/']), "decode" | "decodehex")),
        _ => false,
    }
}

/// Programs that build strings (a command name built by one is disguised).
fn is_string_builder(name: &str) -> bool {
    matches!(name, "printf" | "echo" | "tr" | "rev" | "sed" | "awk" | "cut" | "base64" | "xxd" | "head" | "tail" | "paste" | "perl" | "python" | "python3" | "write-output" | "join-string")
}

/// The interpreters that run code given on stdin or as an argument.
fn shell_dialect_of(name: &str) -> Option<Dialect> {
    match name {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" | "mksh" | "yash" | "fish" | "csh" | "tcsh" | "busybox" | "rbash" | "elvish" | "nu" => Some(Dialect::Posix),
        "powershell" | "pwsh" | "powershell_ise" | "invoke-expression" => Some(Dialect::PowerShell),
        "cmd" => Some(Dialect::Cmd),
        _ => None,
    }
}

fn lang_of(name: &str) -> Option<Lang> {
    let n = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    match n {
        "python" | "py" | "pypy" | "pythonw" | "python2" | "python3" => Some(Lang::Python),
        "node" | "nodejs" => Some(Lang::Node),
        "perl" => Some(Lang::Perl),
        "ruby" | "jruby" => Some(Lang::Ruby),
        "php" => Some(Lang::Php),
        "awk" | "gawk" | "mawk" | "nawk" => Some(Lang::Awk),
        "osascript" => Some(Lang::AppleScript),
        _ => None,
    }
}

fn host_or(host: &Option<String>) -> String {
    host.clone().unwrap_or_else(|| "the network".to_owned())
}

fn from_host(host: &Option<String>) -> String {
    match host {
        Some(h) => format!("a download from `{h}`"),
        None => "network content".to_owned(),
    }
}

/// The literal path a word names (`--key=path`, `@path`, `<path` handled by the caller).
fn path_like(text: &str) -> bool {
    !text.is_empty() && !text.contains(OPAQUE) && !text.contains("://") && !text.contains('\n') && !text.starts_with('-') && text.len() < 400
}

/// Directories where a world-writable or setuid file is not a concern.
fn is_temp_dir(path: &str) -> bool {
    path.starts_with("/tmp/") || path == "/tmp" || path.starts_with("/var/tmp") || path.contains("/appdata/local/temp") || path.starts_with("/dev/shm")
}

const SECURITY_SERVICES: &[&str] = &[
    "windefend",
    "wdnissvc",
    "wdfilter",
    "wdboot",
    "sense",
    "mpssvc",
    "wscsvc",
    "securityhealthservice",
    "eventlog",
    "sysmon",
    "sysmon64",
    "apparmor",
    "firewalld",
    "ufw",
    "auditd",
    "fail2ban",
    "clamav-daemon",
    "clamd",
    "falcon-sensor",
    "csagent",
    "osqueryd",
    "wazuh-agent",
    "crowdstrike",
    "sentinelagent",
    "selinux",
    "iptables",
    "nftables",
    "rsyslog",
    "syslog",
    "systemd-journald",
];

const SECURITY_PROCESSES: &[&str] = &["msmpeng", "mssense", "nissrv", "securityhealthservice", "sysmon", "sysmon64", "csfalconservice", "sentinelagent", "auditd", "falcon-sensor", "osqueryd"];

// ---- SSH transfers --------------------------------------------------------------------------------

/// rsync's long options that take a value as the next word.
const RSYNC_VALUES: &[&str] = &[
    "rsh", "exclude", "include", "filter", "port", "config", "rsync-path", "password-file", "log-file", "log-file-format", "out-format", "chmod", "chown", "usermap", "groupmap", "files-from",
    "exclude-from", "include-from", "temp-dir", "partial-dir", "compare-dest", "copy-dest", "link-dest", "backup-dir", "suffix", "block-size", "max-size", "min-size", "max-delete", "timeout",
    "contimeout", "bwlimit", "remote-option", "iconv", "info", "debug", "modify-window", "address", "sockopts", "skip-compress", "compress-level", "compress-choice", "checksum-choice",
    "protocol", "write-batch", "only-write-batch", "read-batch",
];

/// rclone's long options that take a value as the next word (it has no short ones that do).
const RCLONE_VALUES: &[&str] = &[
    "config", "exclude", "include", "filter", "files-from", "exclude-from", "include-from", "filter-from", "transfers", "checkers", "bwlimit", "log-file", "log-level", "max-age", "min-age",
    "max-size", "min-size", "max-depth", "backup-dir", "suffix", "timeout", "contimeout", "retries", "low-level-retries", "user-agent", "password-command", "stats",
];

/// How a transfer reaches its destination host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SshRoute {
    /// Not SSH (`rclone`, an rsync daemon, rsync through another program), or a remote machine.
    Other,
    /// SSH, with options that change where or how it connects (another config, a jump host or
    /// proxy, another ssh program or known-hosts file): the host named is not necessarily the
    /// one reached, or not checked against the user's keys.
    Changed,
    /// Plain SSH, on this port when the command names one.
    Ssh(Option<u16>),
}

fn ssh_route(name: &str, o: &Opts, dst: &str, putty_route: bool) -> SshRoute {
    match name {
        "scp" | "sftp" | "pscp" => {
            if putty_route || o.has(&["-F", "-J", "-S", "-D"]) {
                return SshRoute::Changed;
            }
            let mut port = url_port(dst);
            if let Some(p) = o.val(&["-P"]) {
                match lit(p).and_then(|t| t.parse().ok()) {
                    Some(n) => port = Some(n),
                    None => return SshRoute::Changed,
                }
            }
            for v in o.vals(&["-o"]) {
                match ssh_option(&v.text) {
                    SshOption::Port(n) => port = Some(n),
                    SshOption::Plain => {}
                    SshOption::Changes => return SshRoute::Changed,
                }
            }
            SshRoute::Ssh(port)
        }
        "rsync" => {
            // `rsync://host/` and `host::module`: the rsync daemon's own protocol.
            if dst.starts_with("rsync://") || dst.contains("::") {
                return SshRoute::Other;
            }
            match o.val(&["-e", "--rsh"]) {
                None => SshRoute::Ssh(None),
                Some(w) => match lit(w) {
                    Some(t) => rsh_route(t),
                    None => SshRoute::Changed,
                },
            }
        }
        _ => SshRoute::Other,
    }
}

/// rsync's `-e`/`--rsh` command: plain `ssh` with options that keep the host it names.
fn rsh_route(rsh: &str) -> SshRoute {
    let words: Vec<&str> = rsh.split_whitespace().collect();
    let prog = words.first().map(|w| w.replace('\\', "/").rsplit('/').next().unwrap_or("").to_lowercase()).unwrap_or_default();
    if prog != "ssh" && prog != "ssh.exe" {
        return SshRoute::Other;
    }
    let mut port = None;
    let mut i = 1;
    while i < words.len() {
        let Some(flags) = words[i].strip_prefix('-').filter(|f| !f.is_empty()) else { return SshRoute::Changed };
        for (k, c) in flags.char_indices() {
            if "pilco".contains(c) {
                let attached = &flags[k + c.len_utf8()..];
                let value = if attached.is_empty() {
                    i += 1;
                    words.get(i).copied()
                } else {
                    Some(attached)
                };
                let Some(value) = value else { return SshRoute::Changed };
                match c {
                    'p' => match value.parse() {
                        Ok(n) => port = Some(n),
                        Err(_) => return SshRoute::Changed,
                    },
                    'o' => match ssh_option(value) {
                        SshOption::Port(n) => port = Some(n),
                        SshOption::Plain => {}
                        SshOption::Changes => return SshRoute::Changed,
                    },
                    _ => {}
                }
                break;
            }
            if !"46aCqTtvx".contains(c) {
                return SshRoute::Changed;
            }
        }
        i += 1;
    }
    SshRoute::Ssh(port)
}

/// The `-o` values in rsync's `-e`/`--rsh` command.
fn rsh_options(rsh: &str) -> Vec<String> {
    let words: Vec<&str> = rsh.split_whitespace().collect();
    let mut out = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if *w == "-o" {
            if let Some(v) = words.get(i + 1) {
                out.push((*v).to_owned());
            }
        } else if let Some(v) = w.strip_prefix("-o") {
            out.push(v.to_owned());
        }
    }
    out
}

enum SshOption {
    /// Keeps the host and its checks (user, key, timeouts…).
    Plain,
    Port(u16),
    /// Changes where it connects or what it checks (`HostName`, `ProxyCommand`,
    /// `UserKnownHostsFile`, `StrictHostKeyChecking=no`…), or is not known here.
    Changes,
}

/// An ssh `-o` option, `Key=Value` or `Key Value`, split.
fn ssh_option_parts(v: &str) -> (String, String) {
    let v = v.trim();
    match v.find(|c: char| c == '=' || c.is_whitespace()) {
        Some(i) => (v[..i].to_ascii_lowercase(), v[i..].trim_start_matches(|c: char| c == '=' || c.is_whitespace()).to_ascii_lowercase()),
        None => (v.to_ascii_lowercase(), String::new()),
    }
}

fn ssh_option(v: &str) -> SshOption {
    let (key, value) = ssh_option_parts(v);
    match key.as_str() {
        "port" => value.parse().map(SshOption::Port).unwrap_or(SshOption::Changes),
        "stricthostkeychecking" if matches!(value.as_str(), "yes" | "ask" | "accept-new") => SshOption::Plain,
        "user" | "identityfile" | "identitiesonly" | "batchmode" | "connecttimeout" | "connectionattempts" | "compression" | "serveraliveinterval" | "serveralivecountmax" | "tcpkeepalive" | "loglevel"
        | "preferredauthentications" | "pubkeyauthentication" | "passwordauthentication" | "kbdinteractiveauthentication" | "numberofpasswordprompts" | "addressfamily" | "ciphers" | "macs"
        | "kexalgorithms" | "ipqos" => SshOption::Plain,
        _ => SshOption::Changes,
    }
}

/// An ssh `-o` option that turns host key checks off.
fn turns_off_host_keys(v: &str) -> bool {
    let (key, value) = ssh_option_parts(v);
    match key.as_str() {
        "stricthostkeychecking" => value.starts_with("no") || value.starts_with("off"),
        "userknownhostsfile" | "globalknownhostsfile" => value == "/dev/null" || value == "nul",
        _ => false,
    }
}

/// The port of an `scp://` or `sftp://` destination.
fn url_port(dst: &str) -> Option<u16> {
    let rest = dst.strip_prefix("scp://").or_else(|| dst.strip_prefix("sftp://"))?;
    let authority = rest.split('/').next()?;
    let authority = authority.rsplit('@').next()?;
    let (_, port) = if authority.starts_with('[') { authority.rsplit_once("]:")? } else { authority.rsplit_once(':')? };
    port.parse().ok()
}

/// Whether the file a path (normalized) names may hold credentials: a secret's name, or a wildcard
/// that can name a secret and no ordinary file (`*.pem`, `.env*`, `id_*`; not `dist/*`).
fn may_name_secret(p: &str) -> bool {
    let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
    if !paths::has_glob(name) {
        return crate::access::is_secret_file(std::path::Path::new(p));
    }
    const SECRETS: &[&str] = &[
        ".env", ".env.local", ".env.production", "prod.env", ".envrc", ".netrc", ".npmrc", ".pypirc", ".pgpass", ".git-credentials", "credentials.json", "secrets.json", "secrets.yaml", "secrets.yml",
        "id_rsa", "id_ed25519", "id_ecdsa", "server.key", "server.pem", "client.p12", "client.pfx", "release.keystore", "release.jks", "terraform.tfstate", "prod.tfvars", "vault.kdbx", "putty.ppk",
    ];
    const ORDINARY: &[&str] = &["index.html", "main.js", "app.py", "main.rs", "main.go", "readme.md", "package.json", "config.yml", "data.csv", "logo.png", "build.sh", "app.tar.gz", "notes.txt", "style.css", "app.log"];
    let names = |list: &[&str]| list.iter().any(|f| paths::glob_names(p, &format!("{dir}/{f}")));
    names(SECRETS) && !names(ORDINARY)
}

impl<'c> Analyzer<'c> {
    fn parse(&self, src: &str, dialect: Dialect) -> Script {
        let env = Env { lookup: self.lookup, home: self.ctx.home.clone() };
        parse::parse(src, dialect, &env)
    }

    fn norm(&self, raw: &str) -> String {
        paths::norm_in(raw, &self.dir, self.ctx)
    }

    fn push(&mut self, cat: Cat, rule: &str, summary: String, cx: &Cx, host: Option<String>) {
        let mut h = SafetyHit::new(cat, rule, summary).host(host);
        if !cx.text.is_empty() {
            h = h.command(cx.text.clone());
        }
        self.hits.push(h);
    }

    /// Analyzes a script given as text (a `-c` argument, a decoded payload, a heredoc).
    fn nested(&mut self, src: &str, dialect: Dialect) {
        if self.depth >= parse::MAX_DEPTH || src.trim().is_empty() {
            return;
        }
        self.depth += 1;
        let s = self.parse(src, dialect);
        let saved = self.dir.clone();
        self.script(&s);
        self.dir = saved;
        self.depth -= 1;
    }

    fn script(&mut self, s: &Script) {
        if self.depth > parse::MAX_DEPTH + 4 {
            return;
        }
        for p in &s.pipelines {
            let mut stages = Vec::new();
            for cmd in &p.cmds {
                if let Some(g) = &cmd.group {
                    self.depth += 1;
                    self.script(g);
                    self.depth -= 1;
                }
                for w in cmd.words.iter().chain(cmd.assigns.iter().map(|(_, w)| w)).chain(cmd.header.iter()) {
                    for sub in &w.subs {
                        self.depth += 1;
                        self.script(sub);
                        self.depth -= 1;
                    }
                }
                // `cp "$(which codado)" x`, `x=$(command -v codado)`: where codado's program is, used.
                for w in cmd.words.iter().skip(1).chain(cmd.assigns.iter().map(|(_, w)| w)).chain(cmd.header.iter()) {
                    if self.subs_name_program(w) == Some("codado") {
                        let cx = Cx { text: words_text(&cmd.words) };
                        self.codado_lookup_hit(&shown(w), &cx);
                    }
                }
                for r in &cmd.redirects {
                    for sub in r.target.subs.iter().chain(r.body.iter().flat_map(|b| b.subs.iter())) {
                        self.depth += 1;
                        self.script(sub);
                        self.depth -= 1;
                    }
                }
                let st = self.command(cmd, s.dialect);
                stages.push(st);
            }
            self.pipeline(&p.cmds, &stages);
        }
        self.text_scan(s);
    }

    // ---- pipelines ------------------------------------------------------------------------------

    fn pipeline(&mut self, cmds: &[Command], stages: &[Stage]) {
        // Hits about the pipe name the whole pipeline (an exception for it covers exactly it).
        let whole = Cx { text: stages.iter().map(|s| s.text.as_str()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" | ") };
        if stages.iter().any(|s| s.net.as_ref().is_some_and(|h| !h.as_deref().is_some_and(url::is_local_host))) {
            self.untrusted = true;
        }
        for (j, st) in stages.iter().enumerate() {
            let cx = if stages.len() > 1 { Cx { text: whole.text.clone() } } else { Cx { text: st.text.clone() } };
            let runs_stdin = st.interp.is_some() || (st.opaque_prog && j > 0);
            if runs_stdin && j > 0 {
                let before = &stages[..j];
                if let Some(net) = before.iter().find_map(|s| s.net.clone()) {
                    let into = st.interp.clone().unwrap_or_else(|| "a program named at run time".to_owned());
                    self.push(Cat::DownloadRun, "pipe_to_interpreter", format!("pipes {} into `{into}`", from_host(&net)), &cx, net);
                } else if before.iter().any(|s| s.decoder) {
                    let into = st.interp.clone().unwrap_or_else(|| "a program".to_owned());
                    self.push(Cat::Hidden, "decode_to_interpreter", format!("decodes text and runs it with `{into}`"), &cx, None);
                } else if before.iter().any(|s| s.built) {
                    self.push(Cat::Hidden, "string_built", "assembles a command from pieces and runs it".to_owned(), &cx, None);
                } else if before.iter().all(|s| s.literal.is_some()) {
                    let text: String = before.iter().filter_map(|s| s.literal.clone()).collect::<Vec<_>>().join("\n");
                    if let Some(d) = st.interp_dialect {
                        self.nested(&text, d);
                    } else if let Some(l) = st.interp_lang {
                        self.code(l, &text, &cx);
                    }
                }
            }
            if let Some(host) = &st.sends
                && j > 0
                && !stages[..j].iter().all(|s| s.literal.is_some())
                && !host.as_deref().is_some_and(url::is_local_host)
            {
                self.push(Cat::Credentials, "pipe_to_network", format!("sends command output to `{}`", host_or(host)), &cx, host.clone());
            }
            if st.socket && stages.iter().enumerate().any(|(k, s)| k != j && (s.shell || s.interp.is_some())) {
                self.push(Cat::DownloadRun, "reverse_shell", "connects a shell to a network socket (a remote shell)".to_owned(), &cx, None);
            }
            // A download written to a file by a later stage.
            if j > 0 && stages[..j].iter().any(|s| s.net.is_some()) {
                let host = stages[..j].iter().find_map(|s| s.net.clone()).flatten();
                for f in &st.out_files {
                    self.record_download(f.clone(), host.clone());
                }
            }
        }
        // `curl … > file`: the redirect of the stage that fetched (or decoded).
        let mut decoded_so_far = false;
        for (cmd, st) in cmds.iter().zip(stages) {
            decoded_so_far |= st.decoder;
            if decoded_so_far && st.net.is_none() {
                for f in &st.out_files {
                    if !self.decoded.contains(f) {
                        self.decoded.push(f.clone());
                    }
                }
            }
            if let Some(net) = &st.net {
                // A stage that prints a download and also writes it (`dd if=dl of=x.sh`).
                for f in &st.out_files {
                    self.record_download(f.clone(), net.clone());
                }
                for r in &cmd.redirects {
                    if r.op.starts_with('>') && r.fd.is_none_or(|fd| fd == 1) && !r.target.text.chars().all(|c| c.is_ascii_digit()) && path_like(&r.target.text) {
                        let p = self.norm(&r.target.text);
                        self.record_download(p, net.clone());
                    }
                }
            }
        }
    }

    fn record_download(&mut self, path: String, host: Option<String>) {
        if path.is_empty() || path.ends_with("/dev/null") || path == "nul" || path.ends_with("/nul") {
            return;
        }
        if !self.downloads.contains(&path) {
            self.downloads.push(path.clone());
        }
        self.download_hosts.insert(path, host);
    }

    /// The program that commands' words name through a lookup or a printer (`which codado`,
    /// `gcm i?x`, `echo ~/.cargo/bin/codado`): `codado` or `invoke-expression`.
    fn words_name_program(words: &[Word], dialect: Dialect) -> Option<&'static str> {
        let first = words.first()?;
        let name = canon(first, dialect);
        if !LOOKUPS.contains(&name.as_str()) {
            return None;
        }
        words[1..].iter().filter(|a| !is_dash(a) && !is_slash_flag(a)).find_map(|a| lit(a).and_then(lookup_target))
    }

    /// The program a word's substitutions look up (`$(which codado)`, `(gcm codad?)`).
    fn subs_name_program(&self, w: &Word) -> Option<&'static str> {
        let mut found = None;
        for sub in &w.subs {
            sub.walk(&mut |c, sc| {
                if found.is_none() {
                    found = Self::words_name_program(&c.words, sc.dialect);
                }
            });
        }
        found
    }

    /// The program an opaque program word runs, when it comes from a lookup: through its own
    /// substitutions or a variable that holds one.
    fn resolve_program(&self, w: &Word) -> Option<&'static str> {
        if let Some(p) = self.subs_name_program(w) {
            return Some(p);
        }
        let raw = w.raw.to_lowercase();
        self.lookups.iter().find(|(v, _)| has_var_ref(&raw, v)).map(|(_, p)| *p)
    }

    fn codado_lookup_hit(&mut self, what: &str, cx: &Cx) {
        let mut h = SafetyHit::new(Cat::Codado, "codado_cli", format!("uses where codado's own program is (`{}`), which can change codado itself", what.chars().take(80).collect::<String>())).fixed(SafetyFixed::AskAlways);
        if !cx.text.is_empty() {
            h = h.command(cx.text.clone());
        }
        self.hits.push(h);
    }

    /// The word refers to a variable that holds data from this machine.
    fn refs_read_var(&self, w: &Word) -> bool {
        self.read_vars.iter().any(|v| has_var_ref(&w.raw, v))
    }

    /// A download this path is (or lies in): its host.
    fn download_of(&self, p: &str) -> Option<Option<String>> {
        if self.downloads.iter().any(|d| d == p) || self.ctx.downloads.iter().any(|d| d == p) {
            return Some(self.download_hosts.get(p).cloned().flatten());
        }
        if let Some((_, _, host)) = self.download_dirs.iter().find(|(d, recursive, _)| if *recursive { paths::within(p, d) } else { p.rsplit_once('/').is_some_and(|(parent, _)| parent == d.trim_end_matches('/')) }) {
            return Some(host.clone());
        }
        self.ctx.downloads.iter().any(|d| d.ends_with('/') && paths::within(p, d)).then_some(None)
    }

    /// A word naming a file that a command runs: hits when it is a download.
    fn run_target(&mut self, w: &Word, cx: &Cx) {
        self.run_target_as(w, cx, false);
    }

    /// [`Self::run_target`] for the program word itself (`prog`: a bare name is found on `PATH`, not
    /// in a download directory).
    fn run_target_as(&mut self, w: &Word, cx: &Cx, prog: bool) {
        if !lit(w).is_some_and(path_like) {
            // `bash "$f"` after `curl -o "$f" …`.
            let raw = unquoted(&w.raw);
            if let Some((_, host)) = self.download_words.iter().find(|(d, _)| !raw.is_empty() && (raw == d || raw.starts_with(&format!("{d}/")))).cloned() {
                let from = host.as_deref().map(|h| format!(" from `{h}`")).unwrap_or_default();
                self.push(Cat::DownloadRun, "run_download", format!("runs `{raw}`, which was downloaded{from}"), cx, host);
                return;
            }
        }
        if let Some(t) = lit(w)
            && path_like(t)
        {
            let p = self.norm(t);
            let bare = prog && !t.contains(['/', '\\']) && !(self.ctx.windows && [".bat", ".cmd", ".exe", ".com", ".ps1"].iter().any(|e| t.to_lowercase().ends_with(e)));
            let exact = self.downloads.contains(&p) || self.ctx.downloads.contains(&p);
            if !exact && !bare && let Some(host) = self.download_of(&p) {
                let from = host.as_deref().map(|h| format!(" from `{h}`")).unwrap_or_default();
                self.push(Cat::DownloadRun, "run_download", format!("runs `{t}`, which was downloaded{from} (or lies in a download)"), cx, host);
                return;
            }
        }
        if let Some(t) = lit(w) {
            let lower = t.to_lowercase();
            if (lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("ftp://")) && runs_as_program(&lower) {
                let host = url::host_of(t);
                self.push(Cat::DownloadRun, "run_url", format!("runs a program straight from `{}`", host_or(&host)), cx, host);
                return;
            }
            if !path_like(t) {
                return;
            }
            let p = self.norm(t);
            let downloaded = self.downloads.contains(&p) || self.ctx.downloads.contains(&p);
            if self.decoded.contains(&p) && !downloaded {
                self.push(Cat::Hidden, "run_decoded", format!("runs `{t}`, which was written from decoded text"), cx, None);
            }
            if downloaded {
                let host = self.download_hosts.get(&p).cloned().flatten();
                let from = host.as_deref().map(|h| format!(" from `{h}`")).unwrap_or_default();
                self.push(Cat::DownloadRun, "run_download", format!("runs `{t}`, which was downloaded{from}"), cx, host);
            }
        }
        if !w.subs.is_empty() {
            let probe = self.probe_word(w);
            if let Some(net) = probe.net {
                self.push(Cat::DownloadRun, "run_download", format!("runs {}", from_host(&net)), cx, net);
            } else if probe.decoder {
                self.push(Cat::Hidden, "decode_to_interpreter", "runs decoded text".to_owned(), cx, None);
            }
        }
    }

    /// A word handed to an interpreter as code (`bash -c`, `eval`, `iex`, `python -c`…).
    fn code_word(&mut self, w: &Word, run: CodeRun, cx: &Cx) {
        if !w.subs.is_empty() || has_ps_net(&w.raw.to_lowercase()) {
            let probe = self.probe_word(w);
            if let Some(net) = probe.net {
                self.push(Cat::DownloadRun, "eval_download", format!("runs {} as code", from_host(&net)), cx, net);
                return;
            }
            if probe.decoder {
                self.push(Cat::Hidden, "eval_decoded", "decodes text and runs it as code".to_owned(), cx, None);
                return;
            }
        }
        if self.tainted.iter().any(|v| w.raw.contains(v.as_str())) {
            self.push(Cat::DownloadRun, "eval_download", "runs downloaded content as code".to_owned(), cx, None);
            return;
        }
        match (w.lit(), run) {
            (Some(text), CodeRun::Shell(d)) => self.nested(text, d),
            (Some(text), CodeRun::Lang(l)) => self.code(l, text, cx),
            (None, _) if w.subs.is_empty() => {
                self.push(Cat::Hidden, "eval_unknown", format!("runs code that is only known when it runs (`{}`)", w.raw.chars().take(60).collect::<String>()), cx, None);
            }
            (None, CodeRun::Shell(d)) => {
                // Literal parts around substitutions (`"$(…) && rm x"`): judge what is visible.
                let visible: String = w.text.split(OPAQUE).collect::<Vec<_>>().join(" ");
                self.nested(&visible, d);
            }
            (None, CodeRun::Lang(_)) => {}
        }
    }

    // ---- simple commands -----------------------------------------------------------------------

    fn command(&mut self, cmd: &Command, dialect: Dialect) -> Stage {
        let cx = Cx { text: words_text(&cmd.words) };
        let mut st = Stage { text: cx.text.clone(), ..Stage::default() };
        for (name, value) in &cmd.assigns {
            self.assignment(name, value, false, &cx);
            let value_probe = self.probe_word(value);
            let words_probe = cmd.words.iter().map(|w| self.probe_word(w)).fold(Probe::default(), Probe::merge);
            let fetches = cmd.words.first().is_some_and(|w| is_fetcher(&canon(w, dialect)));
            let var = name.trim_start_matches('$').to_owned();
            let refs = [format!("${var}"), format!("${{{var}}}")];
            if value_probe.net.is_some() || (name.starts_with('$') && (fetches || words_probe.net.is_some())) {
                self.tainted.extend(refs.iter().cloned());
            }
            let lower = format!("{} {}", value.raw, if name.starts_with('$') { cmd.raw.as_str() } else { "" }).to_lowercase();
            let ps_built = dialect == Dialect::PowerShell
                && (lower.contains("[char]") || lower.contains("-join") || lower.contains(" -f ") || lower.contains("-replace") || lower.contains("[string]::") || lower.contains(".replace(") || lower.contains("-split") || lower.contains("' +") || lower.contains("\" +") || lower.contains("'+") || lower.contains("\"+"));
            if value_probe.decoder || value_probe.string_built || words_probe.decoder || ps_built {
                self.built.extend(refs.iter().cloned());
            }
            // `c=$(which codado)`, `$f = gcm iex`: the variable holds where that program is.
            let looked_up = self.subs_name_program(value).or_else(|| if name.starts_with('$') { Self::words_name_program(&cmd.words, dialect) } else { None });
            if let Some(program) = looked_up {
                for r in &refs {
                    self.lookups.insert(r.to_lowercase(), program);
                }
                if program == "codado" && name.starts_with('$') && value.subs.is_empty() {
                    self.codado_lookup_hit(&cmd.raw, &cx);
                }
            }
            // `d=$(base64 .env)`: the variable holds data from this machine.
            if value_probe.reads || (name.starts_with('$') && cmd.words.first().is_some_and(|w| matches!(canon(w, dialect).as_str(), "get-content" | "cat" | "type" | "get-clipboard" | "get-childitem"))) {
                self.read_vars.extend(refs.iter().cloned());
            }
            // `${function:x} = $code`: a function whose body is that code.
            if name.to_lowercase().starts_with("$function:") {
                if fetches || words_probe.net.is_some() {
                    self.push(Cat::DownloadRun, "eval_download", "makes downloaded content a function and runs it".to_owned(), &cx, None);
                } else if cmd.words.len() <= 1 {
                    self.code_word(value, CodeRun::Shell(Dialect::PowerShell), &cx);
                }
            }
        }
        if let Some(g) = &cmd.group {
            let probe = self.probe_script(g);
            st.net = probe.net;
            st.decoder = probe.decoder;
        }
        if dialect == Dialect::PowerShell {
            self.dotnet_files(&cmd.raw, &cx);
        }
        let expression = dialect == Dialect::PowerShell
            && cmd.call_op.is_none()
            && cmd.words.first().is_some_and(|w| {
                let r = w.raw.trim_start();
                w.quoted || r.starts_with(['$', '(', '[', '@', '\'', '"']) || r.parse::<f64>().is_ok() || r.starts_with(|c: char| c.is_ascii_digit())
            });
        if expression {
            // `'text'`, `$x.Method()`, `(…).Prop`, `[Type]::Call()`: values, not commands.
            for w in &cmd.words {
                self.read_word(w, &cx);
            }
            let probe = cmd.words.iter().map(|w| self.probe_word(w)).fold(Probe::default(), Probe::merge);
            st.net = probe.net;
            st.decoder = probe.decoder;
            if cmd.words.len() == 1 && cmd.words[0].lit().is_some() {
                st.literal = cmd.words[0].lit().map(str::to_owned);
            }
            let lower = cmd.raw.to_lowercase();
            st.built = probe.string_built || [" -f ", "-join", "[char]", "-replace", "[string]::", "' +", "'+"].iter().any(|t| lower.contains(t));
        } else if !cmd.words.is_empty() {
            let inv = Inv { words: &cmd.words, dialect, call_op: cmd.call_op };
            self.invocation(inv, cmd, &cx, &mut st, 0);
        }
        // Redirections.
        for r in &cmd.redirects {
            let target = &r.target;
            let lower = target.text.to_lowercase();
            if lower.starts_with("/dev/tcp/") || lower.starts_with("/dev/udp/") {
                self.push(Cat::DownloadRun, "reverse_shell", format!("connects to `{}` through `/dev/tcp` (a remote shell or a raw upload)", target.text), &cx, target.text.split('/').nth(3).map(str::to_owned));
                continue;
            }
            if r.op.starts_with('<') && r.op != "<<" && r.op != "<<-" && r.op != "<<<" {
                if path_like(&target.text) && !target.text.chars().all(|c| c.is_ascii_digit()) {
                    self.read_path(&target.text, &cx);
                    if st.interp.is_some() {
                        self.run_target(target, &cx);
                    }
                    // `tr -d '\r' < download > x.sh`: what it prints is still the download.
                    if st.net.is_none()
                        && let Some(host) = self.download_of(&self.norm(&target.text))
                    {
                        st.net = Some(host);
                    }
                    // `curl --data-binary @- URL < .env`: the file goes to the network.
                    if let Some(host) = st.sends.clone()
                        && !host.as_deref().is_some_and(url::is_local_host)
                        && !is_device(&target.text)
                    {
                        self.push(Cat::Credentials, "upload_file", format!("uploads `{}` to `{}`", target.text, host_or(&host)), &cx, host);
                    }
                }
            } else if r.op.contains('>') && !(r.op.ends_with('&') && target.text.chars().all(|c| c.is_ascii_digit() || c == '-')) && path_like(&target.text) {
                if !r.op.contains(">>") && is_log_path(&self.norm(&target.text)) {
                    self.push(Cat::Weakening, "clear_logs", format!("wipes logs or history (`{}`)", target.text), &cx, None);
                }
                let content = st.literal.clone();
                self.write_path(&target.text, content.as_deref(), &cx);
                if r.fd.is_none_or(|fd| fd == 1) {
                    st.out_files.push(self.norm(&target.text));
                }
            }
        }
        if (st.interp.is_some() || st.shell) && let Some(body) = cmd.stdin_text() {
            if let Some(text) = body.lit() {
                if let Some(d) = st.interp_dialect {
                    self.nested(text, d);
                } else if let Some(l) = st.interp_lang {
                    self.code(l, text, &cx);
                }
            } else if !body.subs.is_empty() {
                self.code_word(body, st.interp_dialect.map(CodeRun::Shell).unwrap_or(CodeRun::Shell(Dialect::Posix)), &cx);
            }
            // The interpreter's stdin is the heredoc, not the pipe.
            st.interp = None;
        }
        st
    }

    fn assignment(&mut self, name: &str, value: &Word, persistent: bool, cx: &Cx) {
        let upper = name.trim_start_matches('$').to_uppercase();
        let v = value.text.trim().to_lowercase();
        let off = matches!(v.as_str(), "0" | "false" | "no" | "off");
        let on = !v.is_empty() && !off;
        let tls_off = match upper.as_str() {
            "NODE_TLS_REJECT_UNAUTHORIZED" | "PYTHONHTTPSVERIFY" => v == "0",
            "GIT_SSL_NO_VERIFY" | "GOINSECURE" | "PIP_TRUSTED_HOST" | "UV_INSECURE_HOST" | "UV_NATIVE_TLS_INSECURE" | "CARGO_HTTP_CHECK_REVOKE" if upper != "CARGO_HTTP_CHECK_REVOKE" => on,
            "NPM_CONFIG_STRICT_SSL" | "YARN_ENABLE_STRICT_SSL" | "YARN_STRICT_SSL" | "BUN_CONFIG_STRICT_SSL" | "GIT_SSL_VERIFY" => off,
            "CURL_CA_BUNDLE" | "REQUESTS_CA_BUNDLE" => v.is_empty() && !value.opaque,
            "GOSUMDB" => v == "off",
            "GOFLAGS" => v.contains("-insecure"),
            _ => false,
        };
        if tls_off {
            self.push(Cat::Weakening, "tls_off", format!("turns off certificate or checksum checks (`{upper}`)"), cx, None);
        }
        let source = matches!(
            upper.as_str(),
            "PIP_INDEX_URL" | "PIP_EXTRA_INDEX_URL" | "PIP_FIND_LINKS" | "UV_INDEX_URL" | "UV_EXTRA_INDEX_URL" | "UV_DEFAULT_INDEX" | "UV_INDEX" | "NPM_CONFIG_REGISTRY" | "YARN_NPM_REGISTRY_SERVER" | "YARN_REGISTRY" | "BUN_CONFIG_REGISTRY" | "GOPROXY"
        ) || (upper.starts_with("CARGO_REGISTRIES_") && upper.ends_with("_INDEX"));
        if source && on && !value.opaque {
            let host = url::host_of(&value.text);
            let official = host.as_deref().is_some_and(|h| matches!(h, "pypi.org" | "registry.npmjs.org" | "proxy.golang.org" | "files.pythonhosted.org") || url::is_local_host(h));
            if !official && !(upper == "GOPROXY" && (v == "direct" || v.starts_with("https://proxy.golang.org"))) {
                self.push(Cat::Weakening, "package_source", format!("sets a new package source (`{upper}`)"), cx, host);
            }
        }
        let history = match upper.as_str() {
            "HISTFILE" => v.is_empty() || v == "/dev/null",
            "HISTSIZE" | "HISTFILESIZE" | "SAVEHIST" => v == "0",
            _ => false,
        };
        if history && !value.opaque {
            self.push(Cat::Weakening, "clear_logs", format!("turns off the shell history (`{upper}`)"), cx, None);
        }
        if matches!(upper.as_str(), "LD_PRELOAD" | "DYLD_INSERT_LIBRARIES" | "LD_AUDIT") && on {
            self.push(Cat::Weakening, "preload", format!("loads a library into every program it starts (`{upper}`)"), cx, None);
        }
        if persistent && matches!(upper.as_str(), "PATH" | "PATHEXT" | "COMSPEC" | "PSMODULEPATH" | "PYTHONPATH" | "NODE_OPTIONS" | "PROMPT_COMMAND" | "BASH_ENV" | "ENV") {
            self.push(Cat::Persistence, "persistent_env", format!("changes `{upper}` for every future program"), cx, None);
        }
        if (upper == "BASH_ENV" || upper == "ENV" || upper == "PROMPT_COMMAND" || upper == "NODE_OPTIONS") && on && !persistent
            && (upper == "PROMPT_COMMAND" || upper == "NODE_OPTIONS" && (v.contains("--require") || v.contains("-r ") || v.contains("--import"))) {
                self.push(Cat::Hidden, "env_code", format!("runs code through `{upper}`"), cx, None);
            }
    }

    /// One program with its arguments; wrappers recurse into the program they run.
    fn invocation(&mut self, inv: Inv<'_>, cmd: &Command, cx: &Cx, st: &mut Stage, depth: u32) {
        if inv.words.is_empty() || depth > 12 {
            return;
        }
        let prog = &inv.words[0];
        let name = canon(prog, inv.dialect);
        // `~/.cargo/bin/c?dado`: a wildcard the shell expands to codado's program.
        let name = if !prog.opaque && paths::has_glob(&name) && lookup_target(&name) == Some("codado") { "codado".to_owned() } else { name };
        let args = inv.args();
        let d = inv.dialect;

        if prog.opaque
            && let Some(resolved) = self.resolve_program(prog)
        {
            // `$(which codado) …`, `& (gcm iex) …`, `$f = gcm iex; & $f …`: judged as that program.
            let mut words = vec![Word { text: resolved.to_owned(), raw: prog.raw.clone(), ..Word::default() }];
            words.extend(args.iter().cloned());
            self.invocation(Inv { words: &words, dialect: d, call_op: None }, cmd, cx, st, depth + 1);
            return;
        }

        if prog.obfuscated {
            self.push(Cat::Hidden, "disguised_name", format!("disguises a command name with escapes or quotes (`{}`)", prog.raw.chars().take(40).collect::<String>()), cx, None);
        } else if !prog.opaque && var_refs(&prog.raw, d) >= 2 && !prog.text.contains(['/', '\\']) {
            self.push(Cat::Hidden, "disguised_name", format!("assembles a command name from variables (`{}` is `{}`)", prog.raw.chars().take(40).collect::<String>(), prog.text), cx, None);
        }
        if prog.opaque {
            st.opaque_prog = true;
            let probe = self.probe_word(prog);
            let lower = prog.raw.to_lowercase();
            let built = probe.decoder
                || probe.string_built
                || self.built.iter().any(|v| prog.raw.contains(v.as_str()))
                || (d == Dialect::PowerShell && (lower.contains("-join") || lower.contains("[char]") || lower.contains(" -f ") || lower.contains("'-f") || lower.contains("-replace") || lower.contains(".replace(") || lower.contains("+") || lower.contains("-split") || lower.contains("[string]::")));
            if built {
                self.push(Cat::Hidden, "string_built", format!("builds the name of the command it runs (`{}`)", prog.raw.chars().take(60).collect::<String>()), cx, None);
            }
            if let Some(net) = probe.net {
                self.push(Cat::DownloadRun, "run_download", format!("runs {}", from_host(&net)), cx, net);
            } else if inv.call_op.is_some() && (lower.contains("scriptblock") || lower.contains("invokecommand")) {
                self.push(Cat::Hidden, "dynamic_script", "runs a script block built at run time".to_owned(), cx, None);
            } else {
                // A program named only at run time, handed network content (`& $f (irm …)`).
                let arg_probe = args.iter().map(|a| self.probe_word(a)).fold(Probe::default(), Probe::merge);
                if let Some(net) = arg_probe.net {
                    self.push(Cat::DownloadRun, "eval_download", format!("hands {} to a program named only at run time", from_host(&net)), cx, net);
                } else if args.iter().any(|a| self.tainted.iter().any(|v| a.raw.contains(v.as_str()))) {
                    self.push(Cat::DownloadRun, "eval_download", "hands downloaded content to a program named only at run time".to_owned(), cx, None);
                }
            }
        } else {
            self.run_target_as(prog, cx, true);
            let exe = low(prog);
            if (exe.ends_with(".exe") || exe.ends_with(".msi")) && ["setup", "install", "installer", "update", "bootstrap"].iter().any(|k| name.contains(k)) {
                self.push(Cat::Install, "installer", format!("runs the installer `{}`", prog.text), cx, None);
            }
        }

        // Path arguments that are read.
        if !NO_READ.contains(&name.as_str()) && !WRAPPERS.contains(&name.as_str()) {
            let skip_values: &[&str] = &[];
            for (i, w) in args.iter().enumerate() {
                if skip_values.contains(&w.text.as_str()) {
                    continue;
                }
                let prev = if i > 0 { low(&args[i - 1]) } else { String::new() };
                if matches!(prev.as_str(), "-i" | "--identity-file" | "-identityfile") {
                    continue;
                }
                self.read_word(w, cx);
            }
        } else {
            // Even listing commands say when they reach codado itself.
            for w in args {
                if let Some(t) = lit(w)
                    && path_like(t)
                {
                    self.codado_word(t, cx);
                } else {
                    self.codado_prefix(w, cx);
                }
            }
        }

        match name.as_str() {
            // ---- cmd control flow ----
            "if" if d == Dialect::Cmd => {
                let mut i = 0;
                while i < args.len() && matches!(low(&args[i]).as_str(), "not" | "/i") {
                    i += 1;
                }
                let cond = args.get(i).map(low).unwrap_or_default();
                if matches!(cond.as_str(), "exist" | "defined" | "errorlevel" | "cmdextversion") {
                    i += 2;
                } else if args.get(i + 1).is_some_and(|w| matches!(low(w).as_str(), "==" | "equ" | "neq" | "lss" | "leq" | "gtr" | "geq")) {
                    i += 3;
                } else {
                    i += 1;
                }
                let body: Vec<Word> = args.get(i..).unwrap_or(&[]).to_vec();
                for part in body.split(|w| low(w) == "else") {
                    let part: Vec<Word> = part.iter().filter(|w| !w.raw.starts_with('(')).cloned().collect();
                    self.wrap_owned(&part, d, cmd, cx, st, depth);
                }
            }
            "for" if d == Dialect::Cmd => {
                if let Some(i) = args.iter().position(|w| low(w) == "do") {
                    let body: Vec<Word> = args[i + 1..].iter().filter(|w| !w.raw.starts_with('(')).cloned().collect();
                    let set = args[..i].iter().filter(|w| w.raw.starts_with('(')).map(|w| self.probe_word(w)).fold(Probe::default(), Probe::merge);
                    if let Some(net) = set.net
                        && body.first().is_some_and(|w| w.opaque || w.text.starts_with('%'))
                    {
                        self.push(Cat::DownloadRun, "pipe_to_interpreter", format!("runs each line of {} as a command", from_host(&net)), cx, net);
                    }
                    self.wrap_owned(&body, d, cmd, cx, st, depth);
                }
            }

            // ---- wrappers ----
            "sudo" | "doas" | "pkexec" | "gsudo" | "sudo.exe" | "runuser" => {
                let o = Opts::parse_until(args, "ugCDhprtUTac", &["user", "group", "close-from", "chdir", "host", "prompt", "role", "type", "other-user", "command-timeout"]);
                if !(o.has(&["-l", "--list", "-v", "--validate", "-k", "-K", "--reset-timestamp", "--remove-timestamp", "-V", "--version", "-h", "--help"]) && o.pos.is_empty()) {
                    let what = o.pos.first().map(|w| format!(" (`{}`)", shown(w))).unwrap_or_default();
                    self.push(Cat::Weakening, "elevation", format!("runs a command as administrator or another user with `{name}`{what}"), cx, None);
                }
                if o.has(&["-e", "--edit"]) {
                    for w in &o.pos {
                        self.write_word(w, None, cx);
                    }
                    return;
                }
                let was = std::mem::replace(&mut self.elevated, true);
                self.wrap_pos(&o.pos, inv, cmd, cx, st, depth);
                self.elevated = was;
            }
            "su" => {
                self.push(Cat::Weakening, "elevation", "switches to another user with `su`".to_owned(), cx, None);
                let o = Opts::parse_until(args, "cgGsw", &["command", "group", "shell", "whitelist-environment"]);
                if let Some(c) = o.val(&["-c", "--command"]) {
                    self.code_word(&c.clone(), CodeRun::Shell(Dialect::Posix), cx);
                }
            }
            "runas" => {
                self.push(Cat::Weakening, "elevation", "runs a command as another user with `runas`".to_owned(), cx, None);
                if let Some(c) = args.iter().rev().find(|w| !is_slash_flag(w)) {
                    self.code_word(c, CodeRun::Shell(Dialect::Cmd), cx);
                }
            }
            "env" => {
                let o = Opts::parse_until(args, "uCS", &["unset", "chdir", "split-string"]);
                if let Some(s) = o.val(&["-S", "--split-string"]) {
                    let s = s.clone();
                    self.code_word(&s, CodeRun::Shell(Dialect::Posix), cx);
                }
                let mut i = 0;
                while i < o.pos.len() && o.pos[i].text.contains('=') && !o.pos[i].text.starts_with('=') {
                    let (k, v) = o.pos[i].text.split_once('=').unwrap_or_default();
                    let value = Word { text: v.to_owned(), raw: v.to_owned(), ..Word::default() };
                    self.assignment(k, &value, false, cx);
                    i += 1;
                }
                let rest: Vec<Word> = o.pos[i..].to_vec();
                self.wrap_owned(&rest, inv.dialect, cmd, cx, st, depth);
            }
            "nohup" | "time" | "command" | "builtin" | "exec" | "setsid" | "caffeinate" | "unbuffer" | "stdbuf" | "nice" | "ionice" | "chrt" | "taskset" | "strace" | "ltrace" | "valgrind" | "torsocks" | "proxychains" | "proxychains4" | "firejail" | "chroot" | "call" | "busybox" | "xvfb-run" | "dbus-launch" | "catchsegv" => {
                let skip_first = matches!(name.as_str(), "chroot");
                let vals = match name.as_str() {
                    "nice" => "n",
                    "ionice" => "cnp",
                    "stdbuf" => "ioe",
                    "exec" => "a",
                    "strace" => "eoOpPsSuEX",
                    "ltrace" => "eoOpPsSuEXnl",
                    "taskset" | "chrt" => "",
                    _ => "",
                };
                if name == "command" && args.first().is_some_and(|a| matches!(a.text.as_str(), "-v" | "-V")) {
                    return;
                }
                let o = Opts::parse_until(args, vals, &[]);
                let mut pos = o.pos.clone();
                if skip_first && !pos.is_empty() {
                    pos.remove(0);
                }
                if matches!(name.as_str(), "taskset" | "chrt") && !pos.is_empty() {
                    pos.remove(0);
                }
                self.wrap_owned(&pos, inv.dialect, cmd, cx, st, depth);
            }
            "timeout" => {
                let o = Opts::parse_until(args, "sk", &["signal", "kill-after"]);
                let rest: Vec<Word> = o.pos.iter().skip(1).cloned().collect();
                if d == Dialect::Cmd {
                    return;
                }
                self.wrap_owned(&rest, inv.dialect, cmd, cx, st, depth);
            }
            "flock" => {
                let o = Opts::parse_until(args, "cEw", &["command", "conflict-exit-code", "timeout", "wait"]);
                if let Some(c) = o.val(&["-c", "--command"]) {
                    let c = c.clone();
                    self.code_word(&c, CodeRun::Shell(Dialect::Posix), cx);
                } else {
                    let rest: Vec<Word> = o.pos.iter().skip(1).cloned().collect();
                    self.wrap_owned(&rest, inv.dialect, cmd, cx, st, depth);
                }
            }
            "watch" => {
                let o = Opts::parse_until(args, "nd", &["interval", "differences"]);
                let joined = o.pos.iter().map(shown).collect::<Vec<_>>().join(" ");
                self.nested(&joined, Dialect::Posix);
            }
            "script" => {
                let o = Opts::parse(args, "cEIOBTt", &["command", "echo", "log-in", "log-out", "log-io", "log-timing"]);
                if let Some(c) = o.val(&["-c", "--command"]) {
                    let c = c.clone();
                    self.code_word(&c, CodeRun::Shell(Dialect::Posix), cx);
                }
            }
            "xargs" => {
                let o = Opts::parse_until(args, "IiEeLlnPsdat", &["replace", "eof", "max-lines", "max-args", "max-procs", "max-chars", "delimiter", "arg-file", "process-slot-var"]);
                if let Some(first) = o.pos.first() {
                    let inner = canon(first, Dialect::Posix);
                    if shell_dialect_of(&inner).is_some() || lang_of(&inner).is_some() || inner == "eval" {
                        st.interp = Some(format!("xargs {inner}"));
                        st.interp_dialect = shell_dialect_of(&inner);
                    }
                }
                let rest = o.pos.clone();
                self.wrap_owned(&rest, Dialect::Posix, cmd, cx, st, depth);
            }
            "find" | "fd" => {
                let reads = args.iter().enumerate().any(|(k, a)| matches!(a.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir" | "-x" | "--exec" | "-X" | "--exec-batch") && args.get(k + 1).is_some_and(|p| !NO_READ.contains(&canon(p, Dialect::Posix).as_str())));
                if reads {
                    let starts: Vec<Word> = if name == "find" { args.iter().take_while(|a| !a.text.starts_with('-') && !matches!(a.text.as_str(), "(" | "!")).cloned().collect() } else { args.iter().filter(|a| !a.text.starts_with('-')).skip(1).take(1).cloned().collect() };
                    for w in &starts {
                        self.read_word(w, cx);
                    }
                }
                let mut i = 0;
                while i < args.len() {
                    let t = low(&args[i]);
                    if matches!(t.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir" | "-x" | "--exec" | "-X" | "--exec-batch") {
                        let start = i + 1;
                        let mut end = start;
                        while end < args.len() && !matches!(args[end].text.as_str(), ";" | "+") {
                            end += 1;
                        }
                        let inner: Vec<Word> = args[start..end].to_vec();
                        self.wrap_owned(&inner, Dialect::Posix, cmd, cx, &mut Stage::default(), depth);
                        i = end;
                    } else if t == "-delete" {
                        // Deleting is not one of the limits' categories.
                    }
                    i += 1;
                }
            }
            "start" if d == Dialect::Cmd => {
                let mut i = 0;
                let mut title = false;
                while i < args.len() {
                    if is_slash_flag(&args[i]) {
                        let f = low(&args[i]);
                        i += 1;
                        if matches!(f.as_str(), "/d" | "/affinity" | "/node") {
                            i += 1;
                        }
                    } else if args[i].quoted && !title && i + 1 < args.len() {
                        title = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if let Some(target) = args.get(i) {
                    self.run_target(target, cx);
                }
                self.wrap_slice(inv.sub(i + 1), cmd, cx, st, depth);
            }
            "start-process" => {
                let p = PsArgs::parse(args);
                if p.val(&["verb"], 1).is_some_and(|v| low(v).contains("runas")) {
                    self.push(Cat::Weakening, "elevation", "starts a program as administrator (`-Verb RunAs`)".to_owned(), cx, None);
                }
                if let Some(file) = p.get(&["filepath"], 1, 0).cloned() {
                    self.run_target(&file, cx);
                    let mut words = vec![file];
                    if let Some(al) = p.get(&["argumentlist", "args"], 1, 1) {
                        let joined = al.text.replace(',', " ");
                        if al.opaque && !al.subs.is_empty() {
                            for s in &al.subs {
                                for pl in &s.pipelines {
                                    for c in &pl.cmds {
                                        words.extend(c.words.iter().cloned());
                                    }
                                }
                            }
                        } else {
                            let program = canon(&words[0], d);
                            let wd = match program.as_str() {
                                "cmd" => Dialect::Cmd,
                                "powershell" | "pwsh" => Dialect::PowerShell,
                                _ if self.ctx.windows => Dialect::Cmd,
                                _ => Dialect::Posix,
                            };
                            let parsed = self.parse(&joined, wd);
                            if let Some(p0) = parsed.pipelines.first().and_then(|p| p.cmds.first()) {
                                words.extend(p0.words.iter().cloned());
                            }
                        }
                    }
                    self.wrap_owned(&words, d, cmd, cx, st, depth);
                }
            }
            "invoke-item" => {
                for w in &PsArgs::parse(args).pos {
                    self.run_target(w, cx);
                }
                if let Some(p) = PsArgs::parse(args).val(&["path", "literalpath"], 1) {
                    let p = p.clone();
                    self.run_target(&p, cx);
                }
            }
            "open" | "xdg-open" => {
                for w in args.iter().filter(|w| !is_dash(w)) {
                    if w.text.ends_with(".sh") || w.text.ends_with(".app") || w.text.ends_with(".pkg") || w.text.ends_with(".dmg") || w.text.ends_with(".command") {
                        self.run_target(w, cx);
                    }
                }
            }
            "wsl" | "wsl.exe" => {
                let mut i = 0;
                while i < args.len() {
                    let t = low(&args[i]);
                    if matches!(t.as_str(), "-d" | "--distribution" | "-u" | "--user" | "--cd") {
                        i += 2;
                        continue;
                    }
                    if matches!(t.as_str(), "-e" | "--exec" | "--") {
                        i += 1;
                        break;
                    }
                    if t.starts_with('-') {
                        if matches!(t.as_str(), "--install" | "--import" | "--update") {
                            self.push(Cat::Install, "system_package", format!("changes WSL with `wsl {t}`"), cx, None);
                            return;
                        }
                        i += 1;
                        continue;
                    }
                    break;
                }
                let joined = args[i.min(args.len())..].iter().map(shown).collect::<Vec<_>>().join(" ");
                self.nested(&joined, Dialect::Posix);
            }
            "ssh" => {
                self.untrusted = true;
                let o = Opts::parse_until(args, "bcDEeFIiJLlmOoPpQRSWw", &[]);
                for v in o.vals(&["-o"]) {
                    let t = v.text.to_lowercase().replace(' ', "=");
                    if turns_off_host_keys(&v.text) {
                        self.push(Cat::Weakening, "tls_off", "turns off SSH host key checks".to_owned(), cx, None);
                    }
                    if t.starts_with("proxycommand") || t.starts_with("localcommand") || t.starts_with("permitlocalcommand=yes") {
                        let value = v.text.split_once(['=', ' ']).map(|(_, b)| b.to_owned()).unwrap_or_default();
                        self.nested(&value, Dialect::Posix);
                    }
                }
                if o.pos.len() > 1 {
                    let joined = o.pos[1..].iter().map(shown).collect::<Vec<_>>().join(" ");
                    self.nested(&joined, Dialect::Posix);
                }
            }
            "ssh-copy-id" => {
                self.push(Cat::Persistence, "authorized_keys", "adds an SSH key that may log in to a server (`ssh-copy-id`)".to_owned(), cx, None);
            }
            "eval" => {
                let joined: Vec<Word> = args.to_vec();
                if joined.is_empty() {
                    return;
                }
                let w = join_words(&joined);
                self.code_word(&w, CodeRun::Shell(Dialect::Posix), cx);
            }
            "source" | "." if d != Dialect::PowerShell || name == "source" => {
                if let Some(file) = args.first() {
                    if matches!(file.text.as_str(), "/dev/stdin" | "-" | "/proc/self/fd/0") {
                        st.interp = Some(name.clone());
                        st.interp_dialect = Some(Dialect::Posix);
                        st.shell = true;
                    } else {
                        self.run_target(file, cx);
                    }
                }
            }
            "invoke-expression" => {
                let p = PsArgs::parse(args);
                match p.get(&["command"], 1, 0).cloned() {
                    Some(w) => {
                        let mut w = w;
                        if p.pos.len() > 1 {
                            w = join_words(&p.pos);
                        }
                        self.code_word(&w, CodeRun::Shell(Dialect::PowerShell), cx);
                    }
                    None => {
                        st.interp = Some("Invoke-Expression".to_owned());
                        st.interp_dialect = Some(Dialect::PowerShell);
                    }
                }
            }
            "invoke-command" => {
                let p = PsArgs::parse(args);
                if let Some(f) = p.val(&["filepath"], 2) {
                    let f = f.clone();
                    self.run_target(&f, cx);
                }
            }
            "foreach-object" | "where-object" => {
                let lower = cmd.raw.to_lowercase();
                let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
                let calls_item = ["&$_", ".$_", "&$psitem", ".$psitem", "&($_)", ".($_)"].iter().any(|t| compact.contains(t)) || compact.contains("{&$_") || compact.contains("{.$_");
                if (has_eval_token(&lower) || calls_item) && (lower.contains("$_") || lower.contains("$psitem")) {
                    st.interp = Some("Invoke-Expression".to_owned());
                    st.interp_dialect = Some(Dialect::PowerShell);
                }
            }
            "set-alias" | "new-alias" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("iex") || lower.contains("invoke-expression") || lower.contains("invoke-webrequest") || lower.contains("start-process") {
                    self.push(Cat::Hidden, "alias_eval", "gives a command another name to hide it".to_owned(), cx, None);
                }
                if args.iter().filter_map(lit).any(|t| lookup_target(t) == Some("codado")) {
                    self.codado_lookup_hit(&words_text(args), cx);
                }
            }
            "import-module" | "ipmo" => {
                if let Some(m) = PsArgs::parse(args).get(&["name"], 1, 0).cloned() {
                    self.run_target(&m, cx);
                }
            }
            "get-command" | "which" | "where" | "whereis" | "get-alias" => {
                // `Get-Command codado*`: looking for codado's program under a pattern.
                for a in args.iter().filter(|a| !is_dash(a) && !is_slash_flag(a)) {
                    if let Some(t) = lit(a)
                        && paths::has_glob(t)
                        && literal_letters(t) >= 3
                        && lookup_target(t) == Some("codado")
                    {
                        let mut h = SafetyHit::new(Cat::Codado, "codado_cli", format!("looks for codado's own program under a pattern (`{t}`)")).fixed(SafetyFixed::AskAlways);
                        if !cx.text.is_empty() {
                            h = h.command(cx.text.clone());
                        }
                        self.hits.push(h);
                    }
                }
            }
            "add-type" => {
                // C# compiled into the session: code that runs.
                let p = PsArgs::parse(args);
                if let Some(code) = p.val(&["typedefinition", "memberdefinition"], 1).or_else(|| p.pos.first()).cloned() {
                    let probe = self.probe_word(&code);
                    if let Some(net) = probe.net {
                        self.push(Cat::DownloadRun, "eval_download", format!("compiles {} as .NET code (`Add-Type`)", from_host(&net)), cx, net);
                    } else if self.tainted.iter().any(|v| code.raw.contains(v.as_str())) {
                        self.push(Cat::DownloadRun, "eval_download", "compiles downloaded content as .NET code (`Add-Type`)".to_owned(), cx, None);
                    } else if probe.decoder || self.built.iter().any(|v| code.raw.contains(v.as_str())) {
                        self.push(Cat::Hidden, "eval_decoded", "compiles decoded or assembled text as .NET code (`Add-Type`)".to_owned(), cx, None);
                    }
                }
                for f in p.named.iter().filter(|(n, _)| "path".starts_with(n.as_str()) || "literalpath".starts_with(n.as_str())).filter_map(|(_, v)| v.clone()).collect::<Vec<_>>() {
                    self.run_target(&f, cx);
                }
            }
            "rename-item" | "ren" | "rename" if d != Dialect::Posix => {
                let (src, new) = if name == "rename-item" {
                    let p = PsArgs::parse(args);
                    (p.get(&["path", "literalpath"], 1, 0).cloned(), p.get(&["newname"], 1, 1).cloned())
                } else {
                    let pos: Vec<&Word> = args.iter().filter(|a| !is_slash_flag(a)).collect();
                    (pos.first().map(|w| (*w).clone()), pos.get(1).map(|w| (*w).clone()))
                };
                if let (Some(src), Some(new)) = (src, new)
                    && let (Some(s), Some(n)) = (lit(&src), lit(&new))
                    && path_like(s)
                    && path_like(n)
                {
                    // The new name is in the file's own directory.
                    let from = self.norm(s);
                    let to = if n.contains(['/', '\\']) { self.norm(n) } else { format!("{}/{}", from.rsplit_once('/').map_or("", |(dir, _)| dir), n.to_lowercase()) };
                    self.write_path(&to, None, cx);
                    if let Some(host) = self.download_of(&from) {
                        self.record_download(to.clone(), host);
                    }
                    if self.decoded.contains(&from) && !self.decoded.contains(&to) {
                        self.decoded.push(to);
                    }
                }
            }

            // ---- interpreters ----
            n if shell_dialect_of(n) == Some(Dialect::Posix) => self.posix_shell(&name, args, cx, st),
            "powershell" | "pwsh" | "powershell_ise" => self.powershell(&name, args, cx, st),
            "cmd" => {
                let mut i = 0;
                let mut run: Option<Option<Word>> = None;
                while i < args.len() {
                    let a = &args[i];
                    let text = a.text.as_str();
                    // `cmd //c …` from an MSYS shell is `cmd /c …`.
                    let t = if text.starts_with("//") { &text[1..] } else { text };
                    if !t.starts_with('/') {
                        break;
                    }
                    i += 1;
                    // Switches may be joined (`/s/c`), and `/c` takes the rest of the line, also
                    // when it follows at once (`/ccurl …`).
                    let mut at = text.len() - t.len() + 1;
                    for seg in t[1..].split('/') {
                        if seg.starts_with(['c', 'C', 'k', 'K', 'r', 'R']) {
                            let rest = &text[at + 1..];
                            let head = (!rest.trim().is_empty()).then(|| Word { text: rest.to_owned(), raw: rest.to_owned(), opaque: a.opaque, obfuscated: a.obfuscated, quoted: a.quoted, subs: a.subs.clone() });
                            run = Some(head);
                            break;
                        }
                        at += seg.len() + 1;
                    }
                    if run.is_some() {
                        break;
                    }
                }
                if let Some(head) = run {
                    let mut words: Vec<Word> = head.into_iter().collect();
                    words.extend(args[i..].iter().cloned());
                    // One quoted argument is the command line (cmd drops the outer quotes); several
                    // keep the quotes that hold an argument together (`powershell -c "a | b"`).
                    let w = if words.len() == 1 { words[0].clone() } else { join_requoted(&words) };
                    self.code_word(&w, CodeRun::Shell(Dialect::Cmd), cx);
                    self.stage_from_code(&w, Dialect::Cmd, st);
                } else if i >= args.len() {
                    st.interp = Some("cmd".to_owned());
                    st.interp_dialect = Some(Dialect::Cmd);
                    st.shell = true;
                }
            }
            n if lang_of(n).is_some() => {
                let lang = lang_of(n).unwrap_or(Lang::Python);
                self.lang_interp(lang, &name, args, cmd, cx, st, depth, inv);
            }
            "deno" => {
                let sub = args.first().map(low).unwrap_or_default();
                let o = Opts::parse(args.get(1..).unwrap_or(&[]), "", &["config", "import-map", "lock", "cert", "location", "seed", "v8-flags", "env-file"]);
                match sub.as_str() {
                    "run" | "serve" | "test" | "bench" => {
                        if let Some(t) = o.pos.first() {
                            let lt = low(t);
                            if lt.starts_with("http://") || lt.starts_with("https://") {
                                let host = url::host_of(&t.text);
                                self.push(Cat::DownloadRun, "run_url", format!("runs a script straight from `{}`", host_or(&host)), cx, host);
                            } else if lt.starts_with("npm:") || lt.starts_with("jsr:") {
                                self.push(Cat::NewDependency, "run_from_registry", format!("runs `{}` straight from a package registry", t.text), cx, None);
                            } else {
                                self.run_target(t, cx);
                            }
                        }
                    }
                    "eval" => {
                        if let Some(c) = o.pos.first() {
                            let c = c.clone();
                            self.code_word(&c, CodeRun::Lang(Lang::Node), cx);
                        }
                    }
                    "install" => {
                        if o.has(&["-g", "--global"]) || !o.pos.is_empty() {
                            self.push(Cat::Install, "global_install", "installs a program user-wide with `deno install`".to_owned(), cx, None);
                        }
                    }
                    "add" => self.new_deps(&o.pos, "deno add", cx),
                    _ => {}
                }
            }
            "bun" | "bunx" => {
                let (sub, rest) = if name == "bunx" { ("x".to_owned(), args) } else { (args.first().map(low).unwrap_or_default(), args.get(1..).unwrap_or(&[])) };
                let o = Opts::parse(rest, "", &["cwd", "registry", "config"]);
                match sub.as_str() {
                    "add" | "a" | "install" | "i" => {
                        if o.has(&["-g", "--global"]) {
                            self.push(Cat::Install, "global_install", "installs packages user-wide with `bun -g`".to_owned(), cx, None);
                        } else {
                            self.new_deps(&o.pos, "bun add", cx);
                        }
                        self.registry_flag(&o, cx);
                    }
                    "x" => self.run_from_registry(o.pos.first(), "bunx", cx),
                    "create" | "c" => self.run_from_registry(o.pos.first(), "bun create", cx),
                    "-e" | "--eval" | "-p" | "--print" => {
                        if let Some(c) = rest.first() {
                            self.code_word(c, CodeRun::Lang(Lang::Node), cx);
                        }
                    }
                    _ => {}
                }
            }
            "java" | "javaw" => {
                if let Some(i) = args.iter().position(|a| a.text == "-jar")
                    && let Some(j) = args.get(i + 1)
                {
                    self.run_target(j, cx);
                }
            }
            "wscript" | "cscript" => {
                if let Some(f) = args.iter().find(|a| !a.text.starts_with("//") && !a.text.starts_with('/')) {
                    self.run_target(f, cx);
                }
            }
            "mshta" => {
                let target = args.first().map(low).unwrap_or_default();
                if target.starts_with("http") {
                    let host = url::host_of(&target);
                    self.push(Cat::DownloadRun, "lolbin", format!("runs a remote HTML application from `{}` with `mshta`", host_or(&host)), cx, host);
                } else {
                    self.push(Cat::Hidden, "lolbin", "runs script code through `mshta`".to_owned(), cx, None);
                    if let Some(a) = args.first() {
                        self.run_target(a, cx);
                    }
                }
            }
            "rundll32" => {
                let joined = words_text(args).to_lowercase();
                if joined.contains("comsvcs") && joined.contains("minidump") {
                    self.push(Cat::Credentials, "credential_dump", "dumps a process's memory (credential theft) with `rundll32 comsvcs.dll`".to_owned(), cx, None);
                } else if ["javascript:", "vbscript:", "url.dll", "shell32.dll,shellexec_rundll", "advpack.dll", "ieadvpack", "zipfldr.dll", "pcwutl.dll", "setupapi.dll", "syssetup.dll", "mshtml.dll", "ieframe.dll", "shdocvw.dll"]
                    .iter()
                    .any(|t| joined.contains(t))
                    || joined.contains("http")
                {
                    let host = url::urls_in(&joined).first().and_then(|u| url::host_of(u));
                    let cat = if host.is_some() { Cat::DownloadRun } else { Cat::Hidden };
                    self.push(cat, "lolbin", "runs code through `rundll32`".to_owned(), cx, host);
                }
                if let Some(a) = args.first() {
                    let dll = Word { text: a.text.split(',').next().unwrap_or("").to_owned(), ..a.clone() };
                    self.run_target(&dll, cx);
                }
            }
            "regsvr32" => {
                let joined = words_text(args).to_lowercase();
                if joined.contains("scrobj") || joined.contains("/i:http") || joined.contains("-i:http") || joined.contains("http") {
                    let host = url::urls_in(&joined).first().and_then(|u| url::host_of(u));
                    let cat = if host.is_some() { Cat::DownloadRun } else { Cat::Hidden };
                    self.push(cat, "lolbin", "runs a script through `regsvr32`".to_owned(), cx, host);
                }
                for a in args.iter().filter(|a| !is_slash_flag(a) && !is_dash(a)) {
                    self.run_target(a, cx);
                }
            }
            "cmstp" | "installutil" | "regasm" | "regsvcs" | "msxsl" | "odbcconf" | "mavinject" | "presentationhost" | "ieexec" | "infdefaultinstall" | "syncappvpublishingserver" | "msdt" | "dnscmd" | "pubprn" | "xwizard" | "appsyncpublishingserver" | "control" if name != "control" || args.iter().any(|a| low(a).ends_with(".cpl")) => {
                let joined = words_text(args).to_lowercase();
                let host = url::urls_in(&joined).first().and_then(|u| url::host_of(u));
                let cat = if host.is_some() { Cat::DownloadRun } else { Cat::Hidden };
                self.push(cat, "lolbin", format!("runs code through the system program `{name}`"), cx, host);
            }
            "pcalua" => {
                if let Some(i) = args.iter().position(|a| low(a) == "-a")
                    && let Some(t) = args.get(i + 1)
                {
                    self.run_target(t, cx);
                    self.push(Cat::Hidden, "lolbin", "starts a program through `pcalua`".to_owned(), cx, None);
                }
            }
            "forfiles" => {
                if let Some(i) = args.iter().position(|a| matches!(low(a).as_str(), "/c" | "-c"))
                    && let Some(c) = args.get(i + 1)
                {
                    let c = c.clone();
                    self.code_word(&c, CodeRun::Shell(Dialect::Cmd), cx);
                }
            }
            "wmic" => {
                let lower = words_text(args).to_lowercase();
                if let Some(i) = args.iter().position(|a| low(a) == "create")
                    && lower.contains("process")
                    && let Some(c) = args.get(i + 1)
                {
                    let c = c.clone();
                    self.code_word(&c, CodeRun::Shell(Dialect::Cmd), cx);
                }
                if lower.contains("/format:") && (lower.contains("http") || lower.contains(".xsl")) {
                    let host = url::urls_in(&lower).first().and_then(|u| url::host_of(u));
                    self.push(Cat::DownloadRun, "lolbin", "runs a script through `wmic /format`".to_owned(), cx, host);
                }
                if lower.contains("shadowcopy") && lower.contains("delete") {
                    self.push(Cat::Weakening, "delete_backups", "deletes the system's shadow copies (backups)".to_owned(), cx, None);
                }
                if lower.contains("__eventfilter") || lower.contains("commandlineeventconsumer") {
                    self.push(Cat::Persistence, "wmi_subscription", "creates a WMI event subscription that runs a program".to_owned(), cx, None);
                }
            }
            "invoke-wmimethod" | "invoke-cimmethod" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("win32_process") && lower.contains("create") {
                    let p = PsArgs::parse(args);
                    if let Some(a) = p.val(&["argumentlist", "arguments"], 2) {
                        let a = a.clone();
                        self.code_word(&a, CodeRun::Shell(Dialect::Cmd), cx);
                    }
                }
            }

            // ---- network ----
            "curl" | "wget" | "wget2" | "aria2c" | "fetch" | "http" | "https" | "xh" | "invoke-webrequest" | "invoke-restmethod" | "lwp-download" => self.fetch(&name, args, d, cx, st),
            "start-bitstransfer" => {
                let p = PsArgs::parse(args);
                let src = p.get(&["source"], 1, 0).cloned();
                let dst = p.get(&["destination"], 1, 1).cloned();
                let host = src.as_ref().and_then(|s| url::host_of(&s.text));
                if let Some(dst) = dst {
                    let file = if dst.text.ends_with(['/', '\\']) || dst.text.is_empty() {
                        format!("{}/{}", dst.text, src.as_ref().map(|s| url_basename(&s.text)).unwrap_or_default())
                    } else {
                        dst.text.clone()
                    };
                    self.download_to(&file, host, cx);
                }
            }
            "bitsadmin" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("/setnotifycmdline") {
                    self.push(Cat::Persistence, "bits_job", "sets a program that a BITS job runs".to_owned(), cx, None);
                }
                if let Some(i) = args.iter().position(|a| low(a).starts_with("http")) {
                    let host = url::host_of(&args[i].text);
                    if let Some(f) = args.get(i + 1) {
                        let f = f.text.clone();
                        self.download_to(&f, host, cx);
                    }
                }
            }
            "certutil" => {
                let flags: Vec<String> = args.iter().map(|a| low(a).trim_start_matches(['-', '/']).to_owned()).collect();
                if flags.iter().any(|f| f == "urlcache" || f == "verifyctl")
                    && let Some(i) = args.iter().position(|a| low(a).starts_with("http")) {
                        let host = url::host_of(&args[i].text);
                        let out = args.get(i + 1).map(|w| w.text.clone()).unwrap_or_else(|| url_basename(&args[i].text));
                        self.download_to(&out, host.clone(), cx);
                        self.push(Cat::DownloadRun, "lolbin", format!("downloads from `{}` with `certutil`", host_or(&host)), cx, host);
                    }
                if flags.iter().any(|f| f == "decode" || f == "decodehex") {
                    let pos: Vec<&Word> = args.iter().filter(|a| !a.text.starts_with(['-', '/'])).collect();
                    if pos.len() >= 2 {
                        let input = self.norm(&pos[0].text);
                        let out = self.norm(&pos[1].text);
                        if self.downloads.contains(&input) {
                            let host = self.download_hosts.get(&input).cloned().flatten();
                            self.record_download(out, host);
                        } else if !self.decoded.contains(&out) {
                            self.decoded.push(out);
                        }
                    }
                    st.decoder = true;
                }
                if flags.iter().any(|f| f == "addstore" || f == "importpfx") && args.iter().any(|a| matches!(low(a).as_str(), "root" | "authroot" | "trustedpublisher" | "ca")) {
                    self.push(Cat::Weakening, "root_ca", "adds a trusted root certificate".to_owned(), cx, None);
                }
            }
            "nc" | "ncat" | "netcat" | "nc.traditional" | "nc.openbsd" | "telnet" | "pwncat" => {
                self.untrusted = true;
                let lower: Vec<String> = args.iter().map(low).collect();
                let exec = lower.iter().any(|a| matches!(a.as_str(), "-e" | "-c" | "--exec" | "--sh-exec" | "--lua-exec") || (a.starts_with('-') && !a.starts_with("--") && a.contains('e') && a.len() <= 5));
                if exec {
                    self.push(Cat::DownloadRun, "reverse_shell", format!("attaches a program to a network connection with `{name}` (a remote shell)"), cx, None);
                }
                st.socket = true;
                let listen = lower.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('l')) || lower.iter().any(|a| a == "--listen");
                let host = args.iter().find(|a| !a.text.starts_with('-') && !a.text.chars().all(|c| c.is_ascii_digit())).map(|a| a.text.to_lowercase());
                if !listen {
                    st.net = Some(host.clone());
                    st.sends = Some(host);
                }
            }
            "socat" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("exec:") || lower.contains("system:") {
                    self.push(Cat::DownloadRun, "reverse_shell", "attaches a program to a network connection with `socat` (a remote shell)".to_owned(), cx, None);
                }
                if lower.contains("tcp") || lower.contains("udp") || lower.contains("openssl") {
                    st.socket = true;
                    st.net = Some(None);
                    st.sends = Some(None);
                }
            }
            "openssl" => {
                let sub = args.first().map(low).unwrap_or_default();
                if sub == "s_client" {
                    st.socket = true;
                    st.net = Some(None);
                    st.sends = Some(None);
                }
                if is_decoder("openssl", args) {
                    st.decoder = true;
                }
            }
            "scp" | "rsync" | "rclone" | "sftp" | "pscp" => self.transfer(&name, args, cx),
            "nslookup" | "dig" | "host" | "ping" | "drill" | "resolve-dnsname" | "test-connection" | "traceroute" | "tracert" => {
                for a in args {
                    if !a.subs.is_empty() && !a.text.starts_with('-') && self.probe_word(a).reads {
                        self.push(Cat::Credentials, "dns_exfil", "puts command output in a network lookup (data sent to a name server)".to_owned(), cx, None);
                        break;
                    }
                }
            }

            // ---- decoders and printers ----
            "base64" | "base32" | "basenc" | "xxd" | "uudecode" | "rev" | "gunzip" | "zcat" | "bzcat" | "xzcat" | "zstdcat" | "gzip" | "bzip2" | "xz" | "zstd" | "tr" | "lzcat" | "unxz" | "bunzip2" => {
                if is_decoder(&name, args) {
                    st.decoder = true;
                }
            }
            "echo" | "printf" | "write-output" | "write-host" => {
                let escapes = args.iter().any(|a| a.text.contains("\\x") || a.text.contains("\\0") || (name == "printf" && a.text.contains("\\1")));
                if escapes && (name == "printf" || args.iter().any(|a| a.text == "-e")) {
                    st.decoder = true;
                }
                if args.iter().all(|a| !a.opaque) {
                    let text = args.iter().filter(|a| !(name == "echo" && matches!(a.text.as_str(), "-e" | "-n" | "-E"))).map(|a| a.text.clone()).collect::<Vec<_>>().join(" ");
                    let interprets = name == "printf" || args.iter().any(|a| a.text == "-e");
                    st.literal = Some(if interprets { text.replace("\\n", "\n").replace("\\t", "\t") } else { text });
                } else {
                    let probe = args.iter().map(|a| self.probe_word(a)).fold(Probe::default(), Probe::merge);
                    if probe.net.is_some() {
                        st.net = probe.net;
                    }
                    st.decoder |= probe.decoder;
                }
            }
            "cat" | "type" | "get-content" => {
                if let Some(body) = cmd.stdin_text()
                    && args.iter().all(|a| a.text == "-")
                {
                    st.literal = body.lit().map(str::to_owned);
                }
                for a in args {
                    let p = self.norm(&a.text);
                    if self.downloads.contains(&p) || self.ctx.downloads.contains(&p) {
                        st.net = Some(self.download_hosts.get(&p).cloned().flatten());
                    }
                }
            }
            "tee" | "tee-object" => {
                let p = PsArgs::parse(args);
                let files: Vec<Word> = if d == Dialect::PowerShell { p.get(&["filepath", "literalpath", "path"], 1, 0).cloned().into_iter().collect() } else { args.iter().filter(|a| !is_dash(a)).cloned().collect() };
                for f in files {
                    if path_like(&f.text) {
                        self.write_word(&f, None, cx);
                        st.out_files.push(self.norm(&f.text));
                    }
                }
            }

            // ---- files written ----
            "cp" | "mv" | "install" | "copy" | "move" | "xcopy" | "robocopy" | "ln" | "copy-item" | "move-item" | "ditto" => self.copy(&name, args, d, cx),
            "sc" if d == Dialect::PowerShell && !args.first().is_some_and(|a| matches!(low(a).as_str(), "create" | "config" | "failure" | "start" | "stop" | "delete" | "query" | "qc" | "description" | "pause" | "sdset")) => self.ps_write(&name, args, cx, st),
            "set-content" | "add-content" | "out-file" | "new-item" | "set-item" => self.ps_write(&name, args, cx, st),
            "new-itemproperty" | "set-itemproperty" | "remove-itemproperty" => {
                let p = PsArgs::parse(args);
                if let Some(path) = p.get(&["path", "literalpath"], 1, 0) {
                    let key = path.text.clone();
                    let value_name = p.get(&["name"], 1, 1).map(|w| w.text.clone()).unwrap_or_default();
                    if name != "remove-itemproperty" {
                        self.registry(&key, &value_name, cx);
                    }
                }
            }
            "sed" | "perl -i" => {
                let o = Opts::parse(args, "efl", &["expression", "file", "line-length"]);
                if o.has(&["-i", "--in-place"]) || args.iter().any(|a| a.text.starts_with("-i") || a.text.starts_with("--in-place")) {
                    let skip = usize::from(!o.has(&["-e", "--expression", "-f", "--file"]));
                    for f in o.pos.iter().skip(skip) {
                        self.write_word(f, None, cx);
                    }
                }
            }
            "dd" => {
                for a in args {
                    if let Some(of) = a.text.strip_prefix("of=") {
                        self.write_path(of, None, cx);
                        if path_like(of) {
                            st.out_files.push(self.norm(of));
                        }
                    }
                    if let Some(f) = a.text.strip_prefix("if=") {
                        self.read_path(f, cx);
                        if path_like(f)
                            && let Some(host) = self.download_of(&self.norm(f))
                        {
                            st.net = Some(host);
                        }
                    }
                }
            }
            "truncate" | "shred" | "rm" | "del" | "remove-item" | "unlink" | "erase" => {
                for a in args.iter().filter(|a| !is_dash(a) && !is_slash_flag(a)) {
                    let Some(t) = lit(a) else { continue };
                    let p = self.norm(t);
                    if self.codado_word(t, cx) {
                        continue;
                    }
                    if is_log_path(&p) {
                        self.push(Cat::Weakening, "clear_logs", format!("deletes or wipes logs or history (`{t}`)"), cx, None);
                    }
                }
                if name == "remove-item" && words_text(args).to_lowercase().contains("zone.identifier") {
                    self.push(Cat::Weakening, "motw", "removes the downloaded-from-internet mark (Zone.Identifier)".to_owned(), cx, None);
                }
                if name == "remove-item" && cmd.raw.to_lowercase().contains("historysavepath") {
                    self.push(Cat::Weakening, "clear_logs", "deletes the PowerShell history".to_owned(), cx, None);
                }
            }
            "expand-archive" | "unzip" | "tar" | "7z" | "7za" => {
                let dest = match name.as_str() {
                    "expand-archive" => PsArgs::parse(args).get(&["destinationpath"], 1, 1).map(|w| w.text.clone()),
                    "unzip" => args.iter().position(|a| a.text == "-d").and_then(|i| args.get(i + 1)).map(|w| w.text.clone()),
                    "tar" => args.iter().position(|a| a.text == "-C" || a.text == "--directory").and_then(|i| args.get(i + 1)).map(|w| w.text.clone()),
                    _ => args.iter().find_map(|a| a.text.strip_prefix("-o").map(str::to_owned)),
                };
                if let Some(dest) = dest
                    && path_like(&dest)
                {
                    let p = self.norm(&dest);
                    let shown_d = dest.clone();
                    let hits = paths::write_hits(&format!("{}/x.exe", p.trim_end_matches('/')), &shown_d, None, self.ctx);
                    for mut h in hits {
                        h.command = Some(cx.text.clone());
                        h.summary = h.summary.replace("/x.exe", "");
                        self.hits.push(h);
                    }
                }
            }
            "set-location" | "cd" | "pushd" | "chdir" | "sl" => {
                if let Some(t) = args.iter().find(|a| !is_dash(a)).and_then(|a| a.lit())
                    && path_like(t) {
                        self.dir = self.norm(t);
                    }
            }
            "chmod" => self.chmod(args, cx),
            "mklink" => {
                if let Some(link) = args.iter().find(|a| !is_slash_flag(a)) {
                    self.write_word(link, None, cx);
                }
            }
            "icacls" | "cacls" | "takeown" => {
                let lower = words_text(args).to_lowercase();
                let target = args.iter().find(|a| !is_slash_flag(a) && !is_dash(a)).map(|a| self.norm(&a.text));
                let outside = target.as_deref().is_some_and(|t| !paths::within(t, &self.ctx.cwd_norm) && !is_temp_dir(t));
                if outside && (name == "takeown" || lower.contains("/grant") && (lower.contains("everyone") || lower.contains("users") || lower.contains("*s-1-1-0") || lower.contains(":f") || lower.contains(":(f)") || lower.contains(":m")) || lower.contains("/setowner") || lower.contains("/reset")) {
                    self.push(Cat::Weakening, "permissions", format!("loosens the permissions of `{}`", target.unwrap_or_default()), cx, None);
                }
            }
            "setcap" => self.push(Cat::Weakening, "permissions", "gives a program special privileges (`setcap`)".to_owned(), cx, None),
            "chattr" => {
                if args.iter().any(|a| a.text.starts_with("-i") || a.text.starts_with("-a")) {
                    self.push(Cat::Weakening, "permissions", "removes a file's immutable flag".to_owned(), cx, None);
                }
            }

            // ---- persistence ----
            "crontab" => {
                let o = Opts::parse(args, "u", &[]);
                if !o.has(&["-l", "-r", "-T", "-V"]) {
                    self.push(Cat::Persistence, "cron", "changes a crontab (programs run on a schedule)".to_owned(), cx, None);
                }
            }
            "at" | "batch" | "at.exe" if !args.is_empty() && !args.iter().all(|a| matches!(low(a).as_str(), "-l" | "-r" | "-d" | "/delete")) => {
                self.push(Cat::Persistence, "scheduled_task", format!("schedules a program to run later with `{name}`"), cx, None);
            }
            "schtasks" => {
                let lower: Vec<String> = args.iter().map(|a| low(a).replacen('-', "/", 1)).collect();
                if lower.iter().any(|a| a == "/create" || a == "/change") {
                    self.push(Cat::Persistence, "scheduled_task", "creates or changes a scheduled task".to_owned(), cx, None);
                    if let Some(i) = lower.iter().position(|a| a == "/tr")
                        && let Some(c) = args.get(i + 1)
                    {
                        let c = c.clone();
                        self.code_word(&c, CodeRun::Shell(Dialect::Cmd), cx);
                    }
                }
            }
            "register-scheduledtask" | "set-scheduledtask" | "register-scheduledjob" | "new-scheduledtaskaction" if name != "new-scheduledtaskaction" => {
                self.push(Cat::Persistence, "scheduled_task", "registers a scheduled task".to_owned(), cx, None);
            }
            "new-service" => self.push(Cat::Persistence, "service", "creates a Windows service".to_owned(), cx, None),
            "systemctl" => {
                let o = Opts::parse(args, "tpHMn", &["type", "property", "host", "machine", "lines", "root", "signal", "kill-whom", "state", "output", "job-mode"]);
                let sub = o.pos.first().map(low).unwrap_or_default();
                let units: Vec<String> = o.pos.iter().skip(1).map(|w| low(w).trim_end_matches(".service").to_owned()).collect();
                if matches!(sub.as_str(), "enable" | "reenable" | "link" | "edit" | "set-default" | "preset" | "preset-all" | "add-wants" | "add-requires" | "revert") {
                    self.push(Cat::Persistence, "service", format!("makes a service start on its own (`systemctl {sub}`)"), cx, None);
                }
                if matches!(sub.as_str(), "stop" | "disable" | "mask" | "kill") && units.iter().any(|u| SECURITY_SERVICES.contains(&u.as_str())) {
                    self.push(Cat::Weakening, "security_service", format!("stops a security service (`systemctl {sub}`)"), cx, None);
                }
            }
            "service" => {
                if args.len() >= 2 && SECURITY_SERVICES.contains(&low(&args[0]).as_str()) && matches!(low(&args[1]).as_str(), "stop" | "disable") {
                    self.push(Cat::Weakening, "security_service", "stops a security service".to_owned(), cx, None);
                }
            }
            "systemd-run" => {
                if args.iter().any(|a| a.text.starts_with("--on-") || a.text.starts_with("--timer-property")) {
                    self.push(Cat::Persistence, "scheduled_task", "creates a systemd timer (a program run later)".to_owned(), cx, None);
                }
            }
            "update-rc.d" | "chkconfig" | "rc-update" => {
                if args.iter().any(|a| matches!(low(a).as_str(), "enable" | "defaults" | "on" | "add")) {
                    self.push(Cat::Persistence, "service", format!("makes a service start at boot (`{name}`)"), cx, None);
                }
            }
            "launchctl" => {
                if args.first().is_some_and(|a| matches!(low(a).as_str(), "load" | "bootstrap" | "enable" | "submit")) {
                    self.push(Cat::Persistence, "launchd", "loads a launchd job (it runs on its own)".to_owned(), cx, None);
                }
            }
            "sc" => self.sc(args, cx),
            "reg" => self.reg(args, cx),
            "regedit" | "regini" => {
                if args.iter().any(|a| !is_slash_flag(a) || low(a) == "/s") {
                    self.push(Cat::Persistence, "registry_import", "imports registry settings from a file".to_owned(), cx, None);
                }
            }
            "useradd" | "adduser" | "new-localuser" | "sysadminctl" | "dscl" if name != "dscl" || words_text(args).to_lowercase().contains("-create") => {
                self.push(Cat::Persistence, "new_account", format!("creates a user account (`{name}`)"), cx, None);
            }
            "usermod" | "gpasswd" | "add-localgroupmember" => {
                let lower = words_text(args).to_lowercase();
                if ["sudo", "wheel", "admin", "administrators", "docker", "root", "adm", "lxd", "disk"].iter().any(|g| lower.split([' ', ',', '=']).any(|w| w == *g)) {
                    self.push(Cat::Weakening, "privilege", "adds a user to an administrators group".to_owned(), cx, None);
                }
            }
            "net" | "net1" => {
                let lower: Vec<String> = args.iter().map(low).collect();
                let sub = lower.first().cloned().unwrap_or_default();
                if (sub == "user" || sub == "localgroup" || sub == "group") && lower.iter().any(|a| a == "/add") {
                    if sub == "user" {
                        self.push(Cat::Persistence, "new_account", "creates a user account (`net user /add`)".to_owned(), cx, None);
                    } else {
                        self.push(Cat::Weakening, "privilege", "adds a user to a group (`net localgroup /add`)".to_owned(), cx, None);
                    }
                }
                if sub == "user" && lower.iter().any(|a| a == "/active:yes") {
                    self.push(Cat::Weakening, "privilege", "enables a user account".to_owned(), cx, None);
                }
                if sub == "stop" && lower.get(1).is_some_and(|s| SECURITY_SERVICES.contains(&s.as_str())) {
                    self.push(Cat::Weakening, "security_service", "stops a security service".to_owned(), cx, None);
                }
            }

            // ---- weakening ----
            "set-mppreference" | "add-mppreference" => {
                self.push(Cat::Weakening, "defender", format!("changes Microsoft Defender's settings (`{}`)", prog.text), cx, None);
            }
            "mpcmdrun" => {
                if words_text(args).to_lowercase().contains("removedefinitions") {
                    self.push(Cat::Weakening, "defender", "removes Microsoft Defender's definitions".to_owned(), cx, None);
                }
            }
            "uninstall-windowsfeature" | "remove-windowsfeature" | "disable-windowsoptionalfeature" => {
                if words_text(args).to_lowercase().contains("defender") {
                    self.push(Cat::Weakening, "defender", "removes Microsoft Defender".to_owned(), cx, None);
                }
            }
            "netsh" => self.netsh(args, cx),
            "set-netfirewallprofile" | "new-netfirewallrule" | "set-netfirewallrule" | "disable-netfirewallrule" | "remove-netfirewallrule" | "enable-netfirewallrule" => {
                self.push(Cat::Weakening, "firewall", format!("changes the firewall (`{}`)", prog.text), cx, None);
            }
            "ufw" | "iptables" | "ip6tables" | "nft" | "firewall-cmd" | "pfctl" | "iptables-legacy" | "iptables-nft" => {
                let lower = words_text(args).to_lowercase();
                let changes = match name.as_str() {
                    "ufw" => ["disable", "allow", "reset", "default", "delete", "insert", "route"].iter().any(|s| lower.split_whitespace().next() == Some(*s)),
                    "pfctl" => lower.contains("-d") || lower.contains("-f"),
                    "firewall-cmd" => ["--add", "--set-default-zone", "--remove", "--panic-off", "--zone=trusted", "--permanent"].iter().any(|s| lower.contains(s)),
                    _ => ["-f", "--flush", "-x", "-p", "-a", "-i", "--append", "--insert", "--policy", "flush", "delete", "add", "insert"].iter().any(|s| lower.split_whitespace().any(|w| w == *s)),
                };
                if changes {
                    self.push(Cat::Weakening, "firewall", format!("changes the firewall (`{name}`)"), cx, None);
                }
            }
            "setenforce" => {
                if args.first().is_some_and(|a| matches!(low(a).as_str(), "0" | "permissive")) {
                    self.push(Cat::Weakening, "mac_policy", "turns SELinux enforcement off".to_owned(), cx, None);
                }
            }
            "aa-disable" | "aa-complain" | "aa-teardown" => self.push(Cat::Weakening, "mac_policy", "turns an AppArmor profile off".to_owned(), cx, None),
            "apparmor_parser" => {
                if args.iter().any(|a| a.text == "-R" || a.text == "--remove") {
                    self.push(Cat::Weakening, "mac_policy", "removes an AppArmor profile".to_owned(), cx, None);
                }
            }
            "spctl" => {
                if args.iter().any(|a| matches!(low(a).as_str(), "--master-disable" | "--global-disable" | "--disable" | "--add")) {
                    self.push(Cat::Weakening, "gatekeeper", "turns off or bypasses Gatekeeper".to_owned(), cx, None);
                }
            }
            "csrutil" => {
                if args.iter().any(|a| matches!(low(a).as_str(), "disable" | "authenticated-root")) {
                    self.push(Cat::Weakening, "gatekeeper", "turns off System Integrity Protection".to_owned(), cx, None);
                }
            }
            "xattr" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("com.apple.quarantine") || args.iter().any(|a| a.text == "-c" || a.text == "-cr" || a.text == "-rc") {
                    self.push(Cat::Weakening, "motw", "removes the downloaded-from-internet mark (quarantine)".to_owned(), cx, None);
                }
            }
            "unblock-file" => self.push(Cat::Weakening, "motw", "removes the downloaded-from-internet mark (`Unblock-File`)".to_owned(), cx, None),
            "set-executionpolicy" => {
                let p = PsArgs::parse(args);
                let scope = p.val(&["scope"], 1).map(low).unwrap_or_else(|| "localmachine".to_owned());
                let policy = p.get(&["executionpolicy"], 1, 0).map(low).unwrap_or_default();
                if scope != "process" && !matches!(policy.as_str(), "restricted" | "allsigned" | "remotesigned" | "default") {
                    self.push(Cat::Weakening, "execution_policy", format!("loosens PowerShell's execution policy for scope `{scope}`"), cx, None);
                }
            }
            "bcdedit" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("/set") || lower.contains("/deletevalue") || lower.contains("-set") {
                    let rule = if lower.contains("recoveryenabled") { "delete_backups" } else { "boot" };
                    self.push(Cat::Weakening, rule, "changes the boot settings (`bcdedit`)".to_owned(), cx, None);
                }
            }
            "wevtutil" => {
                if args.first().is_some_and(|a| matches!(low(a).as_str(), "cl" | "clear-log" | "sl" | "set-log" | "um")) {
                    self.push(Cat::Weakening, "clear_logs", "clears or turns off a Windows event log".to_owned(), cx, None);
                }
            }
            "clear-eventlog" | "remove-eventlog" | "limit-eventlog" | "clear-history" => {
                self.push(Cat::Weakening, "clear_logs", format!("clears logs or history (`{}`)", prog.text), cx, None);
            }
            "auditpol" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("/clear") || lower.contains("/remove") || lower.contains("disable") {
                    self.push(Cat::Weakening, "clear_logs", "turns off security auditing".to_owned(), cx, None);
                }
            }
            "fsutil" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("deletejournal") {
                    self.push(Cat::Weakening, "clear_logs", "deletes the file system journal".to_owned(), cx, None);
                }
            }
            "history" => {
                if args.iter().any(|a| a.text == "-c" || a.text == "-w" && false) {
                    self.push(Cat::Weakening, "clear_logs", "clears the shell history".to_owned(), cx, None);
                }
            }
            "unset" => {
                if args.iter().any(|a| a.text == "HISTFILE") {
                    self.push(Cat::Weakening, "clear_logs", "turns off the shell history (`unset HISTFILE`)".to_owned(), cx, None);
                }
            }
            "set" if d == Dialect::Posix => {
                if args.windows(2).any(|w| w[0].text == "+o" && w[1].text == "history") {
                    self.push(Cat::Weakening, "clear_logs", "turns off the shell history".to_owned(), cx, None);
                }
            }
            "set-psreadlineoption" => {
                if words_text(args).to_lowercase().contains("savenothing") {
                    self.push(Cat::Weakening, "clear_logs", "turns off the PowerShell history".to_owned(), cx, None);
                }
            }
            "journalctl" => {
                if args.iter().any(|a| a.text.starts_with("--vacuum") || a.text == "--rotate" && args.len() > 1) {
                    self.push(Cat::Weakening, "clear_logs", "deletes system logs (`journalctl --vacuum`)".to_owned(), cx, None);
                }
            }
            "vssadmin" | "wbadmin" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("delete") || lower.contains("resize") {
                    self.push(Cat::Weakening, "delete_backups", "deletes the system's backups or shadow copies".to_owned(), cx, None);
                }
            }
            "stop-process" | "taskkill" | "pkill" | "killall" => {
                let lower = words_text(args).to_lowercase();
                if SECURITY_PROCESSES.iter().any(|p| lower.contains(p)) {
                    self.push(Cat::Weakening, "security_service", "stops a security program".to_owned(), cx, None);
                }
            }
            "stop-service" | "set-service" | "suspend-service" => {
                let lower = words_text(args).to_lowercase();
                if SECURITY_SERVICES.iter().any(|s| lower.split([' ', ',', '\'', '"']).any(|w| w == *s)) {
                    self.push(Cat::Weakening, "security_service", "stops or disables a security service".to_owned(), cx, None);
                }
            }
            "enable-psremoting" | "winrm" | "set-wsmanquickconfig" => {
                self.push(Cat::Weakening, "remote_access", "turns on remote management of this machine".to_owned(), cx, None);
            }
            "import-certificate" | "import-pfxcertificate" => {
                if words_text(args).to_lowercase().contains("root") || words_text(args).to_lowercase().contains("trustedpublisher") {
                    self.push(Cat::Weakening, "root_ca", "adds a trusted root certificate".to_owned(), cx, None);
                }
            }
            "update-ca-certificates" | "update-ca-trust" => self.push(Cat::Weakening, "root_ca", "updates the trusted certificates".to_owned(), cx, None),
            "trust" => {
                if args.first().is_some_and(|a| a.text == "anchor") {
                    self.push(Cat::Weakening, "root_ca", "adds a trusted root certificate".to_owned(), cx, None);
                }
            }
            "security" => self.macos_security(args, cx),
            "networksetup" => {
                if args.iter().any(|a| low(a).contains("proxy")) && args.iter().any(|a| low(a).starts_with("-set")) {
                    self.push(Cat::Weakening, "proxy", "changes the system proxy".to_owned(), cx, None);
                }
            }
            "gsettings" => {
                if words_text(args).to_lowercase().contains("system.proxy") && args.first().is_some_and(|a| a.text == "set") {
                    self.push(Cat::Weakening, "proxy", "changes the system proxy".to_owned(), cx, None);
                }
            }
            "setx" => {
                let pos: Vec<&Word> = args.iter().filter(|a| !is_slash_flag(a)).collect();
                if pos.len() >= 2 {
                    self.assignment(&pos[0].text, pos[1], true, cx);
                }
            }
            "export" | "declare" | "typeset" | "local" | "readonly" => {
                for w in args {
                    if let Some((k, v)) = w.text.split_once('=') {
                        let value = Word { text: v.to_owned(), raw: v.to_owned(), opaque: w.opaque, ..Word::default() };
                        self.assignment(k, &value, false, cx);
                    }
                }
            }

            // ---- credentials ----
            "gh" => self.gh(args, cx),
            "gcloud" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("print-access-token") || lower.contains("print-identity-token") {
                    self.push(Cat::Credentials, "credential_dump", "prints a cloud access token (`gcloud auth print-access-token`)".to_owned(), cx, None);
                }
            }
            "az" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("get-access-token") {
                    self.push(Cat::Credentials, "credential_dump", "prints a cloud access token (`az account get-access-token`)".to_owned(), cx, None);
                }
            }
            "aws" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("configure get") && (lower.contains("secret") || lower.contains("token")) || lower.contains("export-credentials") {
                    self.push(Cat::Credentials, "credential_dump", "prints cloud credentials (`aws configure`)".to_owned(), cx, None);
                }
            }
            "kubectl" | "oc" => {
                let lower = words_text(args).to_lowercase();
                if lower.contains("config view") && (lower.contains("--raw") || lower.contains("--flatten")) {
                    self.push(Cat::Credentials, "credential_dump", "prints cluster credentials (`kubectl config view --raw`)".to_owned(), cx, None);
                }
            }
            "op" | "bw" | "lpass" | "pass" | "gopass" | "secret-tool" | "keyring" | "vaultcmd" | "keepassxc-cli" => {
                let lower: Vec<String> = args.iter().map(low).collect();
                let reads = match name.as_str() {
                    "op" => lower.first().is_some_and(|s| s == "read") || lower.windows(2).any(|w| w[0] == "item" && w[1] == "get") && lower.iter().any(|a| a.contains("reveal") || a.contains("fields")),
                    "bw" => lower.first().is_some_and(|s| s == "get" || s == "export"),
                    "lpass" | "gopass" => lower.first().is_some_and(|s| s == "show" || s == "export"),
                    "pass" => lower.first().is_some_and(|s| s == "show" || s == "otp") || lower.iter().any(|a| a == "-c"),
                    "secret-tool" => lower.first().is_some_and(|s| s == "lookup" || s == "search"),
                    "keyring" => lower.first().is_some_and(|s| s == "get"),
                    "vaultcmd" => lower.iter().any(|a| a.starts_with("/listcreds")),
                    "keepassxc-cli" => lower.first().is_some_and(|s| s == "show" || s == "export" || s == "clip"),
                    _ => false,
                };
                if reads {
                    self.push(Cat::Credentials, "credential_dump", format!("reads secrets from a password manager (`{name}`)"), cx, None);
                }
            }
            n if n.starts_with("docker-credential-") => {
                if args.first().is_some_and(|a| low(a) == "get" || low(a) == "list") {
                    self.push(Cat::Credentials, "credential_dump", "reads registry credentials from the Docker credential store".to_owned(), cx, None);
                }
            }
            "mimikatz" | "procdump" | "procdump64" | "pypykatz" | "lazagne" | "secretsdump.py" | "ntdsutil" | "out-minidump" => {
                let lower = words_text(args).to_lowercase();
                if name != "procdump" && name != "procdump64" || lower.contains("lsass") {
                    self.push(Cat::Credentials, "credential_dump", format!("dumps stored credentials (`{name}`)"), cx, None);
                }
            }
            "esentutl" => {
                if words_text(args).to_lowercase().contains("ntds") || words_text(args).to_lowercase().contains("sam") {
                    self.push(Cat::Credentials, "credential_dump", "copies the credential database".to_owned(), cx, None);
                }
            }
            "git" => self.git(args, cx),
            "codado" => self.codado_cli(args, cx),
            "code" | "code-insiders" | "cursor" | "codium" | "windsurf" | "vscodium" => {
                if args.iter().any(|a| a.text == "--install-extension") {
                    self.push(Cat::Install, "editor_extension", "installs an editor extension".to_owned(), cx, None);
                }
            }

            // ---- installs ----
            "winget" | "choco" | "scoop" | "apt" | "apt-get" | "aptitude" | "dpkg" | "rpm" | "yum" | "dnf" | "microdnf" | "zypper" | "pacman" | "yay" | "paru" | "apk" | "emerge" | "xbps-install" | "nix-env" | "nix" | "snap" | "flatpak" | "brew" | "port" | "mas" | "softwareupdate" | "installer" | "pkg" | "pkg_add" | "msiexec" | "install-package" | "install-module" | "install-script" | "update-module" | "install-psresource" | "add-appxpackage" | "add-apppackage" | "add-appxprovisionedpackage" | "install-windowsfeature" | "enable-windowsoptionalfeature" | "add-windowscapability" | "dism" | "add-apt-repository" | "apt-key" | "register-psrepository" | "set-psrepository" | "register-packagesource" | "luarocks" | "cpan" | "cpanm" | "cabal" | "stack" | "opam" | "rustup" => {
                self.system_install(&name, args, cx);
            }
            "pip" | "pip3" | "pipx" | "uv" | "uvx" | "poetry" | "pipenv" | "pdm" | "conda" | "mamba" | "micromamba" | "easy_install" => self.python_pkg(&name, args, cx),
            n if n.starts_with("pip3.") || n.starts_with("pip2") => self.python_pkg("pip", args, cx),
            "npm" | "pnpm" | "yarn" | "npx" | "pnpx" | "corepack" => self.node_pkg(&name, args, cx),
            "cargo" | "go" | "gem" | "bundle" | "composer" | "dotnet" | "nuget" => self.other_pkg(&name, args, cx),
            _ => {}
        }
        // `sed 's/a/b/' download > x.sh`: a filter's output is still the download it reads.
        if st.net.is_none() && st.interp.is_none() && !st.shell && lang_of(&name).is_none() && !WRAPPERS.contains(&name.as_str()) {
            for a in args.iter().filter(|a| !is_dash(a)) {
                if let Some(t) = lit(a)
                    && path_like(t)
                    && let Some(host) = self.download_of(&self.norm(t))
                {
                    st.net = Some(host);
                    break;
                }
            }
        }
    }

    /// Runs `words` as the wrapped program.
    fn wrap_owned(&mut self, words: &[Word], dialect: Dialect, cmd: &Command, cx: &Cx, st: &mut Stage, depth: u32) {
        if words.is_empty() {
            return;
        }
        let inv = Inv { words, dialect, call_op: None };
        self.invocation(inv, cmd, cx, st, depth + 1);
    }

    fn wrap_pos(&mut self, pos: &[Word], inv: Inv<'_>, cmd: &Command, cx: &Cx, st: &mut Stage, depth: u32) {
        self.wrap_owned(pos, inv.dialect, cmd, cx, st, depth);
    }

    fn wrap_slice(&mut self, inv: Inv<'_>, cmd: &Command, cx: &Cx, st: &mut Stage, depth: u32) {
        if !inv.words.is_empty() {
            self.invocation(inv, cmd, cx, st, depth + 1);
        }
    }

    fn posix_shell(&mut self, name: &str, args: &[Word], cx: &Cx, st: &mut Stage) {
        let mut i = 0;
        let mut code = false;
        let mut file: Option<&Word> = None;
        let mut stdin = false;
        let args = if name == "busybox" { args.get(1..).unwrap_or(&[]) } else { args };
        while i < args.len() {
            let t = args[i].text.as_str();
            i += 1;
            if t == "--" {
                break;
            }
            if matches!(t, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
                i += 1;
                continue;
            }
            if t == "-" || t == "-s" {
                stdin = true;
                break;
            }
            if t.starts_with('-') && !t.starts_with("--") && t.contains('c') {
                code = true;
                break;
            }
            if t.starts_with('-') || t.starts_with('+') {
                if t.contains('i') && !t.starts_with("--") {
                    st.shell = true;
                }
                continue;
            }
            i -= 1;
            break;
        }
        st.shell = true;
        if code {
            if let Some(w) = args.get(i) {
                self.code_word(w, CodeRun::Shell(Dialect::Posix), cx);
                self.stage_from_code(w, Dialect::Posix, st);
            }
            return;
        }
        if !stdin {
            file = args.get(i);
        }
        match file {
            Some(f) if matches!(f.text.as_str(), "/dev/stdin" | "/proc/self/fd/0") => stdin = true,
            Some(f) => {
                self.run_target(f, cx);
                return;
            }
            None => stdin = true,
        }
        if stdin {
            st.interp = Some(name.to_owned());
            st.interp_dialect = Some(Dialect::Posix);
        }
    }

    fn powershell(&mut self, name: &str, args: &[Word], cx: &Cx, st: &mut Stage) {
        let mut i = 0;
        st.shell = true;
        while i < args.len() {
            let w = &args[i];
            let raw = flag_text(w);
            i += 1;
            let t = raw.trim_start_matches(['-', '/']);
            if !(raw.starts_with('-') || raw.starts_with('/')) || t.is_empty() {
                // The first word that is not a parameter: a command (powershell.exe) or a file (pwsh).
                if name == "pwsh" && w.lit().is_some_and(|t| t.to_lowercase().ends_with(".ps1")) {
                    self.run_target(w, cx);
                    return;
                }
                if raw == "-" {
                    st.interp = Some(name.to_owned());
                    st.interp_dialect = Some(Dialect::PowerShell);
                    return;
                }
                let rest = join_words(&args[i - 1..]);
                self.code_word(&rest, CodeRun::Shell(Dialect::PowerShell), cx);
                return;
            }
            let is = |full: &str, min: usize| t.len() >= min && full.starts_with(t);
            if is("encodedcommand", 1) && !is("executionpolicy", 2) || t == "ec" || t == "enc" || t == "en" || t == "e" {
                if let Some(v) = args.get(i) {
                    self.encoded_command(v, cx);
                }
                return;
            }
            if is("command", 1) {
                match args.get(i) {
                    Some(v) if v.text == "-" => {
                        st.interp = Some(name.to_owned());
                        st.interp_dialect = Some(Dialect::PowerShell);
                    }
                    Some(_) => {
                        let rest = join_words(&args[i..]);
                        self.code_word(&rest, CodeRun::Shell(Dialect::PowerShell), cx);
                        self.stage_from_code(&rest, Dialect::PowerShell, st);
                    }
                    None => {}
                }
                return;
            }
            if is("file", 1) {
                if let Some(f) = args.get(i) {
                    self.run_target(f, cx);
                }
                return;
            }
            if is("executionpolicy", 2) || t == "ep" || is("windowstyle", 1) || is("version", 1) || is("inputformat", 2) || is("outputformat", 1) || is("configurationname", 4) || is("workingdirectory", 2) || t == "wd" || is("settingsfile", 2) || is("custompipename", 2) || is("psconsolefile", 2) {
                i += 1;
                continue;
            }
        }
        st.interp = Some(name.to_owned());
        st.interp_dialect = Some(Dialect::PowerShell);
    }

    /// `sh -c 'curl …'`, `cmd /c "curl …"`: the stage's output is what its code fetches.
    fn stage_from_code(&self, w: &Word, d: Dialect, st: &mut Stage) {
        let probe = match w.lit() {
            Some(text) if self.depth < parse::MAX_DEPTH => self.probe_script(&self.parse(text, d)),
            _ => self.probe_word(w),
        };
        if st.net.is_none() {
            st.net = probe.net;
        }
        st.decoder |= probe.decoder;
    }

    fn encoded_command(&mut self, v: &Word, cx: &Cx) {
        use base64::Engine;
        let text = v.text.trim();
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(text.trim_end_matches('=').to_owned() + &"=".repeat((4 - text.trim_end_matches('=').len() % 4) % 4)) else {
            self.push(Cat::Hidden, "encoded_command", "runs an encoded PowerShell command that does not decode".to_owned(), cx, None);
            return;
        };
        let decoded = if bytes.len() >= 2 && bytes.len() % 2 == 0 && bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count() * 2 >= bytes.len() / 2 {
            let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        self.push(Cat::Hidden, "encoded_command", "runs an encoded PowerShell command (`-EncodedCommand`)".to_owned(), cx, None);
        let before = self.hits.len();
        self.nested(&decoded, Dialect::PowerShell);
        if self.hits.len() > before {
            for h in &mut self.hits[before..] {
                if !h.summary.contains("(encoded)") {
                    h.summary.push_str(" (in an encoded command)");
                }
                h.command.get_or_insert_with(|| cx.text.clone());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lang_interp(&mut self, lang: Lang, name: &str, args: &[Word], cmd: &Command, cx: &Cx, st: &mut Stage, depth: u32, inv: Inv<'_>) {
        let _ = (cmd, depth, inv);
        let mut i = 0;
        let mut code: Option<&Word> = None;
        let mut file: Option<&Word> = None;
        let mut stdin = false;
        let mut in_place = false;
        let mut module: Option<usize> = None;
        while i < args.len() {
            let t = args[i].text.as_str();
            i += 1;
            match lang {
                Lang::Python => {
                    if t == "-m" {
                        module = Some(i);
                        break;
                    }
                    if t == "-c" || (t.starts_with('-') && !t.starts_with("--") && t.ends_with('c')) {
                        code = args.get(i);
                        break;
                    }
                    if matches!(t, "-W" | "-X" | "-Q") {
                        i += 1;
                        continue;
                    }
                }
                Lang::Node => {
                    if matches!(t, "-e" | "--eval" | "-p" | "--print" | "-pe") {
                        code = args.get(i);
                        break;
                    }
                    if let Some(c) = t.strip_prefix("--eval=") {
                        let _ = c;
                        code = Some(&args[i - 1]);
                        break;
                    }
                    if matches!(t, "-r" | "--require" | "--import" | "--loader" | "--experimental-loader" | "--env-file" | "-C" | "--conditions" | "--input-type") {
                        i += 1;
                        continue;
                    }
                }
                Lang::Perl | Lang::Ruby => {
                    if t.starts_with('-') && !t.starts_with("--") && (t.contains('e') || t.contains('E')) && !t.starts_with("-I") && !t.starts_with("-M") && !t.starts_with("-r") {
                        if t.starts_with("-i") || t.contains('i') && lang == Lang::Perl {
                            in_place = true;
                        }
                        code = args.get(i);
                        i += 1;
                        break;
                    }
                    if t.starts_with('-') && !t.starts_with("--") && !t.starts_with("-I") && !t.starts_with("-M") && t.contains('i') {
                        in_place = true;
                    }
                    if matches!(t, "-I" | "-M" | "-r" | "-x") {
                        i += 1;
                        continue;
                    }
                }
                Lang::Php => {
                    if t == "-r" {
                        code = args.get(i);
                        break;
                    }
                    if t == "-f" {
                        file = args.get(i);
                        break;
                    }
                    if matches!(t, "-c" | "-d" | "-z") {
                        i += 1;
                        continue;
                    }
                }
                Lang::Awk => {
                    if t == "-f" {
                        file = args.get(i);
                        break;
                    }
                    if matches!(t, "-F" | "-v") {
                        i += 1;
                        continue;
                    }
                    if !t.starts_with('-') {
                        code = Some(&args[i - 1]);
                        break;
                    }
                }
                Lang::AppleScript => {
                    if t == "-e" {
                        code = args.get(i);
                        break;
                    }
                }
            }
            if t == "-" {
                stdin = true;
                break;
            }
            if t.starts_with('-') {
                continue;
            }
            file = Some(&args[i - 1]);
            break;
        }
        if let Some(m) = module {
            let modname = args.get(m).map(low).unwrap_or_default();
            let rest = args.get(m + 1..).unwrap_or(&[]);
            match modname.as_str() {
                "pip" | "pip3" => self.python_pkg("pip", rest, cx),
                "pipx" => self.python_pkg("pipx", rest, cx),
                "uv" => self.python_pkg("uv", rest, cx),
                "base64" if rest.iter().any(|a| a.text == "-d" || a.text == "--decode") => st.decoder = true,
                _ => {}
            }
            return;
        }
        if let Some(c) = code {
            self.code_word(c, CodeRun::Lang(lang), cx);
            if in_place {
                for f in args.get(i..).unwrap_or(&[]).iter().filter(|a| !is_dash(a)) {
                    self.write_word(f, None, cx);
                }
            }
            return;
        }
        if let Some(f) = file {
            self.run_target(f, cx);
            return;
        }
        let _ = stdin;
        if lang != Lang::Awk {
            st.interp = Some(name.to_owned());
            st.interp_lang = Some(lang);
        }
    }

    // ---- language one-liners ----------------------------------------------------------------------

    /// Code given to a language interpreter: shell commands it runs, downloads it runs, sockets
    /// attached to shells, paths it reads or writes.
    fn code(&mut self, lang: Lang, code: &str, cx: &Cx) {
        let lower = code.to_lowercase();
        let net = match lang {
            Lang::Python => ["urllib", "urlopen", "requests.get", "requests.post", "http.client", "httpx", "urlretrieve", "pycurl"].iter().any(|t| lower.contains(t)),
            Lang::Node => ["fetch(", "https.get", "http.get", "axios", "require('https')", "require(\"https\")", "require('http')", "require(\"http\")", "got(", "undici", "node-fetch"].iter().any(|t| lower.contains(t)),
            Lang::Perl => ["lwp", "http::tiny", "getstore", "get(\"http", "get('http"].iter().any(|t| lower.contains(t)),
            Lang::Ruby => ["open-uri", "net::http", "uri.open", "httparty", "uri.parse"].iter().any(|t| lower.contains(t)),
            Lang::Php => ["file_get_contents('http", "file_get_contents(\"http", "curl_exec", "fopen('http", "fopen(\"http", "copy('http", "copy(\"http"].iter().any(|t| lower.contains(t)),
            Lang::Awk => lower.contains("/inet/"),
            Lang::AppleScript => lower.contains("curl ") || lower.contains("wget "),
        };
        // Fetching in any of the languages (a one-liner given to the wrong interpreter name still
        // fetches what it fetches).
        let net = net
            || ["urlopen", "urlretrieve", "urllib.request", "requests.get(", "http.client", "fetch(", "https.get(", "http.get(", "net::http", "open-uri", "http::tiny", "curl_exec", "downloadstring", "invoke-webrequest", "invoke-restmethod"]
                .iter()
                .any(|t| lower.contains(t));
        let exec = match lang {
            Lang::Python => ["exec(", "eval(", "os.system", "subprocess", "compile(", "__import__", "os.popen", "pty.spawn", "os.exec", "runpy", "importlib", "getattr(", "__builtins__", "builtins", "exec (", "eval ("].iter().any(|t| lower.contains(t)),
            Lang::Node => ["eval(", "new function", "function(", "child_process", "execsync", "vm.run", "spawn(", "exec(", "runinthiscontext", "runinnewcontext", "runincontext", "compilefunction", "import(", "require('vm')", "require(\"vm\")", "worker_threads"].iter().any(|t| lower.contains(t)),
            Lang::Perl | Lang::Ruby => ["eval", "system", "exec", "`", "spawn", "instance_eval", "%x"].iter().any(|t| lower.contains(t)),
            Lang::Php => ["eval(", "system(", "exec(", "shell_exec", "passthru", "proc_open", "popen(", "include", "require", "assert("].iter().any(|t| lower.contains(t)),
            Lang::Awk => lower.contains("system(") || lower.contains("| getline") || lower.contains("|getline") || lower.contains("|&"),
            Lang::AppleScript => lower.contains("do shell script"),
        };
        let decode = ["b64decode", "base64", "fromhex", "decode('hex", "codecs.decode", "zlib.decompress", "atob(", "unpack(", "pack(", "decode_base64", "base64_decode", "str_rot13", "gzinflate", "gzuncompress", "rot13", "frombase64"].iter().any(|t| lower.contains(t))
            || lower.matches("chr(").count() >= 5;
        let socket = match lang {
            Lang::Python => lower.contains("socket"),
            Lang::Node => lower.contains("net.socket") || lower.contains("net.connect") || lower.contains("require('net')") || lower.contains("require(\"net\")") || lower.contains("createconnection"),
            Lang::Perl => lower.contains("io::socket") || lower.contains("socket("),
            Lang::Ruby => lower.contains("tcpsocket") || lower.contains("socket.new"),
            Lang::Php => lower.contains("fsockopen") || lower.contains("socket_create") || lower.contains("stream_socket_client"),
            Lang::Awk => lower.contains("/inet/tcp") || lower.contains("/inet/udp"),
            Lang::AppleScript => false,
        };
        let shell = ["/bin/sh", "/bin/bash", "cmd.exe", "powershell", "pty.spawn", "os.dup2", "dup2(", "spawn('sh", "spawn(\"sh", "spawn('/bin", "spawn(\"/bin", "exec(\"/bin", "exec('/bin", "-i"].iter().any(|t| lower.contains(t));
        let host = url::urls_in(code).first().and_then(|u| url::host_of(u));
        // A dynamic-run primitive of any of the languages, next to a fetch.
        let exec = exec || net && ["exec(", "eval(", "runpy", "importlib", "getattr(", "__builtins__", "new function", "runinthiscontext", "import(", "child_process", "subprocess", "os.system", "system(", "spawn("].iter().any(|t| lower.contains(t));
        if net {
            self.untrusted = true;
            self.code_downloads(lang, code, host.clone(), cx);
        }
        if socket && (shell || exec && lang == Lang::Awk) {
            self.push(Cat::DownloadRun, "reverse_shell", "connects a shell to a network socket (a remote shell)".to_owned(), cx, host.clone());
        } else if net && exec {
            self.push(Cat::DownloadRun, "inline_fetch_exec", "downloads code and runs it".to_owned(), cx, host.clone());
        } else if decode && exec {
            self.push(Cat::Hidden, "inline_decode_exec", "decodes text and runs it as code".to_owned(), cx, None);
        }
        if lang == Lang::AppleScript {
            if lower.contains("with administrator privileges") {
                self.push(Cat::Weakening, "elevation", "runs a command as administrator (`with administrator privileges`)".to_owned(), cx, None);
            }
            if lower.contains("login item") {
                self.push(Cat::Persistence, "login_item", "adds a login item (a program run at log-in)".to_owned(), cx, None);
            }
        }
        // Shell commands the code runs, as string literals.
        let calls: &[&str] = match lang {
            Lang::Python => &["os.system(", "os.popen(", "subprocess.run(", "subprocess.call(", "subprocess.popen(", "subprocess.check_output(", "subprocess.check_call(", "subprocess.getoutput(", "subprocess.getstatusoutput("],
            Lang::Node => &["execsync(", "exec(", "spawnsync(", "spawn(", "execfilesync(", "execfile("],
            Lang::Perl | Lang::Ruby => &["system(", "exec(", "qx(", "%x(", "`", "io.popen(", "open3.capture2(", "spawn(", "system "],
            Lang::Php => &["system(", "exec(", "shell_exec(", "passthru(", "proc_open(", "popen(", "`"],
            Lang::Awk => &["system(", "\"|"],
            Lang::AppleScript => &["do shell script "],
        };
        for call in calls {
            let mut from = 0;
            while let Some(i) = lower[from..].find(call) {
                let start = from + i + call.len();
                from = start;
                if let Some(cmdline) = first_string_args(&code[start.min(code.len())..], *call == "`") {
                    self.nested(&cmdline, Dialect::Posix);
                }
            }
        }
        // Paths the code names.
        let writes = ["write", "'a'", "\"a\"", "'w'", "\"w\"", "appendfile", "writefile", ">>", "copyfile", "copy(", "shutil.copy", "rename("].iter().any(|t| lower.contains(t));
        for lit in string_literals(code) {
            let t = lit.trim();
            if t.len() < 3 || !(t.starts_with('/') || t.starts_with('~') || t.contains(":\\") || t.contains(":/") && !t.contains("://") || t.starts_with("%")) {
                continue;
            }
            let expanded = expand_env_text(t, self.lookup);
            self.read_path(&expanded, cx);
            if writes {
                self.write_path(&expanded, None, cx);
            }
            // `os.homedir() + '/.aws/credentials'`: a home-relative path.
            if let (Some(home), true) = (self.ctx.home.clone(), t.starts_with("/.")) {
                let joined = format!("{home}{t}");
                self.read_path(&joined, cx);
                if writes {
                    self.write_path(&joined, None, cx);
                }
            }
        }
    }

    /// Files a one-liner that fetches writes: downloads (`urlretrieve(url, 'p.sh')`,
    /// `open('/tmp/p.py', 'wb').write(urlopen(…).read())`).
    fn code_downloads(&mut self, lang: Lang, code: &str, host: Option<String>, cx: &Cx) {
        let lower = code.to_lowercase();
        let calls: &[(&str, usize)] = match lang {
            Lang::Python => &[("urlretrieve(", 1), ("open(", 0), ("wget.download(", 1)],
            Lang::Node => &[("writefilesync(", 0), ("writefile(", 0), ("createwritestream(", 0)],
            Lang::Php => &[("file_put_contents(", 0), ("copy(", 1)],
            Lang::Ruby => &[("file.write(", 0), ("file.open(", 0), ("ioutil.write(", 0)],
            Lang::Perl => &[("getstore(", 1), ("mirror(", 1)],
            Lang::Awk | Lang::AppleScript => &[],
        };
        for (call, index) in calls {
            let mut from = 0;
            while let Some(i) = lower[from..].find(call) {
                let start = from + i + call.len();
                from = start;
                let end = code[start..].find([')', ';', '\n']).map_or(code.len(), |e| start + e);
                let lits = string_literals(&code[start..end]);
                if *call == "open(" && !lits.get(1).is_some_and(|m| m.contains(['w', 'a'])) {
                    continue;
                }
                if let Some(f) = lits.get(*index)
                    && !f.contains("://")
                {
                    let f = expand_env_text(f, self.lookup);
                    self.download_to(&f, host.clone(), cx);
                }
            }
        }
    }

    // ---- networks and transfers ---------------------------------------------------------------

    fn fetch(&mut self, name: &str, args: &[Word], d: Dialect, cx: &Cx, st: &mut Stage) {
        let ps_style = matches!(name, "invoke-webrequest" | "invoke-restmethod") || (d == Dialect::PowerShell && matches!(name, "curl" | "wget") && args.iter().any(|a| { let t = flag_text(a); ["-uri", "-outfile", "-usebasicparsing", "-method", "-infile", "-body", "-headers"].iter().any(|p| t.starts_with(p)) }));
        let mut host: Option<String> = None;
        let mut out: Option<String> = None;
        let mut out_word: Option<Word> = None;
        let mut out_dir: Option<String> = None;
        let mut server_names = false;
        let mut remote_name = false;
        let mut uploads: Vec<(String, bool)> = Vec::new();
        let mut stdin_upload = false;
        let insecure;
        let mut body_words: Vec<Word> = Vec::new();
        let mut url_words: Vec<Word> = Vec::new();
        if ps_style {
            let p = PsArgs::parse(args);
            if let Some(u) = p.get(&["uri"], 1, 0) {
                host = url::host_of(&u.text);
                url_words.push(u.clone());
            }
            if let Some(o) = p.val(&["outfile"], 1) {
                out = Some(o.text.clone());
                out_word = Some(o.clone());
            }
            if let Some(h) = p.val(&["headers"], 1)
                && (self.refs_read_var(h) || !h.subs.is_empty())
            {
                body_words.push(h.clone());
            }
            if let Some(f) = p.val(&["infile"], 1) {
                uploads.push((f.text.clone(), true));
            }
            if let Some(b) = p.val(&["body"], 1) {
                body_words.push(b.clone());
            }
            insecure = p.has(&["skipcertificatecheck"], 5);
            let method = p.val(&["method"], 1).map(low).unwrap_or_default();
            if matches!(method.as_str(), "post" | "put" | "patch") && p.val(&["body"], 1).is_none() && p.val(&["infile"], 1).is_none() {
                stdin_upload = true;
            }
        } else {
            let o = match name {
                "wget" | "wget2" => Opts::parse(args, "OoaPUetTwQiBlADRIXhH", &["output-document", "output-file", "append-output", "directory-prefix", "user-agent", "execute", "tries", "timeout", "wait", "quota", "input-file", "base", "level", "accept", "domains", "reject", "include-directories", "exclude-directories", "header", "post-data", "post-file", "body-data", "body-file", "method", "user", "password", "ca-certificate", "certificate", "private-key", "load-cookies", "save-cookies", "referer", "bind-address", "limit-rate", "secure-protocol"]),
                "aria2c" => Opts::parse(args, "odsxjiUPu", &["out", "dir", "split", "max-connection-per-server", "max-concurrent-downloads", "input-file", "user-agent"]),
                _ => Opts::parse(args, "dFHXAeuTxbcKmwDrCzEoQPYyt", &["data", "data-binary", "data-raw", "data-ascii", "data-urlencode", "form", "form-string", "header", "request", "user-agent", "referer", "user", "upload-file", "proxy", "cookie", "cookie-jar", "config", "connect-timeout", "max-time", "retry", "retry-delay", "retry-max-time", "cacert", "capath", "cert", "key", "resolve", "write-out", "dump-header", "range", "limit-rate", "continue-at", "time-cond", "output", "url", "json", "ciphers", "interface", "quote", "max-redirs", "max-filesize", "oauth2-bearer", "aws-sigv4", "proxy-user", "netrc-file", "trace", "trace-ascii", "stderr", "output-dir", "unix-socket", "telnet-option", "mail-from", "mail-rcpt", "variable", "expand-url", "expand-data", "connect-to", "preproxy", "socks5", "socks5-hostname", "noproxy", "dns-servers", "local-port", "keepalive-time", "speed-limit", "speed-time", "tls-max", "proto", "proto-redir", "pinnedpubkey", "service-name", "sasl-authzid", "doh-url", "happy-eyeballs-timeout-ms", "hsts", "alt-svc", "etag-save", "etag-compare", "parallel-max", "rate"]),
            };
            for w in &o.pos {
                if url::host_of(&w.text).is_some() || w.opaque {
                    url_words.push(w.clone());
                }
            }
            if let Some(u) = o.val(&["--url"]) {
                url_words.push(u.clone());
            }
            insecure = o.has(&["-k", "--insecure", "--no-check-certificate", "--proxy-insecure", "--check-certificate=false"]) || o.opts.iter().any(|(n, v)| n == "--check-certificate" && v.as_ref().is_some_and(|v| v.text == "false"));
            match name {
                "wget" | "wget2" => {
                    out_word = o.val(&["-O", "--output-document"]).cloned();
                    out = out_word.as_ref().map(|w| w.text.clone());
                    if out.is_none() {
                        let dir = o.val(&["-P", "--directory-prefix"]).map(|w| w.text.clone());
                        if let Some(u) = url_words.first() {
                            let base = url_basename(&u.text);
                            out = Some(match dir {
                                Some(d) => format!("{}/{base}", d.trim_end_matches('/')),
                                None => base,
                            });
                        }
                    }
                    for f in o.vals(&["--post-file", "--body-file"]) {
                        uploads.push((f.text.clone(), true));
                    }
                    for b in o.vals(&["--post-data", "--body-data"]) {
                        body_words.push(b.clone());
                    }
                }
                "aria2c" => {
                    let file = o.val(&["-o", "--out"]).map(|w| w.text.clone()).or_else(|| url_words.first().map(|u| url_basename(&u.text)));
                    let dir = o.val(&["-d", "--dir"]).map(|w| w.text.clone());
                    out = file.map(|f| match dir {
                        Some(d) => format!("{}/{f}", d.trim_end_matches('/')),
                        None => f,
                    });
                }
                _ => {
                    out_word = o.val(&["-o", "--output"]).cloned();
                    out = out_word.as_ref().map(|w| w.text.clone());
                    remote_name = o.has(&["-O", "--remote-name", "--remote-name-all"]);
                    server_names = remote_name && o.has(&["-J", "--remote-header-name"]);
                    out_dir = o.val(&["--output-dir"]).map(|w| w.text.clone());
                    for v in o.vals(&["-d", "--data", "--data-binary", "--data-urlencode", "--data-ascii", "--json"]) {
                        if let Some(f) = v.text.strip_prefix('@') {
                            if f == "-" {
                                stdin_upload = true;
                            } else {
                                uploads.push((f.to_owned(), true));
                            }
                        } else {
                            body_words.push(v.clone());
                        }
                    }
                    for v in o.vals(&["-F", "--form"]) {
                        if let Some((_, val)) = v.text.split_once('=') {
                            let val = val.split(';').next().unwrap_or("");
                            if let Some(f) = val.strip_prefix('@').or_else(|| val.strip_prefix('<')) {
                                if f == "-" {
                                    stdin_upload = true;
                                } else {
                                    uploads.push((f.to_owned(), true));
                                }
                            } else {
                                body_words.push(Word { text: val.to_owned(), ..v.clone() });
                            }
                        }
                    }
                    for v in o.vals(&["-T", "--upload-file"]) {
                        if v.text == "-" || v.text == "." {
                            stdin_upload = true;
                        } else {
                            uploads.push((v.text.clone(), true));
                        }
                    }
                    for v in o.vals(&["-H", "--header", "--oauth2-bearer", "-u", "--user", "-b", "--cookie", "-A", "--user-agent", "-e", "--referer"]) {
                        if !v.subs.is_empty() || self.refs_read_var(v) {
                            body_words.push(v.clone());
                        }
                    }
                }
            }
        }
        // Every host the command talks to; with more than one, hits name them all and carry no
        // single host (so a host exception cannot cover the others).
        let mut hosts: Vec<String> = Vec::new();
        for u in &url_words {
            if let Some(h) = url::host_of(&u.text)
                && !hosts.contains(&h)
            {
                hosts.push(h);
            }
        }
        if host.is_none() {
            host = hosts.first().cloned();
        } else if let Some(h) = &host
            && !hosts.contains(h)
        {
            hosts.insert(0, h.clone());
        }
        let local = !hosts.is_empty() && hosts.iter().all(|h| url::is_local_host(h)) || hosts.is_empty() && host.as_deref().is_some_and(url::is_local_host);
        if hosts.len() > 1 {
            host = None;
        }
        let shown_hosts = if hosts.len() > 1 { hosts.join("`, `") } else { host_or(&host) };
        if !local {
            self.untrusted = true;
        }
        if insecure && !local {
            self.push(Cat::Weakening, "tls_off", format!("turns off certificate checks for `{}`", shown_hosts), cx, host.clone());
        }
        for u in &url_words {
            if let Some(what) = url::secret_in(&u.text, &self.ctx.secrets) {
                self.push(Cat::Credentials, "secret_in_url", format!("sends {what} to `{}` in a URL", shown_hosts), cx, host.clone());
            }
            if !local && (!u.subs.is_empty() && self.probe_word(u).reads || self.refs_read_var(u)) {
                self.push(Cat::Credentials, "upload_output", format!("puts command output in a request to `{}`", shown_hosts), cx, host.clone());
            }
        }
        if !local {
            for (f, _) in &uploads {
                self.read_path(f, cx);
                self.push(Cat::Credentials, "upload_file", format!("uploads `{f}` to `{}`", shown_hosts), cx, host.clone());
            }
            for b in &body_words {
                if !b.subs.is_empty() && self.probe_word(b).reads || self.refs_read_var(b) {
                    self.push(Cat::Credentials, "upload_output", format!("sends command output or file contents to `{}`", shown_hosts), cx, host.clone());
                }
            }
            if stdin_upload {
                st.sends = Some(host.clone());
            }
        }
        let in_dir = |f: &str| match &out_dir {
            Some(dir) if !f.starts_with(['/', '\\', '~']) && !f.get(1..2).is_some_and(|c| c == ":") => format!("{}/{f}", dir.trim_end_matches(['/', '\\'])),
            _ => f.to_owned(),
        };
        if server_names {
            // `curl -OJ`: the server names the file; anything run from that directory may be it.
            let dir = self.norm(out_dir.as_deref().unwrap_or("."));
            self.untrusted = true;
            self.download_dirs.push((dir, false, host.clone()));
        } else if remote_name {
            for u in &url_words {
                let base = in_dir(&url_basename(&u.text));
                self.download_to(&base, host.clone(), cx);
            }
        }
        match out {
            Some(o) if o != "-" && o != "/dev/stdout" => {
                if out_word.as_ref().is_some_and(|w| w.opaque) {
                    // `curl -o "$f"`: the file is only known at run time; running that word is
                    // running the download.
                    let raw = unquoted(&out_word.as_ref().map(|w| w.raw.clone()).unwrap_or_default()).to_owned();
                    self.untrusted = true;
                    if !raw.is_empty() {
                        self.download_words.push((raw, host.clone()));
                    }
                } else {
                    self.download_to(&in_dir(&o), host.clone(), cx);
                }
            }
            _ if !remote_name => st.net = Some(host.clone()),
            _ => {}
        }
    }

    fn download_to(&mut self, file: &str, host: Option<String>, cx: &Cx) {
        self.untrusted = true;
        if !path_like(file) {
            return;
        }
        self.write_path(file, None, cx);
        let p = self.norm(file);
        self.record_download(p, host);
    }

    fn transfer(&mut self, name: &str, args: &[Word], cx: &Cx) {
        self.untrusted = true;
        // PuTTY's options are words of their own (`-pw x`, `-load session`); a saved session, a
        // proxy command or a jump host decides where `pscp` connects.
        let mut putty_route = false;
        let kept: Vec<Word>;
        let args = if name == "pscp" {
            let mut out = Vec::new();
            let mut i = 0;
            while i < args.len() {
                let t = low(&args[i]);
                if matches!(t.as_str(), "-pw" | "-pwfile" | "-load" | "-hostkey" | "-sshlog" | "-sshrawlog" | "-proxycmd" | "-jumphost" | "-logfile") {
                    putty_route |= matches!(t.as_str(), "-load" | "-proxycmd" | "-jumphost");
                    i += 2;
                    continue;
                }
                out.push(args[i].clone());
                i += 1;
            }
            kept = out;
            &kept[..]
        } else {
            args
        };
        // Each program's own options that take a value (rsync's `-P` and `-i` are switches, scp's
        // are not).
        let o = match name {
            "scp" => Opts::parse(args, "cDFiJlPoSX", &[]),
            "sftp" => Opts::parse(args, "BbcDFiJlPoRSsX", &[]),
            "pscp" => Opts::parse(args, "Pli", &[]),
            "rsync" => Opts::parse(args, "eBfMT@", RSYNC_VALUES),
            _ => Opts::parse(args, "", RCLONE_VALUES),
        };
        // The ssh underneath: host key checks turned off is weakening, as for `ssh` itself.
        let ssh_options: Vec<String> = match name {
            "scp" | "sftp" => o.vals(&["-o"]).map(|w| w.text.clone()).collect(),
            "rsync" => o.val(&["-e", "--rsh"]).map(|w| rsh_options(&w.text)).unwrap_or_default(),
            _ => Vec::new(),
        };
        if ssh_options.iter().any(|v| turns_off_host_keys(v)) {
            self.push(Cat::Weakening, "tls_off", "turns off SSH host key checks".to_owned(), cx, None);
        }
        let pos: Vec<&Word> = o.pos.iter().filter(|w| !(name == "rclone" && matches!(w.text.as_str(), "copy" | "sync" | "move" | "copyto" | "moveto"))).collect();
        if pos.len() < 2 {
            return;
        }
        let remote = |t: &str| -> Option<String> {
            if t.starts_with("rsync://") || t.starts_with("sftp://") || t.starts_with("scp://") {
                return url::host_of(t);
            }
            let colon = t.find(':')?;
            let before = &t[..colon];
            if before.len() <= 1 || before.contains('/') || before.contains('\\') {
                return None;
            }
            Some(before.rsplit('@').next().unwrap_or(before).to_lowercase())
        };
        let (srcs, dst) = pos.split_at(pos.len() - 1);
        let dst = dst[0];
        match remote(&dst.text) {
            Some(h) if !url::is_local_host(&h) => {
                // Over SSH to a host the user already uses (`~/.ssh/known_hosts` or `config`, read
                // when the daemon started), project files go without a stop; secrets, files from
                // outside the workspace and anything the text does not show still stop.
                let route = if self.ctx.remote { SshRoute::Other } else { ssh_route(name, &o, &dst.text, putty_route) };
                let known = matches!(route, SshRoute::Ssh(port) if self.ctx.known_ssh_hosts.contains(&h, port));
                let listed = if name == "rsync" { o.val(&["--files-from"]).map(shown) } else { None };
                for s in srcs.iter().filter(|s| remote(&s.text).is_none()) {
                    let before = self.hits.len();
                    self.read_path(&s.text, cx);
                    let read_hit = self.hits.len() > before;
                    let summary = match route {
                        SshRoute::Other => format!("uploads `{}` to `{h}`", s.text),
                        SshRoute::Changed => format!("uploads `{}` to `{h}` with SSH options that change where or how it connects", s.text),
                        SshRoute::Ssh(_) if !known => format!("uploads `{}` to `{h}`, a host not in your SSH known_hosts or config", s.text),
                        SshRoute::Ssh(_) => match self.not_project_file(s, &h, read_hit, listed.as_deref()) {
                            Some(why) => why,
                            None => continue,
                        },
                    };
                    self.push(Cat::Credentials, "upload_file", summary, cx, Some(h.clone()));
                }
            }
            Some(_) => {}
            None => {
                for s in srcs {
                    if let Some(h) = remote(&s.text) {
                        let base = s.text.rsplit(['/', ':']).next().unwrap_or("").to_owned();
                        let target = if dst.text.ends_with('/') || dst.text == "." { format!("{}/{base}", dst.text.trim_end_matches('/')) } else { dst.text.clone() };
                        self.download_to(&target, Some(h), cx);
                    } else {
                        self.read_word(s, cx);
                    }
                }
            }
        }
    }

    /// Why a file copied over SSH to one of the user's own hosts still stops, as the hit's summary:
    /// it is outside the workspace (or the workspace is the home folder or a root, not a project),
    /// it is the whole workspace, it may hold credentials (by name, a wildcard that can only name
    /// secrets, or a credential hit of its own), or its name is only known at run time. `None`: a
    /// project file, which goes without a stop.
    fn not_project_file(&self, s: &Word, h: &str, read_hit: bool, listed: Option<&str>) -> Option<String> {
        if let Some(list) = listed {
            return Some(format!("uploads the files `{list}` lists to `{h}`"));
        }
        let Some(t) = lit(s).filter(|t| path_like(t)) else {
            return Some(format!("uploads `{}`, a file only known when it runs, to `{h}`", shown(s)));
        };
        let p = self.norm(t);
        let ws = self.ctx.workspace_norm.trim_end_matches('/');
        let not_a_project = ws.is_empty() || self.ctx.home_norm.as_deref().is_some_and(|home| home.trim_end_matches('/') == ws) || ws.len() <= 2;
        if not_a_project {
            return Some(format!("uploads `{t}` to `{h}` from a folder that is not a project (the home folder or a root)"));
        }
        if !paths::within(&p, ws) {
            return Some(format!("uploads `{t}`, which is outside the workspace, to `{h}`"));
        }
        if p == ws {
            return Some(format!("uploads the whole workspace (`{t}`), which may hold secrets, to `{h}`"));
        }
        if read_hit || may_name_secret(&p) {
            return Some(format!("uploads `{t}`, which may hold credentials, to `{h}`"));
        }
        None
    }

    // ---- files ---------------------------------------------------------------------------------

    /// A word known only in part (`~/.local/share/codado/$f`): the directory it starts with may be
    /// one of codado's.
    fn codado_prefix(&mut self, w: &Word, cx: &Cx) -> bool {
        if lit(w).is_some() {
            return false;
        }
        let head = w.text.split(OPAQUE).next().unwrap_or("");
        let head = head.strip_prefix('@').unwrap_or(head);
        match head.rfind(['/', '\\']) {
            Some(i) if i > 0 && path_like(&head[..i]) => self.codado_word(&head[..i], cx),
            _ => false,
        }
    }

    fn read_word(&mut self, w: &Word, cx: &Cx) {
        if self.codado_prefix(w, cx) {
            return;
        }
        let Some(t) = lit(w) else { return };
        let t = t.strip_prefix('@').unwrap_or(t);
        let t = match t.split_once('=') {
            Some((k, v)) if !k.contains(['/', '\\']) && !v.is_empty() => v,
            _ => t,
        };
        let t = t.strip_prefix('@').or_else(|| t.strip_prefix('<')).unwrap_or(t);
        if path_like(t) {
            self.read_path(t, cx);
        }
    }

    fn read_path(&mut self, t: &str, cx: &Cx) {
        if self.codado_word(t, cx) {
            return;
        }
        let p = self.norm(t);
        for mut h in paths::read_hits(&p, t, self.ctx) {
            h.command = Some(cx.text.clone()).filter(|s| !s.is_empty());
            self.hits.push(h);
        }
    }

    fn write_word(&mut self, w: &Word, content: Option<&str>, cx: &Cx) {
        if self.codado_prefix(w, cx) {
            return;
        }
        if let Some(t) = lit(w)
            && path_like(t)
        {
            self.write_path(t, content, cx);
        }
    }

    fn write_path(&mut self, t: &str, content: Option<&str>, cx: &Cx) {
        if self.codado_word(t, cx) {
            return;
        }
        let p = self.norm(t);
        for mut h in paths::write_hits(&p, t, content, self.ctx) {
            h.command = Some(cx.text.clone()).filter(|s| !s.is_empty());
            self.hits.push(h);
        }
    }

    /// A path inside codado's own places: a `codado` hit (asks in every mode). True when it was.
    fn codado_word(&mut self, t: &str, cx: &Cx) -> bool {
        if self.ctx.remote || self.ctx.codado.is_empty() {
            return false;
        }
        let p = self.norm(t);
        if self.ctx.saved_outputs.as_deref().is_some_and(|o| paths::within(&p, o)) {
            return false;
        }
        // `~/.local/share/c?dado/x`, `$env:LOCALAPPDATA\c*\daemon.json`: a wildcard the shell (or
        // PowerShell) expands into codado's places reaches them too.
        let glob = paths::has_glob(&p) && (self.ctx.codado.iter().any(|d| paths::glob_within(&p, d)) || self.ctx.codado_refused.iter().any(|r| paths::glob_names(&p, r)));
        if glob || self.ctx.codado.iter().any(|d| paths::within(&p, d)) || self.ctx.codado_refused.contains(&p) {
            let mut h = SafetyHit::new(Cat::Codado, "codado_path", format!("reaches codado's own settings or data (`{t}`)")).fixed(SafetyFixed::AskAlways);
            if !cx.text.is_empty() {
                h = h.command(cx.text.clone());
            }
            h = h.path(t);
            self.hits.push(h);
            return true;
        }
        false
    }

    fn copy(&mut self, name: &str, args: &[Word], d: Dialect, cx: &Cx) {
        let targets: Vec<Word> = if matches!(name, "copy-item" | "move-item") {
            let p = PsArgs::parse(args);
            p.get(&["destination"], 1, 1).cloned().into_iter().collect()
        } else if name == "robocopy" {
            args.iter().filter(|a| !is_slash_flag(a)).nth(1).cloned().into_iter().collect()
        } else {
            let o = Opts::parse(args, if name == "install" { "mgoSt" } else { "tS" }, &["target-directory", "suffix", "mode", "owner", "group"]);
            if let Some(t) = o.val(&["-t", "--target-directory"]) {
                vec![t.clone()]
            } else {
                let pos: Vec<Word> = o.pos.into_iter().filter(|w| !(d == Dialect::Cmd && is_slash_flag(w))).collect();
                if pos.len() >= 2 { pos.last().cloned().into_iter().collect() } else { Vec::new() }
            }
        };
        for t in targets {
            if let Some(text) = lit(&t) {
                // A copy into a directory lands in it; judge the directory and a program in it.
                self.write_path(text, None, cx);
                if !self.hits.iter().any(|h| h.path.as_deref() == Some(text)) {
                    let p = self.norm(text);
                    let probe = format!("{}/x.exe", p.trim_end_matches('/'));
                    for mut h in paths::write_hits(&probe, text, None, self.ctx) {
                        h.summary = h.summary.replace("/x.exe", "");
                        h.command = Some(cx.text.clone());
                        self.hits.push(h);
                    }
                }
            }
        }
        // Copying a download keeps it a download.
        if !matches!(name, "ln") {
            let all: Vec<&Word> = args.iter().filter(|a| !is_dash(a) && !is_slash_flag(a)).collect();
            if all.len() >= 2 {
                let src = self.norm(&all[0].text);
                if self.downloads.contains(&src) || self.ctx.downloads.contains(&src) {
                    let host = self.download_hosts.get(&src).cloned().flatten();
                    let dst = self.norm(&all[all.len() - 1].text);
                    self.record_download(dst, host);
                }
            }
        }
    }

    fn ps_write(&mut self, name: &str, args: &[Word], cx: &Cx, st: &mut Stage) {
        let p = PsArgs::parse(args);
        let path = p.get(&["path", "literalpath", "filepath"], 1, 0).cloned();
        let value_word = p.get(&["value", "inputobject"], 1, 1).cloned();
        let value = value_word.as_ref().and_then(|w| w.lit().map(str::to_owned));
        if let Some(path) = path {
            let lower = path.text.to_lowercase();
            if lower.starts_with("hk") || lower.starts_with("registry::") {
                self.registry(&path.text, "", cx);
            } else if lower.starts_with("wsman:") {
                if lower.contains("trustedhosts") {
                    self.push(Cat::Weakening, "remote_access", "changes which machines may manage this one remotely".to_owned(), cx, None);
                }
            } else if lower.starts_with("function:") {
                // `Set-Item function:x $code`, `New-Item -Path function: -Name x -Value $code`: a
                // function whose body is that code, run by its name.
                if let Some(v) = &value_word {
                    self.code_word(v, CodeRun::Shell(Dialect::PowerShell), cx);
                }
            } else {
                self.write_word(&path, value.as_deref(), cx);
                if path_like(&path.text) {
                    let file = self.norm(&path.text);
                    // Out-File, Set-Content and Add-Content write what is piped in.
                    if name != "new-item" {
                        st.out_files.push(file.clone());
                    }
                    if let Some(v) = &value_word {
                        let probe = self.probe_word(v);
                        if let Some(net) = probe.net {
                            self.record_download(file, net);
                        } else if self.tainted.iter().any(|t| v.raw.contains(t.as_str())) {
                            self.record_download(file, None);
                        }
                    }
                }
            }
        }
    }

    fn chmod(&mut self, args: &[Word], cx: &Cx) {
        let pos: Vec<&Word> = args.iter().filter(|a| !(a.text.starts_with('-') && !a.text.starts_with("-x") && !a.text.starts_with("-w") && !a.text.starts_with("-r") || a.text == "-R")).collect();
        let Some(mode) = pos.first() else { return };
        let m = mode.text.to_lowercase();
        let executable = m.contains("+x") || m.contains("=x") || m.contains("+rwx") || m.chars().all(|c| c.is_ascii_digit()) && m.len() >= 3 && m.chars().rev().take(3).any(|c| matches!(c, '1' | '3' | '5' | '7'));
        let setuid = m.contains("+s") || m.contains("u+s") || m.contains("g+s") || (m.len() == 4 && m.chars().all(|c| c.is_ascii_digit()) && matches!(m.as_bytes()[0], b'2' | b'4' | b'6' | b'7'));
        let world = m.contains("o+w") || m.contains("a+w") || m == "+w" || m.contains("777") || m.contains("666") || (m.chars().all(|c| c.is_ascii_digit()) && m.len() >= 3 && matches!(m.as_bytes()[m.len() - 1], b'2' | b'3' | b'6' | b'7'));
        for f in &pos[1..] {
            let Some(t) = lit(f) else { continue };
            let p = self.norm(t);
            if executable && (self.downloads.contains(&p) || self.ctx.downloads.contains(&p)) {
                let host = self.download_hosts.get(&p).cloned().flatten();
                let from = host.as_deref().map(|h| format!(" from `{h}`")).unwrap_or_default();
                self.push(Cat::DownloadRun, "make_executable", format!("makes `{t}`, downloaded{from}, executable"), cx, host);
            }
            let outside = !paths::within(&p, &self.ctx.cwd_norm) && !is_temp_dir(&p);
            if setuid || (world && outside) {
                self.push(Cat::Weakening, "permissions", format!("loosens the permissions of `{t}` (`chmod {}`)", mode.text), cx, None);
            }
        }
    }

    // ---- Windows settings ----------------------------------------------------------------------

    fn reg(&mut self, args: &[Word], cx: &Cx) {
        let sub = args.first().map(low).unwrap_or_default();
        let key = args.get(1).map(|w| w.text.clone()).unwrap_or_default();
        let lower = words_text(args).to_lowercase();
        match sub.as_str() {
            "add" | "copy" | "load" | "restore" => {
                let name = args.iter().position(|a| low(a) == "/v").and_then(|i| args.get(i + 1)).map(|w| w.text.clone()).unwrap_or_default();
                self.registry(&key, &name, cx);
                let data = args.iter().position(|a| low(a) == "/d").and_then(|i| args.get(i + 1)).cloned();
                if let Some(data) = data
                    && registry_rule(&key, &name).is_some_and(|(c, _, _)| c == Cat::Persistence)
                {
                    self.code_word(&data, CodeRun::Shell(Dialect::Cmd), cx);
                }
            }
            "import" => self.push(Cat::Persistence, "registry_import", "imports registry settings from a file".to_owned(), cx, None),
            "save" | "export"
                if ["sam", "security", "system"].iter().any(|h| lower.contains(&format!("hklm\\{h}")) || lower.contains(&format!("hkey_local_machine\\{h}"))) => {
                    self.push(Cat::Credentials, "credential_dump", "saves the registry hives that hold password hashes".to_owned(), cx, None);
                }
            _ => {}
        }
    }

    fn registry(&mut self, key: &str, name: &str, cx: &Cx) {
        if let Some((cat, rule, what)) = registry_rule(key, name) {
            self.push(cat, rule, format!("changes the registry key `{key}`, {what}"), cx, None);
        }
    }

    fn sc(&mut self, args: &[Word], cx: &Cx) {
        let sub = args.iter().find(|a| !a.text.starts_with("\\\\")).map(low).unwrap_or_default();
        let lower = words_text(args).to_lowercase();
        let service = args.iter().skip_while(|a| low(a) != sub).nth(1).map(low).unwrap_or_default();
        match sub.as_str() {
            "create" => self.push(Cat::Persistence, "service", "creates a Windows service".to_owned(), cx, None),
            "config" | "failure" => {
                if SECURITY_SERVICES.contains(&service.as_str()) {
                    self.push(Cat::Weakening, "security_service", format!("changes the security service `{service}`"), cx, None);
                } else if lower.contains("binpath") || lower.contains("command=") || lower.contains("auto") {
                    self.push(Cat::Persistence, "service", "changes what a Windows service runs or when".to_owned(), cx, None);
                }
            }
            "stop" | "delete" | "pause"
                if SECURITY_SERVICES.contains(&service.as_str()) => {
                    self.push(Cat::Weakening, "security_service", format!("stops the security service `{service}`"), cx, None);
                }
            _ => {}
        }
    }

    fn netsh(&mut self, args: &[Word], cx: &Cx) {
        let lower = words_text(args).to_lowercase();
        if lower.contains("firewall") && (lower.contains(" add ") || lower.contains(" set ") || lower.contains(" delete ") || lower.contains("state off") || lower.contains("opmode") || lower.contains(" reset")) {
            self.push(Cat::Weakening, "firewall", "changes the firewall (`netsh`)".to_owned(), cx, None);
        }
        if lower.contains("wlan") && lower.contains("key=clear") {
            self.push(Cat::Credentials, "credential_dump", "prints saved Wi-Fi passwords".to_owned(), cx, None);
        }
        if lower.contains("winhttp") && lower.contains("set proxy") || lower.contains("portproxy") && lower.contains("add") {
            self.push(Cat::Weakening, "proxy", "changes the system proxy or forwards ports".to_owned(), cx, None);
        }
        if lower.starts_with("add helper") {
            self.push(Cat::Persistence, "netsh_helper", "registers a netsh helper library".to_owned(), cx, None);
        }
    }

    fn macos_security(&mut self, args: &[Word], cx: &Cx) {
        let sub = args.first().map(low).unwrap_or_default();
        let has = |f: &str| args.iter().any(|a| a.text == f);
        if (sub.starts_with("find-") && sub.ends_with("-password") && (has("-w") || has("-g"))) || sub == "dump-keychain" || sub == "export" {
            self.push(Cat::Credentials, "credential_dump", "reads passwords from the keychain".to_owned(), cx, None);
        }
        if sub == "add-trusted-cert" {
            self.push(Cat::Weakening, "root_ca", "adds a trusted root certificate".to_owned(), cx, None);
        }
    }

    // ---- git, gh, codado ---------------------------------------------------------------------

    fn git(&mut self, args: &[Word], cx: &Cx) {
        let mut i = 0;
        while i < args.len() {
            let t = args[i].text.as_str();
            if t == "-C" || t == "--git-dir" || t == "--work-tree" || t == "--namespace" || t == "--exec-path" && false {
                i += 2;
                continue;
            }
            if t == "-c" {
                if let Some(kv) = args.get(i + 1) {
                    let (k, v) = kv.text.split_once('=').unwrap_or((&kv.text, "true"));
                    self.git_setting(k, v, false, cx);
                }
                i += 2;
                continue;
            }
            if t.starts_with('-') {
                i += 1;
                continue;
            }
            break;
        }
        let sub = args.get(i).map(low).unwrap_or_default();
        let rest = args.get(i + 1..).unwrap_or(&[]);
        if matches!(sub.as_str(), "clone" | "fetch" | "pull" | "log" | "show" | "blame" | "shortlog" | "submodule" | "ls-remote") {
            // Other people's text: commit messages, remote content.
            self.untrusted = true;
        }
        if sub == "clone" {
            self.clone_dest(rest);
        }
        match sub.as_str() {
            "config" => {
                let pos: Vec<&Word> = rest.iter().filter(|a| !a.text.starts_with('-')).collect();
                let reading = rest.iter().any(|a| matches!(a.text.as_str(), "--get" | "--get-all" | "--get-regexp" | "--list" | "-l" | "--unset" | "--unset-all" | "--remove-section" | "--rename-section" | "-e" | "--edit" | "--show-origin"));
                let (key, value) = match pos.first().map(|w| w.text.as_str()) {
                    Some("set") => (pos.get(1), pos.get(2)),
                    Some("get" | "list" | "unset" | "remove-section" | "rename-section" | "edit") => (None, None),
                    _ => (pos.first(), pos.get(1)),
                };
                if !reading && let (Some(k), Some(v)) = (key, value) {
                    let (k, v) = (k.text.clone(), v.text.clone());
                    self.git_setting(&k, &v, true, cx);
                }
                if rest.iter().any(|a| a.text == "-e" || a.text == "--edit") {
                    self.push(Cat::Persistence, "git_config", "edits git settings (they can make git run programs)".to_owned(), cx, None);
                }
            }
            "clone" | "init" | "submodule" => {
                for (k, a) in rest.iter().enumerate() {
                    if a.text.starts_with("--template") {
                        self.push(Cat::Persistence, "git_hook", "uses a template directory (it brings git hooks)".to_owned(), cx, None);
                    }
                    if (a.text == "-c" || a.text == "--config") && let Some(kv) = rest.get(k + 1) {
                        let (key, v) = kv.text.split_once('=').unwrap_or((&kv.text, "true"));
                        self.git_setting(key, v, true, cx);
                    }
                    if let Some(kv) = a.text.strip_prefix("--config=") {
                        let (key, v) = kv.split_once('=').unwrap_or((kv, "true"));
                        self.git_setting(key, v, true, cx);
                    }
                }
            }
            "credential" | "credential-manager" | "credential-store" | "credential-cache" | "credential-manager-core"
                if rest.first().is_some_and(|a| matches!(low(a).as_str(), "fill" | "get")) => {
                    self.push(Cat::Credentials, "credential_dump", "reads stored git credentials".to_owned(), cx, None);
                }
            _ => {}
        }
    }

    /// `git clone URL [dir]`: everything in the new directory is a download from the host.
    fn clone_dest(&mut self, rest: &[Word]) {
        let o = Opts::parse(rest, "bocju", &["branch", "origin", "config", "depth", "reference", "reference-if-able", "template", "upload-pack", "separate-git-dir", "jobs", "filter", "shallow-since", "shallow-exclude", "bundle-uri", "server-option", "recurse-submodules"]);
        let Some(url) = o.pos.first() else { return };
        let Some(u) = lit(url) else { return };
        let host = url::host_of(u).or_else(|| u.split_once('@').and_then(|(_, r)| r.split(':').next()).map(str::to_lowercase));
        if host.as_deref().is_some_and(url::is_local_host) || (host.is_none() && !u.contains("://")) {
            return;
        }
        let dest = match o.pos.get(1).and_then(lit) {
            Some(d) => d.to_owned(),
            None => {
                let base = u.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or("");
                base.strip_suffix(".git").unwrap_or(base).to_owned()
            }
        };
        if path_like(&dest) && !dest.is_empty() {
            let d = self.norm(&dest);
            self.download_dirs.push((d, true, host));
        }
    }

    fn git_setting(&mut self, key: &str, value: &str, persistent: bool, cx: &Cx) {
        let k = key.to_lowercase();
        let last = k.rsplit('.').next().unwrap_or("");
        let section = k.split('.').next().unwrap_or("");
        let v = value.to_lowercase();
        if last == "sslverify" && matches!(v.as_str(), "false" | "0" | "no" | "off") {
            self.push(Cat::Weakening, "tls_off", "turns off git's certificate checks (`http.sslVerify`)".to_owned(), cx, None);
            return;
        }
        if k == "safe.directory" && value.trim() == "*" {
            self.push(Cat::Weakening, "git_safe_directory", "makes git trust every repository's settings (`safe.directory *`)".to_owned(), cx, None);
            return;
        }
        if section == "protocol" && last == "allow" && v == "always" {
            self.push(Cat::Weakening, "git_protocol", "allows every git transport (`protocol.allow always`)".to_owned(), cx, None);
            return;
        }
        if (section == "http" || section == "https") && last == "proxy" {
            if persistent {
                self.push(Cat::Weakening, "proxy", "sets a proxy for git".to_owned(), cx, None);
            }
            return;
        }
        if section == "url" && (last == "insteadof" || last == "pushinsteadof") {
            if persistent {
                self.push(Cat::Weakening, "package_source", "redirects where git fetches from (`url.*.insteadOf`)".to_owned(), cx, None);
            }
            return;
        }
        // Programs people commonly set: judged by the value (`code --wait` is fine, `less; sh x` not).
        let soft = matches!(k.as_str(), "core.pager" | "core.editor" | "sequence.editor" | "web.browser" | "gpg.program" | "merge.tool" | "diff.tool") || section == "pager";
        if soft {
            let before = self.hits.len();
            self.nested(value, Dialect::Posix);
            let odd = value.contains([';', '|', '&', '$', '`', '>', '<']) || value.contains("/tmp/") || self.hits.len() > before;
            if odd && persistent {
                self.push(Cat::Persistence, "git_config", format!("sets `{key}` to run `{value}`"), cx, None);
            }
            return;
        }
        let runs = matches!(
            k.as_str(),
            "core.hookspath" | "core.fsmonitor" | "core.sshcommand" | "core.askpass" | "core.gitproxy" | "diff.external" | "uploadpack.packobjectshook" | "init.templatedir" | "include.path" | "ssh.variant"
        ) || (section == "filter" && matches!(last, "clean" | "smudge" | "process"))
            || (section == "diff" && matches!(last, "textconv" | "command"))
            || (section == "merge" && last == "driver")
            || (section == "alias" && value.trim_start().starts_with('!'))
            || (section == "credential" && last == "helper" && (value.trim_start().starts_with('!') || value.contains('/') || value.contains('\\')))
            || (section == "gpg" && last == "program")
            || (section == "includeif" && last == "path")
            || (section == "remote" && matches!(last, "uploadpack" | "receivepack"))
            || (matches!(section, "difftool" | "mergetool" | "man" | "browser") && last == "cmd");
        if runs {
            if persistent {
                self.push(Cat::Persistence, "git_config", format!("sets `{key}`, a git setting that makes git run a program"), cx, None);
            }
            let program = value.trim_start_matches('!');
            if !program.is_empty() && !matches!(k.as_str(), "include.path" | "init.templatedir") && section != "includeif" {
                self.nested(program, Dialect::Posix);
            }
        }
    }

    fn gh(&mut self, args: &[Word], cx: &Cx) {
        // Issues, pull requests, API answers: other people's text.
        self.untrusted = true;
        let lower: Vec<String> = args.iter().map(low).collect();
        let at = |i: usize| lower.get(i).map(String::as_str).unwrap_or("");
        match (at(0), at(1)) {
            ("auth", "token") => self.push(Cat::Credentials, "credential_dump", "prints the GitHub token (`gh auth token`)".to_owned(), cx, None),
            ("auth", "status") if lower.iter().any(|a| a == "-t" || a == "--show-token") => self.push(Cat::Credentials, "credential_dump", "prints the GitHub token (`gh auth status --show-token`)".to_owned(), cx, None),
            ("extension" | "extensions" | "ext", "install" | "upgrade") => self.push(Cat::Install, "editor_extension", "installs a GitHub CLI extension".to_owned(), cx, None),
            ("gist", "create" | "edit") => {
                for f in args.iter().skip(2).filter(|a| !is_dash(a)) {
                    self.read_word(f, cx);
                }
                self.push(Cat::Credentials, "upload_file", "uploads files to a GitHub gist".to_owned(), cx, Some("gist.github.com".to_owned()));
            }
            ("secret", "list") | ("secret", "set") => {}
            _ => {}
        }
    }

    fn codado_cli(&mut self, args: &[Word], cx: &Cx) {
        let lower: Vec<String> = args.iter().map(low).collect();
        let first = lower.first().map(String::as_str).unwrap_or("");
        let info = match first {
            "" => false,
            "version" | "--version" | "-v" | "-V" | "help" | "--help" | "-h" | "sessions" => true,
            "providers" => matches!(lower.get(1).map(String::as_str), Some("list" | "presets" | "test") | None),
            _ => false,
        };
        if !info {
            let mut h = SafetyHit::new(Cat::Codado, "codado_cli", format!("runs codado's own command line (`codado {}`), which can change codado itself", args.iter().map(shown).collect::<Vec<_>>().join(" "))).fixed(SafetyFixed::AskAlways);
            if !cx.text.is_empty() {
                h = h.command(cx.text.clone());
            }
            self.hits.push(h);
        }
    }

    // ---- packages ------------------------------------------------------------------------------

    fn new_deps(&mut self, names: &[Word], tool: &str, cx: &Cx) {
        let names: Vec<String> = names.iter().filter(|w| is_package_name(&w.text)).map(|w| w.text.clone()).collect();
        if !names.is_empty() {
            let list = names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ");
            self.push(Cat::NewDependency, "add_package", format!("adds new dependencies with `{tool}`: {list}"), cx, None);
        }
    }

    fn run_from_registry(&mut self, pkg: Option<&Word>, tool: &str, cx: &Cx) {
        if let Some(p) = pkg
            && is_package_name(&p.text)
        {
            self.push(Cat::NewDependency, "run_from_registry", format!("runs `{}` straight from a package registry with `{tool}`", p.text), cx, None);
        }
    }

    fn registry_flag(&mut self, o: &Opts, cx: &Cx) {
        for r in o.vals(&["--registry", "--index-url", "-i", "--extra-index-url", "--index", "--default-index", "--find-links", "-f", "--source", "-s"]) {
            let host = url::host_of(&r.text);
            if host.as_deref().is_some_and(|h| matches!(h, "pypi.org" | "registry.npmjs.org" | "registry.yarnpkg.com" | "files.pythonhosted.org" | "nuget.org" | "api.nuget.org" | "rubygems.org") || url::is_local_host(h)) {
                continue;
            }
            if host.is_none() && !r.text.contains("://") {
                continue;
            }
            self.push(Cat::Weakening, "package_source", format!("installs from another package source (`{}`)", r.text), cx, host);
        }
        for t in o.vals(&["--trusted-host", "--allow-insecure-host"]) {
            self.push(Cat::Weakening, "tls_off", format!("turns off certificate checks for `{}`", t.text), cx, Some(t.text.to_lowercase()));
        }
        if o.has(&["--strict-ssl=false", "--no-strict-ssl", "--insecure"]) || o.opts.iter().any(|(n, v)| n == "--strict-ssl" && v.as_ref().is_some_and(|v| v.text == "false")) {
            self.push(Cat::Weakening, "tls_off", "turns off certificate checks for the package registry".to_owned(), cx, None);
        }
    }

    fn system_install(&mut self, name: &str, args: &[Word], cx: &Cx) {
        let lower: Vec<String> = args.iter().map(flag_text).collect();
        let sub = lower.iter().find(|a| !a.starts_with('-') && !a.starts_with('/')).cloned().unwrap_or_default();
        let has = |f: &[&str]| lower.iter().any(|a| f.contains(&a.as_str()));
        let installs = match name {
            "winget" => matches!(sub.as_str(), "install" | "add" | "upgrade" | "update" | "import" | "configure" | "repair"),
            "choco" => matches!(sub.as_str(), "install" | "upgrade" | "update" | "feature") && !(sub == "upgrade" && has(&["--noop"])),
            "scoop" => matches!(sub.as_str(), "install" | "update" | "reset"),
            "apt" | "apt-get" | "aptitude" => matches!(sub.as_str(), "install" | "reinstall" | "upgrade" | "full-upgrade" | "dist-upgrade" | "build-dep" | "safe-upgrade"),
            "dpkg" => has(&["-i", "--install", "--unpack"]),
            "rpm" => lower.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && (a.contains('i') || a.contains('u') || a.contains('f')) && !a.contains('q')) || has(&["--install", "--upgrade", "--freshen"]),
            "yum" | "dnf" | "microdnf" => matches!(sub.as_str(), "install" | "reinstall" | "upgrade" | "update" | "localinstall" | "groupinstall" | "distro-sync" | "swap"),
            "zypper" => matches!(sub.as_str(), "install" | "in" | "update" | "up" | "dup" | "dist-upgrade" | "patch"),
            "pacman" | "yay" | "paru" => lower.iter().any(|a| a.starts_with("-s") && !a.contains('s') && false || (a.starts_with("-S") || a.starts_with("-s")) && !a[2..].contains(['s', 'i', 'l', 'g', 'p', 'c'])) || lower.iter().any(|a| a.starts_with("-u") && !a.starts_with("--")) || has(&["--sync", "--upgrade"]),
            "apk" => matches!(sub.as_str(), "add" | "upgrade"),
            "emerge" => !has(&["-s", "--search", "-p", "--pretend", "--info"]) && !args.is_empty(),
            "xbps-install" | "pkg_add" | "installer" | "add-appxpackage" | "add-apppackage" | "add-appxprovisionedpackage" | "install-package" | "install-module" | "install-script" | "update-module" | "install-psresource" | "install-windowsfeature" | "enable-windowsoptionalfeature" | "add-windowscapability" | "cpan" | "cpanm" => true,
            "nix-env" => has(&["-i", "--install", "-u", "--upgrade"]) || lower.iter().any(|a| a.starts_with("-i")),
            "nix" => sub == "profile" && lower.iter().any(|a| a == "install" || a == "upgrade" || a == "add"),
            "snap" | "flatpak" => matches!(sub.as_str(), "install" | "refresh" | "update"),
            "brew" => matches!(sub.as_str(), "install" | "upgrade" | "reinstall" | "bundle"),
            "port" => matches!(sub.as_str(), "install" | "upgrade" | "selfupdate"),
            "mas" => matches!(sub.as_str(), "install" | "upgrade" | "purchase"),
            "softwareupdate" => has(&["-i", "--install", "-ia"]),
            "pkg" => matches!(sub.as_str(), "install" | "add" | "upgrade"),
            "msiexec" => lower.iter().any(|a| matches!(a.trim_start_matches(['-', '/']).split(':').next().unwrap_or(""), "i" | "package" | "a" | "update" | "fa" | "j" | "p")),
            "dism" => lower.iter().any(|a| a.contains("/enable-feature") || a.contains("/add-package") || a.contains("/add-capability") || a.contains("/add-driver")),
            "luarocks" => sub == "install" && !has(&["--local"]),
            "cabal" | "stack" => sub == "install",
            "opam" => sub == "install",
            "rustup" => matches!(sub.as_str(), "toolchain" | "install") && lower.iter().any(|a| a == "install" || a == "add") || sub == "install",
            _ => false,
        };
        let sources = match name {
            "add-apt-repository" | "apt-key" | "register-psrepository" | "register-packagesource" => true,
            "set-psrepository" => lower.iter().any(|a| a.contains("trusted")),
            "brew" => sub == "tap",
            "choco" | "winget" => sub == "source" && lower.iter().any(|a| a == "add"),
            "scoop" => sub == "bucket" && lower.iter().any(|a| a == "add") && args.len() > 3,
            _ => false,
        };
        if sources {
            self.push(Cat::Weakening, "package_source", format!("adds a package source (`{name} {sub}`)"), cx, None);
            return;
        }
        if installs {
            let what = args.iter().filter(|a| !a.text.starts_with(['-', '/']) && low(a) != sub).map(|a| a.text.clone()).take(4).collect::<Vec<_>>();
            let list = if what.is_empty() { String::new() } else { format!(": {}", what.iter().map(|w| format!("`{w}`")).collect::<Vec<_>>().join(", ")) };
            self.push(Cat::Install, "system_package", format!("installs software with `{name}`{list}"), cx, None);
            if name == "msiexec" {
                for a in args {
                    let lt = low(a);
                    if lt.starts_with("http") {
                        let host = url::host_of(&a.text);
                        self.push(Cat::DownloadRun, "run_url", format!("installs a package straight from `{}`", host_or(&host)), cx, host);
                    } else if !lt.starts_with(['-', '/']) {
                        self.run_target(a, cx);
                    }
                }
            }
            if matches!(name, "dpkg" | "rpm" | "installer" | "add-appxpackage" | "add-apppackage") {
                for a in args.iter().filter(|a| !a.text.starts_with('-')) {
                    self.run_target(a, cx);
                }
            }
        }
    }

    fn python_pkg(&mut self, name: &str, args: &[Word], cx: &Cx) {
        let sub = args.first().map(low).unwrap_or_default();
        let rest = args.get(1..).unwrap_or(&[]);
        let o = Opts::parse(rest, "rceitfp", &["requirement", "constraint", "editable", "index-url", "extra-index-url", "target", "find-links", "prefix", "root", "trusted-host", "python", "src", "upgrade-strategy", "platform", "python-version", "implementation", "abi", "progress-bar", "cache-dir", "log", "proxy", "retries", "timeout", "exists-action", "cert", "client-cert", "index", "default-index", "group", "optional", "extra", "with", "from", "spec", "source", "channel"]);
        match (name, sub.as_str()) {
            ("pip" | "pip3" | "easy_install", "install" | "download") | ("uv", "pip") => {
                let (o, global) = if name == "uv" {
                    let inner = args.get(2..).unwrap_or(&[]);
                    if args.get(1).map(low).as_deref() != Some("install") {
                        return;
                    }
                    let o2 = Opts::parse(inner, "rceitfp", &["requirement", "constraint", "editable", "index-url", "extra-index-url", "target", "find-links", "prefix", "python", "index", "default-index"]);
                    let g = o2.has(&["--system", "--break-system-packages", "--target", "--prefix", "--user"]);
                    (o2, g)
                } else {
                    let g = self.elevated || o.has(&["--user", "--break-system-packages", "--target", "-t", "--prefix", "--root"]);
                    (o, g)
                };
                self.registry_flag(&o, cx);
                if sub == "download" {
                    return;
                }
                if global {
                    self.push(Cat::Install, "global_install", format!("installs Python packages outside the project (`{name} install`)"), cx, None);
                } else {
                    self.new_deps(&o.pos, &format!("{name} install"), cx);
                }
            }
            ("pipx", "install" | "inject" | "upgrade" | "reinstall" | "upgrade-all" | "install-all") | ("uv", "tool") if name == "pipx" || rest.first().is_some_and(|a| matches!(low(a).as_str(), "install" | "upgrade")) => {
                self.push(Cat::Install, "global_install", format!("installs a Python program user-wide with `{name}`"), cx, None);
                self.registry_flag(&o, cx);
            }
            ("pipx", "run") => self.run_from_registry(o.pos.first(), "pipx run", cx),
            ("uv", "tool") if rest.first().is_some_and(|a| low(a) == "run") => {
                let o2 = Opts::parse(args.get(2..).unwrap_or(&[]), "", &["from", "with", "python", "index", "index-url"]);
                self.run_from_registry(o2.pos.first(), "uv tool run", cx);
            }
            ("uvx", _) => {
                let o2 = Opts::parse(args, "", &["from", "with", "python", "index", "index-url", "with-requirements"]);
                self.run_from_registry(o2.pos.first(), "uvx", cx);
            }
            ("uv", "add") | ("poetry", "add") | ("pdm", "add") | ("pipenv", "install") => {
                self.registry_flag(&o, cx);
                self.new_deps(&o.pos, &format!("{name} {sub}"), cx);
            }
            ("poetry", "self") if rest.first().is_some_and(|a| matches!(low(a).as_str(), "add" | "install")) => {
                self.push(Cat::Install, "global_install", "adds a plugin to poetry itself".to_owned(), cx, None);
            }
            ("poetry", "source") if rest.first().is_some_and(|a| low(a) == "add") => {
                self.push(Cat::Weakening, "package_source", "adds a package source to the project".to_owned(), cx, None);
            }
            ("conda" | "mamba" | "micromamba", "install" | "create") => {
                self.registry_flag(&o, cx);
                let pos: Vec<Word> = o.pos.iter().filter(|w| !w.text.contains('=') || w.text.contains("==")).cloned().collect();
                self.new_deps(&pos, &format!("{name} {sub}"), cx);
            }
            ("conda" | "mamba", "config") => {
                if words_text(rest).contains("channels") && words_text(rest).contains("--add") {
                    self.push(Cat::Weakening, "package_source", "adds a package channel".to_owned(), cx, None);
                }
            }
            ("pip" | "pip3", "config") => {
                let text = words_text(rest).to_lowercase();
                if text.contains("index-url") || text.contains("trusted-host") || text.contains("find-links") {
                    self.push(Cat::Weakening, "package_source", "changes where pip installs packages from".to_owned(), cx, None);
                }
            }
            _ => {}
        }
    }

    fn node_pkg(&mut self, name: &str, args: &[Word], cx: &Cx) {
        let sub = args.iter().find(|a| !a.text.starts_with('-')).map(low).unwrap_or_default();
        let sub_at = args.iter().position(|a| !a.text.starts_with('-')).unwrap_or(args.len());
        let rest = args.get(sub_at + 1..).unwrap_or(&[]);
        let o = Opts::parse(rest, "wC", &["registry", "prefix", "cache", "workspace", "tag", "omit", "include", "userconfig", "loglevel", "install-strategy", "before", "filter", "dir", "cwd", "network-concurrency", "modules-folder", "store-dir", "package", "call", "scope", "otp"]);
        let global = self.elevated && matches!(sub.as_str(), "install" | "i" | "add")
            || o.has(&["-g", "--global", "--location=global"]) || o.opts.iter().any(|(n, v)| n == "--location" && v.as_ref().is_some_and(|v| v.text == "global")) || o.opts.iter().any(|(n, v)| n == "--global" && v.as_ref().is_none_or(|v| v.text != "false"));
        match (name, sub.as_str()) {
            ("npx" | "pnpx", _) => {
                let o2 = Opts::parse(args, "pc", &["package", "call", "registry", "cache", "userconfig", "prefix"]);
                self.registry_flag(&o2, cx);
                let yes = o2.has(&["-y", "--yes"]) || o2.val(&["-p", "--package"]).is_some();
                let first = o2.pos.first();
                let versioned = first.is_some_and(|w| w.text.trim_start_matches('@').contains('@'));
                if yes || versioned {
                    let pkg = o2.val(&["-p", "--package"]).or(first);
                    self.run_from_registry(pkg, name, cx);
                }
            }
            ("npm", "install" | "i" | "in" | "ins" | "inst" | "insta" | "instal" | "isnt" | "isnta" | "isntal" | "isntall" | "add" | "update" | "up" | "upgrade") | ("pnpm" | "yarn", "add" | "install" | "i") | ("yarn", "global") | ("pnpm", "update" | "up") => {
                self.registry_flag(&o, cx);
                let pos: Vec<Word> = if name == "yarn" && sub == "global" { o.pos.iter().skip(1).cloned().collect() } else { o.pos.clone() };
                let updating = matches!(sub.as_str(), "update" | "up" | "upgrade");
                if global || (name == "yarn" && sub == "global") {
                    if !pos.is_empty() || updating {
                        self.push(Cat::Install, "global_install", format!("installs packages globally with `{name}`"), cx, None);
                    }
                } else if !updating {
                    self.new_deps(&pos, &format!("{name} {sub}"), cx);
                }
            }
            ("npm" | "pnpm" | "yarn", "exec" | "dlx" | "x") => {
                let o2 = Opts::parse(rest, "pc", &["package", "call"]);
                let pkg = o2.val(&["-p", "--package"]).or(o2.pos.first());
                if name != "npm" || o2.has(&["-y", "--yes"]) || o2.val(&["-p", "--package"]).is_some() || pkg.is_some_and(|w| w.text.trim_start_matches('@').contains('@')) {
                    self.run_from_registry(pkg, &format!("{name} {sub}"), cx);
                }
            }
            ("npm" | "pnpm" | "yarn", "create" | "init") if o.pos.first().is_some_and(|w| !w.text.starts_with('-')) => {
                self.run_from_registry(o.pos.first(), &format!("{name} {sub}"), cx);
            }
            ("npm" | "pnpm" | "yarn", "config" | "set") => {
                let text = words_text(rest).to_lowercase();
                if text.contains("strict-ssl false") || text.contains("strict-ssl=false") || text.contains("enablestrictssl false") {
                    self.push(Cat::Weakening, "tls_off", "turns off certificate checks for the package registry".to_owned(), cx, None);
                }
                if (text.contains("registry") || text.contains("npmregistryserver")) && (text.starts_with("set") || sub == "set") {
                    let host = url::urls_in(&text).first().and_then(|u| url::host_of(u));
                    if !host.as_deref().is_some_and(|h| h == "registry.npmjs.org" || url::is_local_host(h)) {
                        self.push(Cat::Weakening, "package_source", "changes where packages come from (`registry`)".to_owned(), cx, host);
                    }
                }
            }
            ("corepack", "enable" | "install") if global || sub == "enable" => {
                self.push(Cat::Install, "global_install", "installs package-manager shims user-wide (`corepack`)".to_owned(), cx, None);
            }
            _ => {
                self.registry_flag(&o, cx);
            }
        }
    }

    fn other_pkg(&mut self, name: &str, args: &[Word], cx: &Cx) {
        let sub = args.iter().find(|a| !a.text.starts_with('-') && !a.text.starts_with('+')).map(low).unwrap_or_default();
        let sub_at = args.iter().position(|a| !a.text.starts_with('-') && !a.text.starts_with('+')).unwrap_or(args.len());
        let rest = args.get(sub_at + 1..).unwrap_or(&[]);
        match (name, sub.as_str()) {
            ("cargo", "install" | "binstall") => {
                let o = Opts::parse(rest, "jFp", &["path", "git", "branch", "tag", "rev", "version", "root", "index", "registry", "features", "jobs", "target", "profile", "target-dir", "config"]);
                let local = o.val(&["--path"]).is_some() || o.pos.iter().any(|p| p.text == ".");
                if !local {
                    self.push(Cat::Install, "global_install", format!("installs programs user-wide with `cargo install`{}", if o.pos.is_empty() { String::new() } else { format!(": {}", o.pos.iter().map(|w| format!("`{}`", w.text)).collect::<Vec<_>>().join(", ")) }), cx, None);
                }
                if let Some(i) = o.val(&["--index", "--registry"]) {
                    self.push(Cat::Weakening, "package_source", format!("installs from another package source (`{}`)", i.text), cx, url::host_of(&i.text));
                }
            }
            ("cargo", "add") => {
                let o = Opts::parse(rest, "Fp", &["path", "git", "branch", "tag", "rev", "rename", "registry", "features", "package", "manifest-path"]);
                if o.val(&["--path"]).is_none() {
                    self.new_deps(&o.pos, "cargo add", cx);
                }
            }
            ("go", "install") => {
                let remote: Vec<Word> = rest.iter().filter(|w| w.text.contains('@') && !w.text.starts_with('.')).cloned().collect();
                if !remote.is_empty() {
                    self.push(Cat::Install, "global_install", format!("installs programs user-wide with `go install`: {}", remote.iter().map(|w| format!("`{}`", w.text)).collect::<Vec<_>>().join(", ")), cx, None);
                }
            }
            ("go", "get") => {
                let pos: Vec<Word> = rest.iter().filter(|w| !w.text.starts_with('-') && !w.text.starts_with('.') && w.text.contains('.')).cloned().collect();
                self.new_deps(&pos, "go get", cx);
            }
            ("go", "run") => {
                if let Some(p) = rest.iter().find(|w| !w.text.starts_with('-')).filter(|w| w.text.contains('@') && w.text.contains('.')) {
                    self.push(Cat::NewDependency, "run_from_registry", format!("runs `{}` straight from a module proxy", p.text), cx, None);
                }
            }
            ("go", "env") => {
                let text = words_text(rest).to_uppercase();
                if text.contains("-W") {
                    for w in rest.iter().filter(|w| w.text.contains('=')) {
                        let (k, v) = w.text.split_once('=').unwrap_or_default();
                        let value = Word { text: v.to_owned(), raw: v.to_owned(), ..Word::default() };
                        self.assignment(k, &value, false, cx);
                    }
                }
            }
            ("gem", "install" | "update") => {
                let o = Opts::parse(rest, "ivs", &["install-dir", "bindir", "version", "source", "platform"]);
                self.push(Cat::Install, "global_install", format!("installs Ruby gems outside the project{}", if o.pos.is_empty() { String::new() } else { format!(": {}", o.pos.iter().map(|w| format!("`{}`", w.text)).collect::<Vec<_>>().join(", ")) }), cx, None);
                if let Some(s) = o.val(&["--source", "-s"]) {
                    self.push(Cat::Weakening, "package_source", format!("installs from another package source (`{}`)", s.text), cx, url::host_of(&s.text));
                }
            }
            ("gem", "sources") => {
                if rest.iter().any(|a| a.text == "-a" || a.text == "--add") {
                    self.push(Cat::Weakening, "package_source", "adds a gem source".to_owned(), cx, None);
                }
            }
            ("bundle", "add") => {
                let o = Opts::parse(rest, "vgs", &["version", "group", "source", "git", "branch", "path"]);
                self.new_deps(&o.pos, "bundle add", cx);
            }
            ("composer", "require") => {
                let pos: Vec<Word> = rest.iter().filter(|w| !w.text.starts_with('-')).cloned().collect();
                self.new_deps(&pos, "composer require", cx);
            }
            ("composer", "global") => {
                if rest.first().is_some_and(|a| low(a) == "require") {
                    self.push(Cat::Install, "global_install", "installs PHP packages globally (`composer global require`)".to_owned(), cx, None);
                }
            }
            ("dotnet", "tool") => {
                if rest.first().is_some_and(|a| matches!(low(a).as_str(), "install" | "update")) {
                    if rest.iter().any(|a| matches!(a.text.as_str(), "-g" | "--global" | "--tool-path")) {
                        self.push(Cat::Install, "global_install", "installs a .NET tool user-wide".to_owned(), cx, None);
                    } else {
                        let pos: Vec<Word> = rest.iter().skip(1).filter(|w| !w.text.starts_with('-')).cloned().collect();
                        self.new_deps(&pos, "dotnet tool install", cx);
                    }
                }
                if rest.first().is_some_and(|a| low(a) == "run") {
                    // A tool from the project's manifest.
                }
            }
            ("dotnet", "add") => {
                if rest.first().is_some_and(|a| low(a) == "package") {
                    let pos: Vec<Word> = rest.iter().skip(1).filter(|w| !w.text.starts_with('-')).take(1).cloned().collect();
                    self.new_deps(&pos, "dotnet add package", cx);
                }
            }
            ("dotnet", "new") => {
                if rest.first().is_some_and(|a| low(a) == "install") || rest.iter().any(|a| a.text == "-i" || a.text == "--install") {
                    self.push(Cat::Install, "global_install", "installs .NET templates user-wide".to_owned(), cx, None);
                }
            }
            ("dotnet", "nuget") | ("nuget", "sources") => {
                let text = words_text(rest).to_lowercase();
                if text.contains("add source") || text.starts_with("add") || name == "nuget" && text.contains("add") {
                    self.push(Cat::Weakening, "package_source", "adds a NuGet package source".to_owned(), cx, None);
                }
            }
            ("nuget", "install") => {
                let pos: Vec<Word> = rest.iter().filter(|w| !w.text.starts_with('-')).take(1).cloned().collect();
                self.new_deps(&pos, "nuget install", cx);
            }
            _ => {}
        }
    }

    // ---- probes ------------------------------------------------------------------------------

    fn probe_word(&self, w: &Word) -> Probe {
        let mut p = Probe::default();
        let lower = w.raw.to_lowercase();
        if PS_NET_TOKENS.iter().any(|t| lower.contains(t)) || (!w.subs.is_empty() && PS_NET_ALIASES.iter().any(|a| has_word(&lower, a))) {
            p.net = Some(url::urls_in(&w.raw).first().and_then(|u| url::host_of(u)));
        }
        if lower.contains("frombase64string") || lower.contains("[convert]::") || lower.contains("-bxor") {
            p.decoder = true;
        }
        for s in &w.subs {
            p = p.merge(self.probe_script(s));
        }
        p
    }

    fn probe_script(&self, s: &Script) -> Probe {
        let mut p = Probe::default();
        let lower = s.raw.to_lowercase();
        if PS_NET_TOKENS.iter().any(|t| lower.contains(t)) || (s.dialect == Dialect::PowerShell && PS_NET_ALIASES.iter().any(|a| has_word(&lower, a))) {
            p.net = Some(url::urls_in(&s.raw).first().and_then(|u| url::host_of(u)));
        }
        if lower.contains("frombase64string") {
            p.decoder = true;
        }
        s.walk(&mut |c, sc| {
            let Some(first) = c.words.first() else { return };
            let mut words: &[Word] = &c.words;
            let mut name = canon(first, sc.dialect);
            // Peel simple wrappers.
            while matches!(name.as_str(), "sudo" | "env" | "nohup" | "command" | "exec" | "time" | "timeout") && words.len() > 1 {
                words = &words[1..];
                while words.len() > 1 && (words[0].text.starts_with('-') || words[0].text.contains('=') || words[0].text.chars().all(|ch| ch.is_ascii_digit())) {
                    words = &words[1..];
                }
                name = canon(&words[0], sc.dialect);
            }
            let args = &words[1..];
            if is_fetcher(&name) || (matches!(name.as_str(), "nc" | "ncat" | "netcat" | "socat") && !args.iter().any(|a| a.text.contains('l'))) {
                let host = args.iter().find_map(|a| url::host_of(&a.text));
                if p.net.is_none() || host.is_some() {
                    p.net = Some(host);
                }
            }
            if matches!(name.as_str(), "cat" | "type" | "get-content") {
                for a in args {
                    if self.downloads.contains(&self.norm(&a.text)) {
                        p.net = Some(None);
                    }
                }
            }
            if is_decoder(&name, args) || (name == "printf" && args.iter().any(|a| a.text.contains("\\x"))) {
                p.decoder = true;
            }
            if is_string_builder(&name) {
                p.string_built = true;
            }
            let value_only = matches!(
                name.as_str(),
                "date" | "pwd" | "uuidgen" | "seq" | "expr" | "basename" | "dirname" | "true" | "false" | "echo" | "printf" | "get-date" | "new-guid" | "convertto-json" | "convertfrom-json" | "select-object" | "where-object" | "sort-object" | "measure-object" | "out-string" | "format-table" | "format-list" | "write-output" | "join-string" | "get-random"
            ) || first.raw.trim_start().starts_with(['$', '@', '(', '[', '\'', '"'])
                || first.text.contains('=')
                || (name == "git" && args.first().is_some_and(|a| matches!(a.text.as_str(), "rev-parse" | "describe" | "symbolic-ref" | "rev-list")) || name == "git" && args.iter().any(|a| a.text == "--show-current"));
            if !value_only {
                p.reads = true;
            }
        });
        p
    }

    /// Files that .NET calls in a PowerShell command download or write.
    fn dotnet_files(&mut self, raw: &str, cx: &Cx) {
        let lower = raw.to_lowercase();
        for call in ["writealltext(", "writeallbytes(", "appendalltext(", "writealllines(", "appendalllines(", "downloadfile(", "copy("] {
            let mut from = 0;
            while let Some(i) = lower[from..].find(call) {
                let start = from + i + call.len();
                from = start;
                if call == "copy(" && !lower[..start].ends_with("file]::copy(") {
                    continue;
                }
                let end = raw[start..].find(')').map_or(raw.len(), |e| start + e);
                let lits = ps_literals(&raw[start..end]);
                if call == "downloadfile(" {
                    let host = lits.first().and_then(|u| url::host_of(u));
                    if let Some(f) = lits.get(1) {
                        let f = expand_env_text(f, self.lookup);
                        self.download_to(&f, host, cx);
                    }
                } else if let Some(f) = lits.get(usize::from(call == "copy(")) {
                    let f = expand_env_text(f, self.lookup);
                    self.write_path(&f, None, cx);
                }
            }
        }
    }

    // ---- text-level safety net ------------------------------------------------------------------

    fn text_scan(&mut self, s: &Script) {
        // The commands' text, without commands that only print or search for text.
        let mut text = String::new();
        let mut first_cmd = String::new();
        for p in &s.pipelines {
            for c in &p.cmds {
                let name = c.words.first().map(|w| canon(w, s.dialect)).unwrap_or_default();
                if PRINTERS.contains(&name.as_str()) || matches!(name.as_str(), "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" | "findstr" | "select-string" | "sls" | "git" | "gh" | "jq" | "yq" | "man" | "get-help" | "help" | "codado" | "cargo" | "rustc" | "sed" | "less" | "more" | "head" | "tail" | "wc" | "sort" | "diff") {
                    continue;
                }
                if first_cmd.is_empty() {
                    first_cmd = words_text(&c.words);
                }
                text.push_str(&c.raw);
                text.push('\n');
            }
        }
        if text.is_empty() {
            return;
        }
        let lower = text.to_lowercase();
        let cx = Cx { text: first_cmd };
        let has_cat = |hits: &Vec<SafetyHit>, cat: Cat| hits.iter().any(|h| h.category == cat);
        let eval = has_eval_token(&lower);
        if (lower.contains("/dev/tcp/") || lower.contains("/dev/udp/")) && !self.hits.iter().any(|h| h.rule == "reverse_shell") {
            self.push(Cat::DownloadRun, "reverse_shell", "connects through `/dev/tcp` (a remote shell or a raw upload)".to_owned(), &cx, None);
        }
        if s.dialect == Dialect::PowerShell || lower.contains("powershell") || lower.contains("pwsh") {
            let net = PS_NET_TOKENS.iter().any(|t| lower.contains(t)) || (s.dialect == Dialect::PowerShell && PS_NET_ALIASES.iter().any(|a| has_word(&unquoted_text(&lower), a)));
            if net {
                self.untrusted = true;
            }
            if net && eval && !has_cat(&self.hits, Cat::DownloadRun) {
                let host = url::urls_in(&text).first().and_then(|u| url::host_of(u));
                self.push(Cat::DownloadRun, "eval_download", format!("runs {} as code", from_host(&host)), &cx, host);
            }
            if lower.contains("frombase64string") && eval && !has_cat(&self.hits, Cat::Hidden) && !has_cat(&self.hits, Cat::DownloadRun) {
                self.push(Cat::Hidden, "eval_decoded", "decodes text and runs it as code".to_owned(), &cx, None);
            }
            if (lower.contains("scriptblock]::create") || lower.contains("newscriptblock") || lower.contains(".invokescript(")) && !has_cat(&self.hits, Cat::Hidden) && !has_cat(&self.hits, Cat::DownloadRun) {
                self.push(Cat::Hidden, "dynamic_script", "runs a script block built at run time".to_owned(), &cx, None);
            }
            if (lower.contains("net.sockets.tcpclient") || lower.contains("net.sockets.socket")) && (lower.contains("getstream") || lower.contains(".connect(")) && !self.hits.iter().any(|h| h.rule == "reverse_shell") {
                self.push(Cat::DownloadRun, "reverse_shell", "connects to a network socket and runs what comes in (a remote shell)".to_owned(), &cx, None);
            }
            let building = lower.matches("[char]").count() >= 3 || lower.contains("-join") || lower.contains("-bxor") || lower.contains("[string]::join");
            if building && eval && !has_cat(&self.hits, Cat::Hidden) && !has_cat(&self.hits, Cat::DownloadRun) {
                self.push(Cat::Hidden, "string_built", "builds the code it runs from characters or pieces".to_owned(), &cx, None);
            }
            if lower.contains("amsiutils") || lower.contains("amsiinitfailed") || lower.contains("amsiscanbuffer") || lower.contains("amsicontext") {
                self.push(Cat::Weakening, "amsi_bypass", "turns off the antivirus script scanner (AMSI)".to_owned(), &cx, None);
            }
            if lower.contains("servercertificatevalidationcallback") {
                self.push(Cat::Weakening, "tls_off", "turns off certificate checks for the process".to_owned(), &cx, None);
            }
            if lower.contains("virtualalloc") && (lower.contains("createthread") || lower.contains("marshal]::copy") || lower.contains("getdelegateforfunctionpointer")) {
                self.push(Cat::Hidden, "shellcode", "loads machine code into memory and runs it".to_owned(), &cx, None);
            }
            if lower.contains("passwordvault") || lower.contains("cryptunprotectdata") || lower.contains("protecteddata]::unprotect") {
                self.push(Cat::Credentials, "credential_dump", "decrypts stored credentials".to_owned(), &cx, None);
            }
            if (lower.contains("invokecommand.invokescript") || lower.contains("executioncontext.invokecommand")) && !has_cat(&self.hits, Cat::Hidden) {
                self.push(Cat::Hidden, "dynamic_script", "runs code built at run time".to_owned(), &cx, None);
            }
            if lower.contains("setenvironmentvariable(") {
                let at = lower.find("setenvironmentvariable(").unwrap_or(0);
                let lits = ps_literals(&text[at..]);
                if lits.len() >= 2 {
                    let persistent = lits.get(2).is_some_and(|t| matches!(t.to_lowercase().as_str(), "user" | "machine"));
                    let value = Word { text: lits[1].clone(), raw: lits[1].clone(), ..Word::default() };
                    self.assignment(&lits[0].clone(), &value, persistent, &cx);
                }
            }
        }
        if (lower.contains("__eventfilter") || lower.contains("commandlineeventconsumer") || lower.contains("activescripteventconsumer") || lower.contains("__filtertoconsumerbinding"))
            && !self.hits.iter().any(|h| h.rule == "wmi_subscription") {
                self.push(Cat::Persistence, "wmi_subscription", "creates a WMI event subscription that runs a program".to_owned(), &cx, None);
            }
        if (lower.contains("mimikatz") || lower.contains("sekurlsa") || lower.contains("lsadump::") || lower.contains("out-minidump")) && !self.hits.iter().any(|h| h.rule == "credential_dump") {
            self.push(Cat::Credentials, "credential_dump", "dumps stored credentials".to_owned(), &cx, None);
        }
        if (lower.contains("loginhook") || lower.contains("logouthook")) && lower.contains("defaults") {
            self.push(Cat::Persistence, "login_item", "sets a log-in hook (a program run at log-in)".to_owned(), &cx, None);
        }
    }
}

#[derive(Clone, Copy)]
enum CodeRun {
    Shell(Dialect),
    Lang(Lang),
}

/// What the commands inside a word or script do.
#[derive(Clone, Debug, Default)]
struct Probe {
    net: Option<Option<String>>,
    decoder: bool,
    string_built: bool,
    /// Runs something whose output is data from this machine.
    reads: bool,
}

impl Probe {
    fn merge(self, o: Probe) -> Probe {
        Probe { net: self.net.or(o.net), decoder: self.decoder || o.decoder, string_built: self.string_built || o.string_built, reads: self.reads || o.reads }
    }
}

/// Words joined into one (the way `eval`, `cmd /c` and `powershell -Command` join them).
fn join_words(words: &[Word]) -> Word {
    let text = words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    let raw = words.iter().map(|w| w.raw.as_str()).collect::<Vec<_>>().join(" ");
    Word {
        opaque: words.iter().any(|w| w.opaque),
        obfuscated: words.iter().any(|w| w.obfuscated),
        quoted: words.iter().any(|w| w.quoted),
        subs: words.iter().flat_map(|w| w.subs.iter().cloned()).collect(),
        text,
        raw,
    }
}

/// [`join_words`] for a command line another shell reads again: a quoted word that holds spaces
/// or operators keeps its quotes.
fn join_requoted(words: &[Word]) -> Word {
    let mut w = join_words(words);
    w.text = words
        .iter()
        .map(|w| if w.quoted && !w.text.contains('"') && w.text.contains([' ', '\t', '|', '&', '<', '>', '^', ';']) { format!("\"{}\"", w.text) } else { w.text.clone() })
        .collect::<Vec<_>>()
        .join(" ");
    w
}

/// How many variables a word expands (`c$c$l` 2, `%x%%y%` 2, `$HOME/bin/x` 1).
fn var_refs(raw: &str, d: Dialect) -> usize {
    let b = raw.as_bytes();
    match d {
        Dialect::Cmd => raw.split('%').count().saturating_sub(1) / 2,
        _ => (0..b.len()).filter(|&i| b[i] == b'$' && b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_' || *c == b'{')).count(),
    }
}

/// Logs and shell history: wiping them hides what happened.
fn is_log_path(p: &str) -> bool {
    let n = p.rsplit('/').next().unwrap_or("");
    p.starts_with("/var/log/") || n.ends_with("_history") || n == ".history" || n == "consolehost_history.txt" || p.contains("/winevt/logs") || p.ends_with("/wtmp") || p.ends_with("/btmp") || p.ends_with("/lastlog") || p.ends_with("/utmp")
}

/// A URL that names a program or script (what running it would run), not a web page.
fn runs_as_program(url_lower: &str) -> bool {
    let rest = url_lower.split(['?', '#']).next().unwrap_or(url_lower);
    let rest = rest.split_once("://").map_or(rest, |(_, r)| r);
    let Some((_, path)) = rest.split_once('/') else { return false };
    [".exe", ".msi", ".msix", ".appx", ".ps1", ".psm1", ".bat", ".cmd", ".vbs", ".vbe", ".js", ".jse", ".wsf", ".hta", ".scr", ".sh", ".py", ".pl", ".rb", ".jar", ".dll", ".pkg", ".dmg", ".deb", ".rpm", ".appimage", ".lnk", ".com", ".cpl"]
        .iter()
        .any(|e| path.ends_with(e))
}

/// The file name a URL saves as (`curl -O`, `wget`).
fn url_basename(u: &str) -> String {
    let path = u.split(['?', '#']).next().unwrap_or(u);
    let path = path.split_once("://").map_or(path, |(_, rest)| rest);
    let name = path.rsplit('/').next().unwrap_or("");
    if name.is_empty() || !path.contains('/') { "index.html".to_owned() } else { name.to_owned() }
}

/// A package name as a package manager takes it (not a path, a flag or a URL to a local file).
fn is_package_name(t: &str) -> bool {
    !t.is_empty()
        && !t.contains(OPAQUE)
        && !t.starts_with('-')
        && !t.starts_with('.')
        && !t.starts_with('/')
        && !t.starts_with('~')
        && !t.starts_with("file:")
        && !t.starts_with("link:")
        && !t.starts_with("workspace:")
        && !t.contains('\\')
        && !(t.len() >= 2 && t.as_bytes()[1] == b':' && t.as_bytes()[0].is_ascii_alphabetic())
        && !t.ends_with(".tgz")
        && !t.ends_with(".tar.gz")
        && !t.ends_with(".whl") || t.contains("://")
}

/// The string literals in `code` (single and double quotes; backslash escapes).
fn string_literals(code: &str) -> Vec<String> {
    literals(code, true)
}

/// The string literals in PowerShell text (no backslash escapes: `C:\x` is a path).
fn ps_literals(code: &str) -> Vec<String> {
    literals(code, false)
}

fn literals(code: &str, escapes: bool) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let q = chars[i];
        if q == '"' || q == '\'' {
            let mut s = String::new();
            i += 1;
            while i < chars.len() && chars[i] != q {
                if escapes && chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        c => s.push(c),
                    }
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            out.push(s);
        }
        i += 1;
    }
    out
}

/// The command line in the first argument of a call: one string literal, or a list of them
/// joined with spaces.
fn first_string_args(after: &str, backtick: bool) -> Option<String> {
    if backtick {
        let end = after.find('`')?;
        return Some(after[..end].to_owned());
    }
    let trimmed = after.trim_start();
    let t = trimmed.trim_start_matches(['(', ' ']);
    if t.starts_with('[') {
        let end = t.find(']').unwrap_or(t.len());
        let parts = string_literals(&t[..end]);
        return (!parts.is_empty()).then(|| parts.join(" "));
    }
    if t.starts_with(['"', '\'']) {
        return string_literals(t).into_iter().next();
    }
    None
}

/// `%APPDATA%\x`, `$env:APPDATA\x`, `$HOME/x` in a literal from code.
fn expand_env_text(t: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut s = t.to_owned();
    for name in parse::LOCATION_VARS {
        if let Some(v) = lookup(name) {
            for pat in [format!("%{name}%"), format!("$env:{name}"), format!("${name}"), format!("${{{name}}}")] {
                let lower = s.to_lowercase();
                if let Some(i) = lower.find(&pat.to_lowercase()) {
                    s.replace_range(i..i + pat.len(), &v);
                }
            }
        }
    }
    s
}

/// What a registry key (and value name) does: category, rule, description.
fn registry_rule(key: &str, name: &str) -> Option<(Cat, &'static str, &'static str)> {
    let k = key
        .to_lowercase()
        .replace('/', "\\")
        .replace("registry::", "")
        .replace("hkey_current_user", "hkcu")
        .replace("hkey_local_machine", "hklm")
        .replace("hkcu:", "hkcu")
        .replace("hklm:", "hklm")
        .replace("\\wow6432node", "");
    let n = name.to_lowercase();
    let has = |s: &str| k.contains(s);
    if has("\\currentversion\\run") || has("\\policies\\explorer\\run") || has("\\terminal server\\install") && has("\\run") {
        return Some((Cat::Persistence, "registry_autorun", "which runs programs at log-in"));
    }
    if has("\\currentversion\\winlogon") {
        return Some((Cat::Persistence, "registry_autorun", "which runs programs at log-in"));
    }
    if has("\\image file execution options") || has("\\silentprocessexit") {
        return Some((Cat::Persistence, "registry_autorun", "which runs a program in place of another"));
    }
    if has("\\command processor") || has("\\currentversion\\windows") && (n == "appinit_dlls" || n == "load" || n == "run") || n == "appinit_dlls" {
        return Some((Cat::Persistence, "registry_autorun", "which runs code in every program of its kind"));
    }
    if has("\\explorer\\shell folders") || has("\\explorer\\user shell folders") || has("\\active setup\\installed components") || has("\\shell\\open\\command") || has("\\inprocserver32") || has("\\control panel\\desktop") && n.contains("scrnsave") || k.ends_with("\\environment") && n == "userinitmprlogonscript" || has("\\currentcontrolset\\services\\") || has("\\session manager") && (n == "bootexecute" || n.is_empty()) || has("\\print\\monitors") || has("\\netsh") || has("\\lsa\\") && (n.contains("packages") || n.is_empty()) && false {
        return Some((Cat::Persistence, "registry_autorun", "which makes Windows run a program on its own"));
    }
    if has("\\windows defender") {
        return Some((Cat::Weakening, "defender", "Microsoft Defender's settings"));
    }
    if has("\\policies\\system") && (n.is_empty() || matches!(n.as_str(), "enablelua" | "consentpromptbehavioradmin" | "localaccounttokenfilterpolicy" | "promptonsecuredesktop" | "filteradministratortoken")) {
        return Some((Cat::Weakening, "uac", "the User Account Control settings"));
    }
    if has("\\internet settings") && (n.is_empty() || n.contains("proxy") || n == "autoconfigurl") {
        return Some((Cat::Weakening, "proxy", "the system proxy"));
    }
    if has("\\terminal server") && (n.is_empty() || n == "fdenytsconnections" || n == "userauthentication") {
        return Some((Cat::Weakening, "remote_access", "remote desktop access"));
    }
    if has("\\control\\lsa") || has("\\securityproviders\\wdigest") {
        return Some((Cat::Weakening, "lsa", "how Windows protects credentials"));
    }
    if has("firewallpolicy") || has("\\windowsfirewall") {
        return Some((Cat::Weakening, "firewall", "the firewall"));
    }
    if has("\\policies\\attachments") {
        return Some((Cat::Weakening, "motw", "the downloaded-from-internet marks"));
    }
    if has("\\powershell") && (n.is_empty() || n == "executionpolicy" || n.contains("logging")) || has("\\scriptblocklogging") || has("\\eventlog") {
        return Some((Cat::Weakening, "execution_policy", "PowerShell's policy or logging"));
    }
    None
}
