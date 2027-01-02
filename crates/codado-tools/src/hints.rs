//! A word now and then for a model that reads, searches or lists files through the shell although
//! codado has a tool for it: one short line that names the tool, after the result of a command that
//! did nothing else. Never a refusal. A command that pipes, writes, loops, computes its arguments or
//! runs any other program needs the shell and gets none, and a session gets at most [`MOST`].
//!
//! The line goes into the output's metadata (`hint`), not into its text: the model reads it (the daemon
//! puts it after the result), and the person's view of the command stays what the command printed.

use crate::safety::parse::{self, Command, Env, Redirect, Word};
use crate::safety::Dialect;
use codado_core::SessionId;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// Where the hint is in a shell result's metadata.
pub const KEY: &str = "hint";

/// Hints a session gets, at most.
const MOST: u32 = 4;
/// Such commands between two hints: a model that heard it and goes on is told again, not every time.
const EVERY: u32 = 5;
/// Longer commands are scripts.
const MAX_COMMAND: usize = 2_000;

const READ: &str = "[tip: the read tool shows a file with line numbers, and several in one response, without the shell]";
const GREP: &str = "[tip: the grep tool searches files without the shell and skips ignored ones; symbol: true finds where a name is defined]";
const GLOB: &str = "[tip: the glob tool finds files by name without the shell, newest first]";
const LIST: &str = "[tip: the list tool shows a folder as a tree without the shell and leaves out ignored folders]";

/// Per session: commands a tool does better so far.
static SEEN: LazyLock<Mutex<HashMap<SessionId, u32>>> = LazyLock::new(Mutex::default);

/// The session is gone.
pub fn forget_session(session: &SessionId) {
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).remove(session);
}

/// The hint for a command this session just ran, when it is time for one.
pub(crate) fn after(session: &SessionId, command: &str, dialect: Dialect) -> Option<&'static str> {
    let hint = better(command, dialect)?;
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let n = seen.entry(session.clone()).or_default();
    *n = n.saturating_add(1);
    ((*n - 1).is_multiple_of(EVERY) && (*n - 1) / EVERY < MOST).then_some(hint)
}

/// The tool that does all of `command` (the first one, when several do).
fn better(command: &str, dialect: Dialect) -> Option<&'static str> {
    const KEYWORDS: &[&str] = &["if", "for", "foreach", "foreach-object", "while", "until", "case", "do", "then", "function", "switch", "try"];
    if command.len() > MAX_COMMAND {
        return None;
    }
    let mut words = command.split(|c: char| c.is_whitespace() || matches!(c, ';' | '(' | '{'));
    if words.any(|w| KEYWORDS.iter().any(|k| w.eq_ignore_ascii_case(k))) {
        return None;
    }
    let script = parse::parse(command, dialect, &Env { lookup: &|_| None, home: None });
    let mut found = None;
    for p in &script.pipelines {
        let [c] = p.cmds.as_slice() else { return None };
        match look(c, dialect)? {
            Does::Nothing => {}
            Does::Better(hint) => found = found.or(Some(hint)),
        }
    }
    found
}

enum Does {
    /// Moves or prints a label: says nothing about the rest.
    Nothing,
    Better(&'static str),
}

/// What one command does, or `None` when it needs the shell.
fn look(c: &Command, dialect: Dialect) -> Option<Does> {
    if c.group.is_some() || !c.assigns.is_empty() || !c.header.is_empty() || c.call_op.is_some() || !c.redirects.iter().all(only_hides_errors) {
        return None;
    }
    let words: Vec<&str> = c.words.iter().map(|w: &Word| if w.subs.is_empty() { w.lit() } else { None }).collect::<Option<_>>()?;
    let (name, args) = words.split_first()?;
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let windows = dialect != Dialect::Posix;
    let is_flag = |a: &&&str| a.len() > 1 && (a.starts_with('-') || (windows && a.starts_with('/')));
    let flags: Vec<String> = args.iter().filter(is_flag).map(|a| a.to_ascii_lowercase()).collect();
    let files = args.len() - flags.len();
    let has = |names: &[&str]| flags.iter().any(|f| names.iter().any(|n| f == n || f.split([':', '=']).next() == Some(*n)));
    // Letters of a POSIX short flag group (`-rn`).
    let letter = |l: char| args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains(l));
    let better = |hint| Some(Does::Better(hint));
    match (name, dialect) {
        ("cd" | "pwd" | "echo" | "set-location" | "write-output" | "write-host" | "true", _) => Some(Does::Nothing),
        ("cat", Dialect::Posix) if files > 0 && flags.iter().all(|f| f == "-n") => better(READ),
        ("head", Dialect::Posix) if files > 0 && !letter('c') => better(READ),
        // `sed -n '10,40p' file`
        ("sed", Dialect::Posix) if flags == ["-n"] && args.len() >= 3 && is_line_range(args[1]) => better(READ),
        ("grep" | "egrep" | "fgrep" | "rg", Dialect::Posix) if files > 1 || (files == 1 && (name == "rg" || letter('r') || letter('R'))) => {
            let special = letter('q') || letter('o') || letter('v') || letter('L') || letter('f') || letter('z');
            let long = has(&["--quiet", "--only-matching", "--invert-match", "--files-without-match", "--files", "--replace", "--file", "--json", "--hidden", "--no-ignore", "--unrestricted", "-."]) || (name == "rg" && letter('u'));
            let long = long || flags.iter().any(|f| f.starts_with("--no-ignore"));
            if special || long { None } else { better(GREP) }
        }
        ("find", Dialect::Posix) => {
            const PLAIN: &[&str] = &["-name", "-iname", "-path", "-ipath", "-type", "-maxdepth", "-mindepth", "-not", "-o", "-or", "-a", "-and", "-print"];
            (has(&["-name", "-iname", "-path", "-ipath"]) && flags.iter().all(|f| PLAIN.contains(&f.as_str()))).then_some(Does::Better(GLOB))
        }
        ("ls", Dialect::Posix) if letter('R') && !letter('l') => better(LIST),
        ("tree", _) => better(LIST),
        ("get-content" | "gc" | "cat" | "type", Dialect::PowerShell) if files > 0 && !has(&["-tail", "-last", "-wait", "-raw", "-encoding", "-asbytestream"]) => better(READ),
        ("type", Dialect::Cmd) if files > 0 => better(READ),
        ("select-string" | "sls", Dialect::PowerShell) if !has(&["-notmatch", "-quiet", "-allmatches", "-inputobject"]) => better(GREP),
        ("findstr", _) if files > 1 && !args.iter().any(|a| ["/v", "/g", "/f", "-v", "-g", "-f"].iter().any(|n| a.to_ascii_lowercase().starts_with(n))) => better(GREP),
        ("get-childitem" | "gci" | "ls" | "dir", Dialect::PowerShell) if has(&["-recurse", "-r"]) => {
            const PLAIN: &[&str] = &["-recurse", "-r", "-path", "-filter", "-include", "-exclude", "-file", "-directory", "-name", "-depth", "-force", "-erroraction"];
            if !flags.iter().all(|f| PLAIN.contains(&f.as_str())) {
                return None;
            }
            better(if has(&["-filter", "-include"]) { GLOB } else { LIST })
        }
        ("dir", Dialect::Cmd) if has(&["/s"]) => better(if args.iter().any(|a| a.contains('*')) { GLOB } else { LIST }),
        _ => None,
    }
}

/// `10,40p`, `12p`
fn is_line_range(text: &str) -> bool {
    text.strip_suffix('p').is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '$')))
}

/// `2>/dev/null`, `2>&1`, `2>$null`, `2>nul`
fn only_hides_errors(r: &Redirect) -> bool {
    r.fd == Some(2) && r.op.starts_with('>') && matches!(r.target.raw.to_ascii_lowercase().as_str(), "/dev/null" | "&1" | "1" | "$null" | "nul")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(dialect: Dialect, cases: &[(&str, Option<&str>)]) {
        for (command, want) in cases {
            assert_eq!(better(command, dialect), *want, "{command}");
        }
    }

    #[test]
    fn commands_a_tool_does_better() {
        check(
            Dialect::Posix,
            &[
                ("cat src/main.rs", Some(READ)),
                ("cd /c/proj && cat a.txt 2>/dev/null; echo ---; cat b.txt", Some(READ)),
                ("head -50 README.md", Some(READ)),
                ("sed -n '10,40p' src/lib.rs", Some(READ)),
                ("grep -rn \"fn main\" src 2>&1", Some(GREP)),
                ("grep -n TODO a.rs b.rs", Some(GREP)),
                ("rg parse_args", Some(GREP)),
                ("/usr/bin/grep -r --include='*.rs' parse .", Some(GREP)),
                ("findstr /s /n main *.rs", Some(GREP)),
                ("find . -name '*.ts' -type f", Some(GLOB)),
                ("find src -maxdepth 2 -not -path '*/node_modules/*' -iname 'read*'", Some(GLOB)),
                ("ls -R src", Some(LIST)),
                ("tree src", Some(LIST)),
            ],
        );
        check(
            Dialect::PowerShell,
            &[
                ("Get-Content src\\main.rs", Some(READ)),
                ("gc a.txt -TotalCount 20", Some(READ)),
                ("Set-Location C:\\proj; type a.txt", Some(READ)),
                ("Select-String -Path src\\*.rs -Pattern main", Some(GREP)),
                ("findstr /s /n main *.rs", Some(GREP)),
                ("Get-ChildItem -Recurse -Filter *.rs", Some(GLOB)),
                ("gci src -Recurse -ErrorAction SilentlyContinue", Some(LIST)),
            ],
        );
        check(Dialect::Cmd, &[("type a.txt", Some(READ)), ("findstr /s main *.rs", Some(GREP)), ("dir /s /b *.rs", Some(GLOB)), ("dir /s src", Some(LIST))]);
    }

    #[test]
    fn what_needs_the_shell_gets_no_hint() {
        check(
            Dialect::Posix,
            &[
                ("cat a.txt | wc -l", None),
                ("grep -rn x src | head -20", None),
                ("rg --hidden token", None),
                ("rg --no-ignore-vcs token", None),
                ("rg -uu token", None),
                ("findstr /v /s main *.rs", None),
                ("cat a.txt > b.txt", None),
                ("cat <<'EOF' > b.txt\nhello\nEOF", None),
                ("cat <<'EOF'\nhello\nEOF", None),
                ("cat \"$FILE\"", None),
                ("cat $(git ls-files)", None),
                ("for f in *.rs; do cat $f; done", None),
                ("if grep -r x src; then echo yes; fi", None),
                ("grep -q x a.txt b.txt && echo yes", None),
                ("cat a.txt && cargo test", None),
                ("cargo build && cat target/out.txt", None),
                ("tail -f log.txt", None),
                ("tail -50 log.txt", None),
                ("find . -name '*.tmp' -delete", None),
                ("find . -name '*.rs' -exec wc -l {} +", None),
                ("find . -mtime -1", None),
                ("sed -i 's/a/b/' a.txt", None),
                ("ls", None),
                ("ls -la src", None),
                ("ls -lR src", None),
                ("grep x", None),
                ("cat", None),
                ("echo hello", None),
                ("ssh box 'cat /etc/hosts'", None),
                ("git grep -n x", None),
                ("X=1 cat a.txt", None),
                ("", None),
            ],
        );
        check(
            Dialect::PowerShell,
            &[
                ("Get-Content a.txt | Measure-Object -Line", None),
                ("Get-Content log.txt -Tail 50 -Wait", None),
                ("(Get-Content a.txt).Length", None),
                ("$t = Get-Content a.txt", None),
                ("Get-ChildItem", None),
                ("Get-ChildItem -Recurse -Filter *.tmp | Remove-Item", None),
                ("Get-Content $path", None),
            ],
        );
    }

    #[test]
    fn a_session_hears_it_now_and_then_and_then_no_more() {
        let (a, b) = (SessionId::new(), SessionId::new());
        let given: Vec<usize> = (0..60).filter(|_| after(&a, "cat a.txt", Dialect::Posix).is_some()).collect();
        assert_eq!(given, [0, 5, 10, 15]);
        assert!(after(&b, "cargo test", Dialect::Posix).is_none() && after(&b, "cat a.txt", Dialect::Posix).is_some(), "each session counts for itself, other commands do not");
        forget_session(&a);
        assert!(after(&a, "ls -R", Dialect::Posix).is_some());
        forget_session(&a);
        forget_session(&b);
    }
}
