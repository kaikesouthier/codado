//! Which remembered shell rules are prefix rules.
//!
//! "Always allow" for a shell command stores one of two kinds of rule, and the kind follows from
//! the rule text alone:
//!
//! * a **prefix rule**, only ever one of the read-only commands in [`PREFIX_PATTERNS`] (`ls`,
//!   `git status`, `cargo check`...): it covers any later simple invocation that starts with those
//!   words (`git status --short`);
//! * an **exact rule**, the full text of the command the user approved: it covers that command and
//!   nothing else.
//!
//! The daemon builds and matches the rules (`codado-tools`, `perm`); this module holds the list so
//! that clients can tell the user which kind a prompt would remember without depending on the tool
//! crate.

/// Read-only commands whose prefix may be remembered. The first word is matched case-insensitively
/// on Windows.
pub const PREFIX_PATTERNS: &[&str] = &[
    "ls",
    "dir",
    "pwd",
    "echo",
    "wc",
    "which",
    "whoami",
    "get-childitem",
    "get-location",
    "git status",
    "git log",
    "git diff",
    "git show",
    "cargo check",
    "cargo clippy",
    "cargo test",
    "cargo build",
    "npm test",
];

/// Whether one word of a command equals the same word of a prefix entry (the command word itself is
/// case-insensitive on Windows).
pub fn word_matches(index: usize, entry: &str, word: &str) -> bool {
    if index == 0 && cfg!(windows) { entry.eq_ignore_ascii_case(word) } else { entry == word }
}

/// Whether `pattern` is one of the read-only prefix patterns (anything else is an exact command).
pub fn is_prefix_pattern(pattern: &str) -> bool {
    let words: Vec<&str> = pattern.split_whitespace().collect();
    PREFIX_PATTERNS.iter().any(|p| {
        let allowed: Vec<&str> = p.split_whitespace().collect();
        allowed.len() == words.len() && allowed.iter().zip(&words).enumerate().all(|(i, (a, w))| word_matches(i, a, w))
    })
}

/// What a remembered rule of the `shell` tool covers, in words for a prompt: `"prefix"` for the
/// read-only prefixes, `"exact"` for everything else.
pub fn rule_kind(pattern: &str) -> &'static str {
    if is_prefix_pattern(pattern) { "prefix" } else { "exact" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_read_only_commands_are_prefixes() {
        for p in ["ls", "git status", "cargo test", "npm test", "pwd"] {
            assert!(is_prefix_pattern(p), "{p}");
            assert_eq!(rule_kind(p), "prefix");
        }
        for p in ["python build.py", "git", "git status --short", "curl https://example.com", "rm -rf x", "", "cargo"] {
            assert!(!is_prefix_pattern(p), "{p:?}");
            assert_eq!(rule_kind(p), "exact");
        }
    }

    #[test]
    fn spacing_between_the_words_does_not_matter() {
        assert!(is_prefix_pattern("git   status"));
    }

    #[test]
    fn the_command_word_is_case_insensitive_on_windows_only() {
        assert_eq!(is_prefix_pattern("LS"), cfg!(windows));
        assert!(!is_prefix_pattern("git STATUS"));
    }
}
