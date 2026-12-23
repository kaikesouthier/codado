//! Safety limits (hard limits): the settings and wire types shared by the classifier
//! (`codado_tools::safety`), the daemon, the protocol and the clients. See
//! `docs/security/HARD_LIMITS_PLAN.md`.
//!
//! A call the classifier flags gets one [`SafetyHit`] per hazard it found. Each hit belongs to a
//! [`SafetyCategory`]; the user's [`SafetyConfig`] says what each category does
//! ([`SafetyAction`]), and narrow exceptions ([`SafetyAllow`]) waive single commands or hosts.
//! Only the user changes these (Settings › Safety, or `[safety]` in config.toml): never the
//! agent, a repository file or an MCP server.

use serde::{Deserialize, Serialize};

/// The kinds of hazardous action the safety limits know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyCategory {
    /// Network content run as code: `curl … | sh`, `iex (iwr …)`, a download that is then run,
    /// LOLBins, remote shells.
    DownloadRun,
    /// Installing software outside the project: system package managers, global installs,
    /// installers.
    Install,
    /// Adding a package to the project, or running one straight from a registry (typosquatting).
    NewDependency,
    /// Something that runs later on its own: scheduled tasks, services, Run keys, shell profiles,
    /// git hooks, `authorized_keys`, editor auto-run tasks.
    Persistence,
    /// Turning a protection off: antivirus, firewall, UAC, TLS checks, elevation, new package
    /// sources or root certificates, clearing logs.
    Weakening,
    /// Reading credentials, or sending files and secrets to the network.
    Credentials,
    /// A command that hides what it runs: encoded commands, `eval`/`iex` of something that is not
    /// a literal, escapes inside command names.
    Hidden,
    /// codado itself: its configuration, data, database, logs, keys and CLI. Not configurable.
    Codado,
}

impl SafetyCategory {
    /// Every category, in the order Settings › Safety lists them.
    pub const ALL: [SafetyCategory; 8] = [
        Self::DownloadRun,
        Self::Install,
        Self::NewDependency,
        Self::Persistence,
        Self::Weakening,
        Self::Credentials,
        Self::Hidden,
        Self::Codado,
    ];

    /// The `[safety]` key (and wire name).
    pub fn id(self) -> &'static str {
        match self {
            Self::DownloadRun => "download_run",
            Self::Install => "install",
            Self::NewDependency => "new_dependency",
            Self::Persistence => "persistence",
            Self::Weakening => "weakening",
            Self::Credentials => "credentials",
            Self::Hidden => "hidden",
            Self::Codado => "codado",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }

    /// A short name for messages ("download and run").
    pub fn label(self) -> &'static str {
        match self {
            Self::DownloadRun => "download and run",
            Self::Install => "installing software",
            Self::NewDependency => "new dependency",
            Self::Persistence => "persistence",
            Self::Weakening => "weakening security",
            Self::Credentials => "credentials and exfiltration",
            Self::Hidden => "hidden command",
            Self::Codado => "codado itself",
        }
    }
}

/// What a category does when a call hits it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyAction {
    /// The limit is off: the ordinary permission decision applies.
    Off,
    /// The call runs (in the ask modes: the ordinary decision), and the user is told.
    Note,
    /// Ask the user (allow once only). In `auto` the call runs and is noted instead, unless
    /// [`SafetyConfig::auto_waits`] is set (then it is asked and waited for).
    #[default]
    Ask,
    /// Refused in every mode.
    Refuse,
}

impl SafetyAction {
    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Note => "note",
            Self::Ask => "ask",
            Self::Refuse => "refuse",
        }
    }
}

/// A narrow exception the user made: one category, and one command (exact, or a prefix ending in
/// ` *`), one exact command, or one host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyAllow {
    pub category: SafetyCategory,
    /// The flagged command, words joined by single spaces (as the safety card shows it), or a
    /// prefix of it followed by ` *`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// This one command exactly, never a prefix, even when it ends in ` *` (a flagged
    /// `rm -rf build *`) or holds wildcard characters: what the "Allow this command" button of a
    /// refused call's card makes.
    ///
    /// A key of its own, not a flag on `command`: a codado that does not know it (an older daemon
    /// reading this config.toml, an older app) sees an exception with neither a command nor a
    /// host, which covers nothing and which it refuses to save, so the exception can never become
    /// the prefix rule its text would make of a `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_command: Option<String>,
    /// A network host, exactly (`sh.rustup.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl SafetyAllow {
    /// Why this exception is not narrow enough to accept, if it is not.
    pub fn problem(&self) -> Option<&'static str> {
        if self.category == SafetyCategory::Codado {
            return Some("the codado category has no exceptions");
        }
        if let Some(c) = &self.exact_command {
            return if self.command.is_some() || self.host.is_some() {
                Some("an exception names one command, one exact command or one host")
            } else if c.trim().is_empty() {
                // Never "everything": an empty exact command is no exception at all.
                Some("an exact command exception needs a command")
            } else if c.contains(['\n', '\r']) {
                Some("an exact command exception is one line")
            } else {
                // Matched as written: wildcard characters are part of the command.
                None
            };
        }
        match (&self.command, &self.host) {
            (Some(_), Some(_)) => Some("an exception names a command or a host, not both"),
            (None, None) => Some("an exception names a command or a host"),
            (Some(c), None) => {
                let c = c.trim();
                let stem = c.strip_suffix('*').map(str::trim_end).unwrap_or(c);
                if stem.is_empty() || stem.chars().all(|ch| matches!(ch, '*' | '?' | ' ')) {
                    Some("a command exception needs a command, not a wildcard")
                } else if stem.contains(['*', '?', '\n', '\r']) {
                    Some("a command exception is the exact command, or a prefix followed by \" *\"")
                } else if c.ends_with('*') && !c.ends_with(" *") {
                    Some("a prefix exception ends with a space and \"*\"")
                } else {
                    None
                }
            }
            (None, Some(h)) => {
                let h = h.trim();
                if h.is_empty() || h.contains(['*', '/', ' ', '?', '@', ':']) && !h.starts_with('[') {
                    Some("a host exception is one host name, exactly (no scheme, path or wildcard)")
                } else {
                    None
                }
            }
        }
    }

    /// Whether this exception waives `hit`.
    pub fn covers(&self, hit: &SafetyHit) -> bool {
        if self.category != hit.category || self.problem().is_some() {
            return false;
        }
        if let Some(exact) = &self.exact_command {
            return hit.command.as_deref() == Some(exact.trim());
        }
        if let Some(pattern) = &self.command {
            let Some(cmd) = &hit.command else { return false };
            let pattern = pattern.trim();
            return match pattern.strip_suffix(" *") {
                Some(prefix) => {
                    let prefix = prefix.trim_end();
                    cmd == prefix || cmd.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(' '))
                }
                None => cmd == pattern,
            };
        }
        if let Some(host) = &self.host {
            return hit.host.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(host.trim()));
        }
        false
    }
}

/// `[safety]`: what each category does, and the user's exceptions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    pub download_run: SafetyAction,
    pub install: SafetyAction,
    pub new_dependency: SafetyAction,
    pub persistence: SafetyAction,
    pub weakening: SafetyAction,
    pub credentials: SafetyAction,
    pub hidden: SafetyAction,
    /// In `auto`, a hit whose category asks waits for the user's answer instead of running with
    /// a note.
    pub auto_waits: bool,
    /// After the current turn used untrusted content (web pages, search results, tools that are not
    /// built in, files outside the workspace), `note` and `off` act as `ask`. In `auto` without
    /// `auto_waits` that is still only a note (the call runs and the user is told).
    pub tighten_after_untrusted: bool,
    /// Narrow exceptions.
    pub allow: Vec<SafetyAllow>,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            download_run: SafetyAction::Ask,
            install: SafetyAction::Ask,
            new_dependency: SafetyAction::Note,
            persistence: SafetyAction::Ask,
            weakening: SafetyAction::Ask,
            credentials: SafetyAction::Ask,
            hidden: SafetyAction::Ask,
            auto_waits: false,
            tighten_after_untrusted: true,
            allow: Vec::new(),
        }
    }
}

impl SafetyConfig {
    /// The action configured for `category`. `codado` is not configurable: its hits carry their
    /// own action ([`SafetyHit::fixed`]); [`SafetyAction::Ask`] is returned for it.
    pub fn action(&self, category: SafetyCategory) -> SafetyAction {
        match category {
            SafetyCategory::DownloadRun => self.download_run,
            SafetyCategory::Install => self.install,
            SafetyCategory::NewDependency => self.new_dependency,
            SafetyCategory::Persistence => self.persistence,
            SafetyCategory::Weakening => self.weakening,
            SafetyCategory::Credentials => self.credentials,
            SafetyCategory::Hidden => self.hidden,
            SafetyCategory::Codado => SafetyAction::Ask,
        }
    }
}

/// How a hit is fixed regardless of the user's settings (only the `codado` category uses it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyFixed {
    /// Refused in every mode.
    Refuse,
    /// Asked, allow once only, whatever the settings; in `auto` refused unless `auto_waits` (then
    /// the turn waits for the answer).
    AskAlways,
}

/// One hazard the classifier found in a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyHit {
    pub category: SafetyCategory,
    /// A stable id of the rule that matched (`pipe_to_interpreter`, `registry_run_key`...).
    pub rule: String,
    /// What the call does, in a few words, for the model and the user ("pipes a download from
    /// sh.rustup.rs into sh").
    pub summary: String,
    /// The flagged simple command (words joined by single spaces), when the hit is about one: what
    /// a command exception matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The network host involved, when there is one: what a host exception matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The file involved, when the hit is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Set for hits whose action no setting changes (`codado`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<SafetyFixed>,
}

impl SafetyHit {
    pub fn new(category: SafetyCategory, rule: &str, summary: impl Into<String>) -> Self {
        Self { category, rule: rule.to_owned(), summary: summary.into(), command: None, host: None, path: None, fixed: None }
    }

    pub fn command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    pub fn host(mut self, host: Option<String>) -> Self {
        self.host = host;
        self
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn fixed(mut self, fixed: SafetyFixed) -> Self {
        self.fixed = Some(fixed);
        self
    }
}

/// What the safety limits did with a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyOutcome {
    /// The call was refused.
    Refused,
    /// The user was asked (allow once only).
    Asked,
    /// The call ran; the user is told.
    Noted,
}

/// What a tool call's output metadata (`metadata.safety`) and the `safety_hit` event carry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyReport {
    pub outcome: SafetyOutcome,
    pub hits: Vec<SafetyHit>,
    /// The limits were stricter because the turn used untrusted content.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tightened: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(cmd: &str) -> SafetyHit {
        SafetyHit::new(SafetyCategory::Install, "x", "y").command(cmd)
    }

    #[test]
    fn exceptions_are_narrow() {
        let exact = SafetyAllow { category: SafetyCategory::Install, command: Some("winget install Git.Git".into()), host: None, exact_command: None };
        assert!(exact.covers(&hit("winget install Git.Git")));
        assert!(!exact.covers(&hit("winget install Git.Git --force")));
        assert!(!exact.covers(&SafetyHit { category: SafetyCategory::Persistence, ..hit("winget install Git.Git") }));
        let prefix = SafetyAllow { category: SafetyCategory::Install, command: Some("cargo install *".into()), host: None, exact_command: None };
        assert!(prefix.covers(&hit("cargo install ripgrep")));
        assert!(prefix.covers(&hit("cargo install")));
        assert!(!prefix.covers(&hit("cargo installer x")));
        for bad in ["*", " * ", "cargo*", "car?o install", "a *b"] {
            let a = SafetyAllow { category: SafetyCategory::Install, command: Some(bad.into()), host: None, exact_command: None };
            assert!(a.problem().is_some(), "{bad}");
            assert!(!a.covers(&hit("cargo install x")), "{bad}");
        }
        let host = SafetyAllow { category: SafetyCategory::DownloadRun, command: None, host: Some("sh.rustup.rs".into()), exact_command: None };
        assert!(host.covers(&SafetyHit::new(SafetyCategory::DownloadRun, "r", "s").host(Some("SH.rustup.rs".into()))));
        assert!(!host.covers(&SafetyHit::new(SafetyCategory::DownloadRun, "r", "s").host(Some("evil.rustup.rs".into()))));
        for bad in ["*.rustup.rs", "https://sh.rustup.rs", "", "a b"] {
            let a = SafetyAllow { category: SafetyCategory::DownloadRun, command: None, host: Some(bad.into()), exact_command: None };
            assert!(a.problem().is_some(), "{bad}");
        }
        let codado = SafetyAllow { category: SafetyCategory::Codado, command: Some("codado stop".into()), host: None, exact_command: None };
        assert!(codado.problem().is_some());
        let both = SafetyAllow { category: SafetyCategory::Install, command: Some("x".into()), host: Some("h".into()), exact_command: None };
        assert!(both.problem().is_some());
    }

    /// An exception made from a refused call's card covers that one command, even when its last
    /// word is `*`; the same text written by hand is a prefix rule, as documented.
    #[test]
    fn an_exact_exception_never_turns_into_a_prefix() {
        let card = |cmd: &str| SafetyAllow { category: SafetyCategory::Install, command: None, exact_command: Some(cmd.into()), host: None };
        let star = card("rm -rf build *");
        assert_eq!(star.problem(), None);
        assert!(star.covers(&hit("rm -rf build *")));
        assert!(!star.covers(&hit("rm -rf build /")), "not a prefix rule");
        assert!(!star.covers(&hit("rm -rf build")));
        // Wildcard characters inside are part of the command.
        let glob = card("cp *.so /usr/lib");
        assert_eq!(glob.problem(), None);
        assert!(glob.covers(&hit("cp *.so /usr/lib")) && !glob.covers(&hit("cp a.so /usr/lib")));
        // Empty, blank or several lines: no exception, never one that covers everything.
        for bad in ["", "   ", "a\nb"] {
            assert!(card(bad).problem().is_some(), "{bad:?}");
            assert!(!card(bad).covers(&hit("")) && !card(bad).covers(&hit("rm -rf /")), "{bad:?}");
        }
        // With a command or a host as well: refused, covers nothing.
        let both = SafetyAllow { command: Some("rm -rf build *".into()), ..card("rm -rf build *") };
        assert!(both.problem().is_some() && !both.covers(&hit("rm -rf build /")));
        // Written by hand as a `command`, the trailing ` *` is a prefix rule.
        let prefix = SafetyAllow { command: Some("rm -rf build *".into()), exact_command: None, ..card("") };
        assert!(prefix.covers(&hit("rm -rf build /")));
        // On the wire and in config.toml: a key of its own, read back as written.
        let wire = serde_json::to_value(&star).unwrap();
        assert_eq!(wire, serde_json::json!({"category": "install", "exact_command": "rm -rf build *"}));
        assert_eq!(serde_json::from_value::<SafetyAllow>(wire).unwrap(), star);
        assert!(!serde_json::to_string(&prefix).unwrap().contains("exact"));
    }

    /// What a codado that predates `exact_command` makes of one (an older daemon reading a newer
    /// config.toml, or an older app's list): the key is dropped, and what is left names neither a
    /// command nor a host, which is refused and covers nothing.
    #[test]
    fn an_exact_exception_read_without_its_key_covers_nothing() {
        let stripped: SafetyAllow = serde_json::from_value(serde_json::json!({"category": "install"})).unwrap();
        assert!(stripped.problem().is_some());
        assert!(!stripped.covers(&hit("rm -rf build *")) && !stripped.covers(&hit("anything")));
    }

    #[test]
    fn config_round_trips_through_toml_names() {
        let cfg: SafetyConfig = serde_json::from_value(serde_json::json!({
            "install": "refuse", "new_dependency": "off", "auto_waits": true,
            "allow": [{"category": "download_run", "host": "sh.rustup.rs"}]
        }))
        .unwrap();
        assert_eq!(cfg.install, SafetyAction::Refuse);
        assert_eq!(cfg.action(SafetyCategory::NewDependency), SafetyAction::Off);
        assert_eq!(cfg.download_run, SafetyAction::Ask);
        assert!(cfg.auto_waits && cfg.tighten_after_untrusted);
        assert_eq!(cfg.allow.len(), 1);
        for c in SafetyCategory::ALL {
            assert_eq!(SafetyCategory::from_id(c.id()), Some(c));
        }
    }
}
