//! The one child-environment scrub: no process codado starts for the agent (shell commands,
//! background jobs, helper programs) inherits a provider key or anything else that looks like a
//! credential, whatever way it reached the daemon's environment (a `.env` file codado loaded, a
//! user or system variable, the shell that launched the daemon, a configured `api_key_env`).
//!
//! Three sources are always removed:
//! 1. the built-in provider key variables ([`PROVIDER_KEY_VARS`]) and `[shell] env_deny`
//!    (the daemon adds every provider's `api_key_env` to it);
//! 2. names recorded in `CODADO_LOADED_SECRETS` (variables codado loaded from `.env` files) and
//!    that list itself;
//! 3. any variable whose name ends like a credential (`*_API_KEY`, `*_TOKEN`, `*_SECRET`,
//!    `*_PASSWORD`...) or is one (`TOKEN`, `API_KEY`, `PASSWORD`...), unless it is listed in
//!    `[shell] env_passthrough`.
//!
//! `env_passthrough` never overrides sources 1 and 2.

use codado_core::config::ShellConfig;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};

/// Variables the built-in provider profiles read their API keys from, plus the other common
/// provider key names: always removed from children, even when the daemon was started without a
/// matching `api_key_env`.
pub const PROVIDER_KEY_VARS: &[&str] = &[
    "DEEPSEEK_API_KEY",
    "ZAI_API_KEY",
    "OPENROUTER_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "TOGETHER_API_KEY",
    "XAI_API_KEY",
    "CODADO_API_KEY",
];

/// Name suffixes (upper case) that mark a variable as a credential.
const SECRET_SUFFIXES: &[&str] = &[
    "_API_KEY",
    "_APIKEY",
    "_ACCESS_KEY",
    "_SECRET_KEY",
    "_PRIVATE_KEY",
    "_SECRET",
    "_TOKEN",
    "_PASSWORD",
    "_PASSWD",
    "_CREDENTIALS",
];

/// The list variable the daemon fills with the names it loaded from `.env` files.
pub const LOADED_SECRETS_VAR: &str = "CODADO_LOADED_SECRETS";

fn upper(name: &OsStr) -> String {
    name.to_string_lossy().to_uppercase()
}

/// Whether a variable name looks like a credential (see the module documentation): it ends with
/// one of [`SECRET_SUFFIXES`] or is one without the leading `_` (a bare `TOKEN`).
pub fn looks_like_secret(name: &str) -> bool {
    let name = name.to_uppercase();
    SECRET_SUFFIXES.iter().any(|s| name.ends_with(s) || name == s[1..]) || PROVIDER_KEY_VARS.contains(&name.as_str())
}

/// Names (as spelled in the environment) a child must not inherit, given the variables that are
/// set in the process right now.
pub fn removals(cfg: &ShellConfig) -> Vec<OsString> {
    let mut forced: BTreeSet<String> = PROVIDER_KEY_VARS.iter().map(|s| (*s).to_owned()).collect();
    forced.extend(cfg.env_deny.iter().map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()));
    forced.insert(LOADED_SECRETS_VAR.to_owned());
    if let Ok(list) = std::env::var(LOADED_SECRETS_VAR) {
        forced.extend(list.split(',').map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()));
    }
    let pass: BTreeSet<String> = cfg.env_passthrough.iter().map(|s| s.trim().to_uppercase()).collect();

    let mut out: Vec<OsString> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    // Names that are set: remove them as spelled (matters where names are case-sensitive).
    for (name, _) in std::env::vars_os() {
        let up = upper(&name);
        let remove = forced.contains(&up) || (!pass.contains(&up) && looks_like_secret(&name.to_string_lossy()));
        if remove && seen.insert(name.to_string_lossy().into_owned()) {
            out.push(name);
        }
    }
    // Names that are not set now still go on the list: the caller may add variables later, and
    // removing an absent one is harmless.
    for name in &forced {
        if seen.insert(name.clone()) {
            out.push(OsString::from(name));
        }
    }
    out
}

/// The names a terminal of the user's must not inherit: only what codado itself brought into the
/// environment (sources 1 and 2). Their own variables are theirs to use there.
pub fn own_removals(cfg: &ShellConfig) -> Vec<OsString> {
    let mut forced: BTreeSet<String> = PROVIDER_KEY_VARS.iter().map(|s| (*s).to_owned()).collect();
    forced.extend(cfg.env_deny.iter().map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()));
    forced.insert(LOADED_SECRETS_VAR.to_owned());
    if let Ok(list) = std::env::var(LOADED_SECRETS_VAR) {
        forced.extend(list.split(',').map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()));
    }
    removals(cfg).into_iter().filter(|n| forced.contains(&upper(n))).collect()
}

/// Removes every credential from the environment `cmd` will start with.
pub fn scrub_std(cmd: &mut std::process::Command, cfg: &ShellConfig) {
    for name in removals(cfg) {
        cmd.env_remove(name);
    }
}

/// [`scrub_std`] for a tokio command.
pub fn scrub_tokio(cmd: &mut tokio::process::Command, cfg: &ShellConfig) {
    for name in removals(cfg) {
        cmd.env_remove(name);
    }
}

/// The few variables a helper program needs to find itself, its configuration and a temp
/// directory, for commands started with an otherwise empty environment.
pub fn essential_env() -> Vec<(OsString, OsString)> {
    const KEEP: &[&str] = &[
        "PATH",
        "PATHEXT",
        "SYSTEMROOT",
        "WINDIR",
        "SYSTEMDRIVE",
        "COMSPEC",
        "TEMP",
        "TMP",
        "TMPDIR",
        "HOME",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PROGRAMW6432",
        "USERNAME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "XDG_CONFIG_HOME",
    ];
    std::env::vars_os().filter(|(name, _)| KEEP.contains(&upper(name).as_str())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_looking_names() {
        for n in ["DEEPSEEK_API_KEY", "my_api_key", "GH_TOKEN", "NPM_TOKEN", "AWS_SESSION_TOKEN", "AWS_SECRET_ACCESS_KEY", "DB_PASSWORD", "CLIENT_SECRET", "GOOGLE_APPLICATION_CREDENTIALS", "OPENAI_API_KEY"] {
            assert!(looks_like_secret(n), "{n}");
        }
        // Bare credential names, with no prefix.
        for n in ["TOKEN", "token", "API_KEY", "APIKEY", "PASSWORD", "PASSWD", "SECRET", "ACCESS_TOKEN", "ACCESS_KEY", "SECRET_KEY", "PRIVATE_KEY", "CREDENTIALS"] {
            assert!(looks_like_secret(n), "{n}");
        }
        for n in ["PATH", "HOME", "TOKENIZERS_PARALLELISM", "KEYBOARD", "CODADO_SESSION_ID", "SECRETARY", "RUST_LOG", "KEY", "PASS", "TOKENS", "_"] {
            assert!(!looks_like_secret(n), "{n}");
        }
    }

    #[test]
    fn removal_list_combines_every_source() {
        // SAFETY: this module's tests share these variable names only with each other, and the
        // names are unique to them.
        unsafe {
            std::env::set_var("CODADO_CE_TEST_KEY", "x");
            std::env::set_var("CODADO_CE_TEST_TOKEN", "x");
            std::env::set_var("CODADO_CE_TEST_PASS_TOKEN", "x");
            std::env::set_var("CODADO_CE_TEST_LOADED", "x");
            std::env::set_var(LOADED_SECRETS_VAR, "CODADO_CE_TEST_LOADED");
        }
        let cfg = ShellConfig {
            env_deny: vec!["codado_ce_test_key".into()],
            env_passthrough: vec!["CODADO_CE_TEST_PASS_TOKEN".into(), "CODADO_CE_TEST_LOADED".into()],
            ..ShellConfig::default()
        };
        let names: Vec<String> = removals(&cfg).iter().map(|n| n.to_string_lossy().to_uppercase()).collect();
        for expected in ["CODADO_CE_TEST_KEY", "CODADO_CE_TEST_TOKEN", "CODADO_CE_TEST_LOADED", LOADED_SECRETS_VAR, "DEEPSEEK_API_KEY"] {
            assert!(names.iter().any(|n| n == expected), "{expected} missing from {names:?}");
        }
        assert!(!names.iter().any(|n| n == "CODADO_CE_TEST_PASS_TOKEN"), "passthrough keeps a token the user listed");
        assert!(!names.iter().any(|n| n == "PATH"));
        // SAFETY: see above.
        unsafe {
            for n in ["CODADO_CE_TEST_KEY", "CODADO_CE_TEST_TOKEN", "CODADO_CE_TEST_PASS_TOKEN", "CODADO_CE_TEST_LOADED", LOADED_SECRETS_VAR] {
                std::env::remove_var(n);
            }
        }
    }

    #[test]
    fn essential_env_has_a_path_and_no_credentials() {
        let env = essential_env();
        assert!(env.iter().any(|(n, _)| upper(n) == "PATH"));
        assert!(env.iter().all(|(n, _)| !looks_like_secret(&n.to_string_lossy())));
    }
}
