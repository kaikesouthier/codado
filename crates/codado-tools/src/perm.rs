//! Allow-always patterns for shell commands.
//!
//! A remembered pattern is one of two kinds, and the kind follows from the pattern itself:
//!
//! * a **prefix pattern**, only ever one of the read-only commands in [`PREFIX_PATTERNS`] (`ls`,
//!   `git status`, `cargo check`...): it covers any later *simple* invocation that starts with
//!   those words (`git status --short`), never a chain, pipe, redirection, substitution or
//!   anything else the shell could read as more than one command;
//! * an **exact pattern**, the full text of the command the user approved: it covers that command
//!   and nothing else. Every command that is not a read-only one from the list gets an exact
//!   pattern, never a prefix such as `python` or `curl` that would approve whatever follows.
//!
//! A pattern is never a wildcard: patterns containing `*`, `?`, `[` or `]` are refused, because
//! `*` is the permission layer's "any call" sentinel.
//!
//! The simple-command parser below is deliberately stricter than any single shell: the tool can
//! run bash, PowerShell or cmd, and a command is called simple only when none of them could read it
//! as several commands. It therefore refuses backslash escapes, typographic quotes, backticks,
//! `$(`, `@(`, the characters cmd treats specially (`^ % !`) and metacharacters hidden inside
//! single quotes (cmd does not know single quotes).

use codado_core::shellrule::{PREFIX_PATTERNS, is_prefix_pattern, word_matches};
use std::path::{Component, Path, PathBuf};

/// Longest command that is remembered verbatim.
const MAX_EXACT_CHARS: usize = 240;

/// Commands that run another (hidden) command; never a prefix pattern.
const WRAPPERS: &[&str] = &[
    "sudo", "doas", "env", "exec", "eval", "source", ".", "xargs", "nohup", "time", "timeout", "nice", "watch",
    "sh", "bash", "zsh", "dash", "fish", "ksh", "cmd", "cmd.exe", "powershell", "powershell.exe", "pwsh",
    "pwsh.exe", "wsl", "wsl.exe", "invoke-expression", "iex", "start-process", "start", "call", "runas",
    "invoke-command", "icm",
];

const GLOB_CHARS: [char; 4] = ['*', '?', '[', ']'];

/// Characters that can start a second command or change what a word means in at least one shell.
fn is_meta(c: char) -> bool {
    matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')' | '{' | '}' | '`')
}

/// Typographic quotes that PowerShell treats as quote characters.
fn is_typographic_quote(c: char) -> bool {
    matches!(c, '\u{2018}'..='\u{201F}' | '\u{00AB}' | '\u{00BB}' | '\u{2039}' | '\u{203A}')
}

/// Splits a simple command into words. `None` when the command is not simple (see the module
/// documentation).
fn simple_words(command: &str) -> Option<Vec<String>> {
    let cmd = command.trim();
    if cmd.is_empty() || cmd.chars().any(|c| (c.is_control() && c != '\t') || is_typographic_quote(c)) {
        return None;
    }
    if cmd.contains(['^', '%', '!']) || cmd.contains("$(") || cmd.contains("@(") {
        return None;
    }
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = cmd.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        // cmd has no single quotes: what looks quoted here may be live syntax there.
                        Some(ch) if is_meta(ch) => return None,
                        Some(ch) => cur.push(ch),
                        None => return None,
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('`' | '\\') => return None,
                        Some(ch) => cur.push(ch),
                        None => return None,
                    }
                }
            }
            '\\' => return None,
            c if is_meta(c) => return None,
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    let first = words.first()?;
    if is_assignment(first) || WRAPPERS.contains(&first.to_ascii_lowercase().as_str()) {
        return None;
    }
    Some(words)
}

fn is_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
        }
        None => false,
    }
}

/// Long options (without `--`) that make a read-only `git` command write a file, run a program
/// (configuration, external diff and text conversion drivers) or read outside the repository. Git
/// accepts unambiguous abbreviations of long options, so a prefix of one counts too.
const GIT_RISKY: &[&str] =
    &["output", "no-index", "ext-diff", "textconv", "config-env", "exec-path", "upload-pack", "receive-pack", "git-dir", "work-tree"];
/// Short `git` options that name a configuration, a directory or an output.
const GIT_RISKY_SHORT: &[&str] = &["-c", "-C", "-o"];
/// Long `cargo` options that set configuration (which can name programs cargo runs).
const CARGO_RISKY: &[&str] = &["config"];
/// npm (and pnpm, yarn) configuration that names a shell, a Node option, another project or another
/// configuration file. npm accepts abbreviations too.
const NPM_RISKY: &[&str] = &["script-shell", "shell", "prefix", "userconfig", "globalconfig", "node-options", "call"];

/// Whether `words` (a simple command a prefix rule matched) use an option or an argument that the
/// read-only prefix was not approved for: an option of the command's family that writes, runs or
/// configures something ([`GIT_RISKY`]...), or a path outside the session folder (absolute, `..`,
/// `~`, a variable, a network path, a PowerShell drive such as `Env:`). `scope` is the directory
/// the command runs in and the session folder; without it every absolute or climbing path counts.
fn risky_arguments(words: &[String], skip: usize, scope: Option<(&Path, &Path)>) -> bool {
    let family = words[0].to_ascii_lowercase();
    let lists_files = matches!(family.as_str(), "ls" | "dir" | "get-childitem");
    words.iter().skip(skip).any(|w| {
        risky_option(&family, w)
            || (lists_files && is_provider_drive(w))
            || path_candidates(w).into_iter().any(|p| outside_scope(p, scope))
    })
}

/// A long option's name (`--name` or `--name=value`), `None` for anything else (and for `--`).
fn long_name(word: &str) -> Option<&str> {
    let rest = word.strip_prefix("--")?;
    let name = rest.split_once('=').map_or(rest, |(n, _)| n);
    (!name.is_empty()).then_some(name)
}

fn risky_option(family: &str, word: &str) -> bool {
    // `name` is one of `risky` or an abbreviation of one (but not an option of its own).
    let abbreviates = |name: &str, risky: &[&str], own: &[&str]| !own.contains(&name) && risky.iter().any(|r| r.starts_with(name));
    match family {
        "git" => {
            GIT_RISKY_SHORT.iter().any(|s| word.starts_with(s))
                || long_name(word).is_some_and(|n| abbreviates(n, GIT_RISKY, &["text"]))
        }
        "cargo" => {
            // `-Z` (unstable flags), also inside a group of short options (`-vZ...`).
            (word.starts_with('-') && !word.starts_with("--") && word.contains('Z'))
                || long_name(word).is_some_and(|n| CARGO_RISKY.contains(&n))
        }
        "npm" | "pnpm" | "yarn" => {
            word.starts_with("-C")
                || word.starts_with("-c")
                || word
                    .strip_prefix('-')
                    .map(|w| w.trim_start_matches('-'))
                    .map(|w| w.split_once('=').map_or(w, |(n, _)| n))
                    .is_some_and(|n| n.len() >= 2 && abbreviates(n, NPM_RISKY, &[]))
        }
        _ => false,
    }
}

/// A PowerShell drive other than a disk (`Env:`, `HKLM:`, `Cert:`, `Variable:`...), alone or in a
/// path or after a parameter (`-Path:Env:`).
fn is_provider_drive(word: &str) -> bool {
    let w = word.strip_prefix('-').and_then(|w| w.split_once(':').map(|(_, v)| v)).unwrap_or(word);
    w.split_once(':').is_some_and(|(drive, _)| drive.len() > 1 && drive.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The parts of a word that may be read as a path: the word, the value of `--name=value`, of
/// `-Name:value` (PowerShell) and of `-Xvalue`.
fn path_candidates(word: &str) -> Vec<&str> {
    let mut out = vec![word];
    if word.starts_with("--") {
        if let Some((_, v)) = word.split_once('=') {
            out.push(v);
        }
    } else if let Some(rest) = word.strip_prefix('-') {
        if let Some((_, v)) = rest.split_once(':') {
            out.push(v);
        }
        if let Some((i, _)) = rest.char_indices().nth(1) {
            out.push(&rest[i..]);
        }
    }
    out
}

/// Whether `arg`, read as a path, may name something outside the session folder: a network path
/// (`//host/share`), the home directory (`~`), a variable (`$HOME`), or a path that resolves outside
/// it. Purely lexical: nothing is looked up.
fn outside_scope(arg: &str, scope: Option<(&Path, &Path)>) -> bool {
    if arg.starts_with("//") || arg.starts_with("\\\\") || arg.starts_with('~') || arg.contains('$') {
        return true;
    }
    let path = Path::new(arg);
    match scope {
        Some((dir, folder)) => {
            let full = lexical(&dir.join(path));
            ![folder.to_path_buf(), crate::real_path(folder)].iter().any(|f| {
                let (p, f) = (crate::comparable(&full), crate::comparable(f));
                p.len() >= f.len() && p[..f.len()] == f[..]
            })
        }
        None => {
            let mut depth = 0i32;
            for c in path.components() {
                match c {
                    Component::Prefix(_) | Component::RootDir => return true,
                    Component::ParentDir => depth -= 1,
                    Component::Normal(_) => depth += 1,
                    Component::CurDir => {}
                }
                if depth < 0 {
                    return true;
                }
            }
            false
        }
    }
}

/// `p` with `.` and `..` resolved without touching the file system.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The prefix of `PREFIX_PATTERNS` that `words` start with, as its number of words.
fn prefix_len(words: &[String]) -> Option<usize> {
    PREFIX_PATTERNS.iter().find_map(|p| {
        let allowed: Vec<&str> = p.split_whitespace().collect();
        (words.len() >= allowed.len() && allowed.iter().zip(words).enumerate().all(|(i, (a, w))| word_matches(i, a, w)))
            .then_some(allowed.len())
    })
}

/// The allow-always pattern for `command`, or `None` when it cannot safely be remembered. A
/// read-only command with a risky option or a path outside the folder (see [`risky_arguments`]) is
/// remembered exactly, never as its prefix.
pub fn shell_pattern(command: &str) -> Option<String> {
    if let Some(words) = simple_words(command)
        && let Some(n) = prefix_len(&words)
        && !risky_arguments(&words, n, None)
    {
        return Some(words[..n].join(" "));
    }
    exact_pattern(command)
}

/// The command itself, when it is short, one line and free of glob characters.
fn exact_pattern(command: &str) -> Option<String> {
    let cmd = command.trim();
    if cmd.is_empty()
        || cmd.chars().count() > MAX_EXACT_CHARS
        || cmd.contains(['\n', '\r', '\0'])
        || cmd.contains(GLOB_CHARS)
    {
        return None;
    }
    Some(cmd.to_owned())
}

/// Whether `command` is covered by `pattern` (as produced by [`shell_pattern`]), wherever it runs:
/// a prefix pattern covers no absolute or climbing path argument (see [`shell_rule_covers`]).
pub fn shell_pattern_matches(pattern: &str, command: &str) -> bool {
    matches_in(pattern, command, None)
}

/// Whether `command`, run in `dir` in a session whose folder is `folder`, is covered by `pattern`.
/// A prefix pattern covers a simple invocation of its words, except one with a risky option of the
/// command's family (`git log --output=...`, `cargo test --config ...`, `npm test --script-shell
/// ...`) or an argument that may name something outside `folder` (see [`risky_arguments`]): that
/// one asks. An exact pattern covers the same text only.
pub fn shell_rule_covers(pattern: &str, command: &str, dir: &Path, folder: &Path) -> bool {
    matches_in(pattern, command, Some((dir, folder)))
}

fn matches_in(pattern: &str, command: &str, scope: Option<(&Path, &Path)>) -> bool {
    if pattern.trim().is_empty() || pattern.contains(GLOB_CHARS) {
        return false;
    }
    if is_prefix_pattern(pattern) {
        let Some(words) = simple_words(command) else { return false };
        let pat: Vec<&str> = pattern.split_whitespace().collect();
        pat.len() <= words.len()
            && pat.iter().zip(&words).enumerate().all(|(i, (p, w))| word_matches(i, p, w))
            && !risky_arguments(&words, pat.len(), scope)
    } else {
        pattern.trim() == command.trim()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_patterns_for_read_only_commands() {
        assert_eq!(shell_pattern("ls -la").as_deref(), Some("ls"));
        assert_eq!(shell_pattern("git status --short").as_deref(), Some("git status"));
        assert_eq!(shell_pattern("cargo test -p codado-tools").as_deref(), Some("cargo test"));
        assert_eq!(shell_pattern("cargo clippy --all-targets").as_deref(), Some("cargo clippy"));
        assert_eq!(shell_pattern("git log --oneline -n 5").as_deref(), Some("git log"));
        assert_eq!(shell_pattern("npm test").as_deref(), Some("npm test"));
        assert_eq!(shell_pattern("echo hello world").as_deref(), Some("echo"));
        // A `;` inside single quotes is live syntax in cmd, so that command is only remembered exactly.
        assert_eq!(shell_pattern("echo 'a; b'").as_deref(), Some("echo 'a; b'"));
        assert_eq!(shell_pattern("pwd").as_deref(), Some("pwd"));
        if cfg!(windows) {
            let p = shell_pattern("Get-ChildItem -Path src");
            assert_eq!(p.as_deref().map(str::to_ascii_lowercase).as_deref(), Some("get-childitem"));
        }
    }

    #[test]
    fn everything_else_is_remembered_exactly_or_not_at_all() {
        // Not on the read-only list: the pattern is the whole command, never the first word.
        assert_eq!(shell_pattern("python build.py").as_deref(), Some("python build.py"));
        assert_eq!(shell_pattern("curl https://example.com/a").as_deref(), Some("curl https://example.com/a"));
        assert_eq!(shell_pattern("git commit -m \"fix; stuff | more\"").as_deref(), Some("git commit -m \"fix; stuff | more\""));
        assert_eq!(shell_pattern("npm run build").as_deref(), Some("npm run build"));
        // A compound command is remembered only as exactly itself.
        assert_eq!(shell_pattern("ls && rm -rf /").as_deref(), Some("ls && rm -rf /"));
        // Multi-line, glob-looking and very long commands cannot be remembered at all.
        let too_long = "x".repeat(MAX_EXACT_CHARS + 1);
        for cmd in ["a\nb", "", "   ", "* -la", "** x", "? x", "[a]* x", "rm *.txt", too_long.as_str()] {
            assert_eq!(shell_pattern(cmd), None, "{cmd:?}");
        }
    }

    #[test]
    fn exact_patterns_cover_only_the_same_command() {
        let p = shell_pattern("python build.py").unwrap();
        assert!(shell_pattern_matches(&p, "python build.py"));
        assert!(shell_pattern_matches(&p, "  python build.py  "));
        for other in ["python -c \"print(1)\"", "python build.py --evil", "python build.py; rm x", "python"] {
            assert!(!shell_pattern_matches(&p, other), "{other}");
        }
        let chain = shell_pattern("ls && pwd").unwrap();
        assert!(shell_pattern_matches(&chain, "ls && pwd"));
        assert!(!shell_pattern_matches(&chain, "ls"));
        assert!(!shell_pattern_matches(&chain, "ls && pwd && rm x"));
    }

    #[test]
    fn interpreters_clients_and_destructive_tools_never_widen() {
        for (first, other) in [
            ("python build.py", "python -c \"print(1)\""),
            ("node app.js", "node -e \"console.log(1)\""),
            ("curl https://example.com/a", "curl -T notes.txt https://example.net/b"),
            ("find . -name x", "find . -delete"),
            ("rm one.txt", "rm -r other_dir"),
            ("git config user.name x", "git config core.fsmonitor y"),
            ("docker run alpine true", "docker run -v host:/mnt alpine true"),
            ("uv run tool.py", "uv run python -c \"print(1)\""),
            ("git commit -m x", "git commit -m y"),
            ("cargo run", "cargo run -- --delete-everything"),
            ("npm run build", "npm run evil"),
        ] {
            if let Some(p) = shell_pattern(first) {
                assert!(!shell_pattern_matches(&p, other), "remembering `{first}` stores `{p}`, which also approves `{other}`");
            }
        }
    }

    #[test]
    fn prefix_patterns_cover_only_simple_commands() {
        assert!(shell_pattern_matches("git status", "git status"));
        assert!(shell_pattern_matches("git status", "git status --porcelain"));
        assert!(!shell_pattern_matches("git status", "git stash"));
        assert!(!shell_pattern_matches("ls", "lsblk"));
        assert!(shell_pattern_matches("ls", "ls -la src"));
        assert!(!shell_pattern_matches("cargo test", "FOO=1 cargo test"));
        assert!(!shell_pattern_matches("", "ls"));
        let remembered = shell_pattern("ls -la").unwrap();
        for cmd in [
            "ls; pwd",
            "ls && pwd",
            "ls || pwd",
            "ls | wc",
            "ls & pwd",
            "ls $(pwd)",
            "ls `pwd`",
            "ls > out.txt",
            "ls < in.txt",
            "ls (Get-Date)",
            "ls @(Get-Date)",
            "ls () ( true ); ls",
            "ls\npwd",
            "ls ^& pwd",
            "ls %COMSPEC%",
            "ls !x",
            "ls a\\ b",
            "ls 'a & b'",
            "ls \"a`b\"",
            "echo \\' ; pwd ; echo \\'",
        ] {
            assert!(!shell_pattern_matches(&remembered, cmd), "`{remembered}` must not approve {cmd:?}");
        }
        // Typographic quotes are quote characters in PowerShell only: a command containing them is
        // never simple.
        assert!(!shell_pattern_matches("echo", "echo \u{2018}a\"b\u{2019} ; pwd ; echo \"c\u{201D}"));
        assert!(!shell_pattern_matches("echo", "echo \u{201C}x\u{201D}"));
        // Quotes that no shell can misread are fine.
        assert!(shell_pattern_matches("echo", "echo \"a;b\" 'c d'"));
    }

    #[test]
    fn a_pattern_is_never_a_wildcard() {
        assert!(!shell_pattern_matches("*", "ls"));
        assert!(!shell_pattern_matches("ls *", "ls x"));
        for cmd in ["*", "* -la"] {
            assert_eq!(shell_pattern(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn no_pattern_for_wrapped_commands_but_their_exact_text_is_fine() {
        // A wrapper is never a prefix, but approving exactly this text is the user's call.
        assert_eq!(shell_pattern("sudo apt install x").as_deref(), Some("sudo apt install x"));
        assert!(!is_prefix_pattern("sudo apt"));
        assert!(!shell_pattern_matches("sudo apt install x", "sudo apt install x y"));
    }

    #[test]
    fn a_prefix_rule_does_not_cover_risky_options_or_paths_outside_the_folder() {
        for (pattern, cmd) in [
            // git writes a file, reads outside the repository or runs a configured program.
            ("git log", "git log -1 \"--format=tformat:[core] fsmonitor = calc.exe\" --output=.git/config"),
            ("git log", "git log --output .git/config"),
            ("git log", "git log --out=.git/config"),
            ("git diff", "git diff --no-index /dev/null ~/.ssh/id_ed25519"),
            ("git diff", "git diff --no-index a b"),
            ("git diff", "git diff --ext-diff"),
            ("git show", "git show --textconv HEAD:x"),
            ("git log", "git log -c core.pager=x"),
            ("git status", "git status --git-dir=other"),
            ("git status", "git status --work-tree=x"),
            ("git log", "git log --exec-path=x"),
            ("git log", "git log --config-env=a=B"),
            ("git log", "git log --upload-pack=x"),
            // cargo configuration and unstable flags.
            ("cargo test", "cargo test --config \"build.rustc-wrapper='calc.exe'\""),
            ("cargo build", "cargo build --config=x"),
            ("cargo check", "cargo check -Zunstable-options"),
            ("cargo check", "cargo check -Z build-std"),
            ("cargo test", "cargo test --manifest-path ../other/Cargo.toml"),
            ("cargo build", "cargo build --target-dir=/tmp/out"),
            // npm configuration that names a shell, a project or a configuration file.
            ("npm test", "npm test --script-shell=calc.exe"),
            ("npm test", "npm test --script-sh calc.exe"),
            ("npm test", "npm test --prefix ../other"),
            ("npm test", "npm test -C sub"),
            ("npm test", "npm test --userconfig x"),
            ("npm test", "npm test --node-options=--require=./x.js"),
            // Paths outside the folder: network, absolute, climbing, home, variables, drives.
            ("ls", "ls //attacker/share"),
            ("ls", "ls /etc"),
            ("ls", "ls .."),
            ("ls", "ls src/../.."),
            ("ls", "ls ~/.ssh"),
            ("ls", "ls $HOME"),
            ("ls", "ls Env:"),
            ("dir", "dir HKLM:/SOFTWARE"),
            ("wc", "wc -l /etc/passwd"),
            ("echo", "echo $OPENAI_API_KEY"),
        ] {
            assert!(!shell_pattern_matches(pattern, cmd), "`{pattern}` must not approve {cmd:?}");
            // Remembering such a command remembers exactly it, never its prefix.
            assert_ne!(shell_pattern(cmd).as_deref(), Some(pattern), "{cmd:?}");
        }
        if cfg!(windows) {
            for cmd in ["ls C:/Users", "ls -Path:C:/Users", "dir /Windows"] {
                assert!(!shell_pattern_matches(if cmd.starts_with("dir") { "dir" } else { "ls" }, cmd), "{cmd:?}");
            }
        }
        // The ordinary read-only uses stay covered.
        for (pattern, cmd) in [
            ("git log", "git log --oneline -n 5 main..feature"),
            ("git log", "git log -p --follow -- src/lib.rs"),
            ("git diff", "git diff --stat --no-ext-diff --text HEAD~3"),
            ("git show", "git show HEAD:src/lib.rs"),
            ("git status", "git status --short"),
            ("cargo test", "cargo test -p codado-tools --target x86_64-pc-windows-msvc -- --nocapture"),
            ("cargo test", "cargo test perm::tests"),
            ("cargo clippy", "cargo clippy --all-targets -- -D warnings"),
            ("npm test", "npm test -- --coverage"),
            ("ls", "ls -la src"),
            ("ls", "ls src/../docs"),
            ("echo", "echo hello world"),
        ] {
            assert!(shell_pattern_matches(pattern, cmd), "`{pattern}` should approve {cmd:?}");
            assert_eq!(shell_pattern(cmd).as_deref(), Some(pattern), "{cmd:?}");
        }
    }

    #[test]
    fn inside_the_session_folder_absolute_paths_are_covered() {
        let folder = std::env::temp_dir().join("codado-perm-folder");
        let sub = folder.join("src");
        let inside = format!("ls {}", folder.join("docs").to_string_lossy().replace('\\', "/"));
        assert!(shell_rule_covers("ls", &inside, &folder, &folder), "{inside}");
        // Without a folder to compare with, an absolute path is never covered.
        assert!(!shell_pattern_matches("ls", &inside));
        // Relative paths are read from where the command runs.
        assert!(shell_rule_covers("ls", "ls ..", &sub, &folder));
        assert!(!shell_rule_covers("ls", "ls ../..", &sub, &folder));
        assert!(!shell_rule_covers("ls", "ls //attacker/share", &folder, &folder));
        let outside = format!("ls {}", std::env::temp_dir().join("elsewhere").to_string_lossy().replace('\\', "/"));
        assert!(!shell_rule_covers("ls", &outside, &folder, &folder), "{outside}");
        // Exact rules stay exact wherever they run.
        assert!(shell_rule_covers("git log --output=x", "git log --output=x", &folder, &folder));
    }

    #[test]
    fn prefix_pattern_detection() {
        assert!(is_prefix_pattern("ls") && is_prefix_pattern("git status") && is_prefix_pattern("cargo  test"));
        assert!(!is_prefix_pattern("git") && !is_prefix_pattern("git commit") && !is_prefix_pattern("python") && !is_prefix_pattern("ls -la"));
    }
}
