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

/// The allow-always pattern for `command`, or `None` when it cannot safely be remembered.
pub fn shell_pattern(command: &str) -> Option<String> {
    if let Some(words) = simple_words(command) {
        for p in PREFIX_PATTERNS {
            let allowed: Vec<&str> = p.split_whitespace().collect();
            if words.len() >= allowed.len()
                && allowed.iter().zip(&words).enumerate().all(|(i, (a, w))| word_matches(i, a, w))
            {
                return Some(words[..allowed.len()].join(" "));
            }
        }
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

/// Whether `command` is covered by `pattern` (as produced by [`shell_pattern`]).
pub fn shell_pattern_matches(pattern: &str, command: &str) -> bool {
    if pattern.trim().is_empty() || pattern.contains(GLOB_CHARS) {
        return false;
    }
    if is_prefix_pattern(pattern) {
        let Some(words) = simple_words(command) else { return false };
        let pat: Vec<&str> = pattern.split_whitespace().collect();
        pat.len() <= words.len() && pat.iter().zip(&words).enumerate().all(|(i, (p, w))| word_matches(i, p, w))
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
    fn prefix_pattern_detection() {
        assert!(is_prefix_pattern("ls") && is_prefix_pattern("git status") && is_prefix_pattern("cargo  test"));
        assert!(!is_prefix_pattern("git") && !is_prefix_pattern("git commit") && !is_prefix_pattern("python") && !is_prefix_pattern("ls -la"));
    }
}
