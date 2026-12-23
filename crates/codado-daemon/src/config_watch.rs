//! config.toml edited outside codado's settings commands (by hand, or by another program).
//!
//! - **Live reload.** The daemon reads config.toml again when it changes: polled once a second,
//!   and checked before every settings read or change a client makes, so a change from the app is
//!   made on top of the hand edit and never overwrites it. A new version applies only once it has
//!   settled: read the same twice, at least a poll apart (a client's check reads it again after
//!   [`CLIENT_SETTLE`]), and a file that suddenly became empty only after [`EMPTY_SETTLE`] (an
//!   editor may truncate the file before it writes it). A file that parses applies at once; one
//!   that does not leaves the settings in effect as they are and is reported
//!   ([`ConfigNoticeKind::Invalid`]); a removed file changes nothing until the next start. Every
//!   section applies to what comes next (the next call, the next turn, the next server start),
//!   except `[webfetch]`, which waits for the next start (the log says so). A new `[shell]`
//!   program runs the next command; the shell tool's description names it from the next start.
//! - **Changes from the app** are made on exactly the text that was parsed and applied: a file
//!   that changed since (an edit still being saved, or one that does not parse) is never written
//!   over; the change is refused (`stale`) or made again on top of the new version.
//! - **Loosened settings.** A hand edit that makes a safety-relevant setting less strict, or
//!   changes a program or address codado runs or sends to (see [`loosened`]), applies, but is
//!   logged and shown in the app ([`ConfigNoticeKind::Loosened`]): one standing notice that lists
//!   every difference between the settings in effect and the ones the user last acknowledged, until
//!   the user dismisses it. The acknowledged settings are kept in the store's `meta` table, out of
//!   reach of a text editor (an edit made while the daemon was stopped is caught at the next start
//!   too); a change made through codado's own commands is acknowledged as it is made.
//! - **Unknown keys.** Keys codado does not know are ignored by the parser; they are collected
//!   while it parses and listed, with a "did you mean" ([`ConfigNoticeKind::UnknownKeys`]).

use crate::hub::{HubError, HubInner, HubResult};
use codado_core::config::{Config, ConfigNotice, ConfigNoticeKind, NetworkPolicy};
use codado_core::safety::{SafetyAllow, SafetyCategory, SafetyConfig};
use codado_core::{PermissionMode, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// The store `meta` key of the [`Record`].
pub(crate) const META_KEY: &str = "settings_guard";
/// How often config.toml is looked at.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// A client's check reads a changed file again after this long, and applies it if it is the same.
pub(crate) const CLIENT_SETTLE: Duration = Duration::from_millis(200);
/// The longest a client's check waits for a changed file to settle; past that the settings in
/// effect are used and the poller applies the file later.
const CLIENT_MAX_WAIT: Duration = Duration::from_secs(1);
/// How long a file that was not empty must stay empty before it applies (as the defaults).
pub(crate) const EMPTY_SETTLE: Duration = Duration::from_secs(3);
/// Lines per notice.
const MAX_ITEMS: usize = 40;
/// The id of the standing loosened-settings notice.
pub(crate) const LOOSENED_ID: &str = "loosened";
/// What a settings change is refused with when config.toml changed since codado last applied it.
pub(crate) const CONFIG_BUSY: &str =
    "config.toml was changed outside codado and the change has not been applied yet (it may still be being saved); try again in a moment";

pub(crate) const LOOSENED_TITLE: &str = "config.toml was changed outside codado's settings and made these settings less safe. They apply now: \
     if you did not make this change, undo it in config.toml.";
const UNKNOWN_TITLE: &str = "config.toml has settings codado does not know: they are ignored (a typo, or a setting of another version).";
const INVALID_TITLE: &str =
    "config.toml was changed but does not parse, so codado goes on with the settings it had. Fix the file: it applies as soon as it parses.";

/// Where a configuration put in effect comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigSource {
    /// A settings command of a client: the user made the change, so it is acknowledged.
    Client,
    /// config.toml, edited outside codado.
    File,
}

/// Who checks config.toml for a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReloadMode {
    /// The watcher: a change applies at the next poll that reads the same.
    Poll,
    /// A client's settings read or change: the file is read again after [`CLIENT_SETTLE`].
    Client,
}

/// What the daemon keeps about config.toml and the notices it raised.
#[derive(Default)]
pub(crate) struct Guard {
    /// The record was read from the store (see [`HubInner::init_config_guard`]); until then
    /// nothing is saved and config.toml is not watched (a hub a test built without a daemon).
    loaded: bool,
    record: Record,
    /// The settings in effect.
    current: Option<Baseline>,
    /// config.toml as the settings in effect were parsed from it, or as codado last wrote it
    /// (`None`: there was none).
    applied: Option<Vec<u8>>,
    /// A version that differs from `applied`, and when it was first read: applied once it settled.
    pending: Option<(Option<Vec<u8>>, Instant)>,
    /// A settled version that was not applied (it does not parse, or the file was removed), so it
    /// is not reported again.
    rejected: Option<Option<Vec<u8>>>,
    loosened: Option<ConfigNotice>,
    unknown: Option<ConfigNotice>,
    invalid: Option<ConfigNotice>,
    /// The error of an `invalid` notice the user dismissed (it comes back for another error).
    dismissed_invalid: Option<String>,
}

/// Kept in the store ([`META_KEY`]).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    /// The settings the user last acknowledged: as they were made through codado, or as they
    /// were when the user dismissed the loosened-settings notice.
    #[serde(alias = "baseline")]
    acknowledged: Option<Baseline>,
    /// A fingerprint of the unknown keys the user dismissed: the notice stays away until the list
    /// changes.
    dismissed_unknown: Option<String>,
}

/// The safety-relevant settings. Programs, their arguments and environments, and addresses with
/// their headers are kept as fingerprints (SHA-256): they may carry a token.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Baseline {
    permission_mode: PermissionMode,
    safety: SafetyConfig,
    network: NetworkPolicy,
    ask_outside_reads: bool,
    desktop_enabled: bool,
    desktop_allow_apps: Vec<String>,
    desktop_deny_apps: Vec<String>,
    browser_enabled: bool,
    browser_path: String,
    /// `shell.program` and `shell.extra_args`.
    shell: String,
    env_passthrough: Vec<String>,
    git_trusted_dirs: Vec<String>,
    lsp_trusted_dirs: Vec<String>,
    /// Enabled language servers: their command and environment.
    lsp_servers: BTreeMap<String, String>,
    private_hosts: Vec<String>,
    /// Every provider: its address, headers and key variable.
    providers: BTreeMap<String, String>,
    mcp: BTreeMap<String, McpBaseline>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct McpBaseline {
    enabled: bool,
    /// The command, arguments, environment, folder, address, transport, headers and OAuth
    /// settings.
    launch: String,
    read_only_tools: Vec<String>,
}

fn fingerprint(value: &impl Serialize) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(&Sha256::digest(&bytes)[..16])
}

impl Baseline {
    pub(crate) fn of(config: &Config) -> Self {
        Baseline {
            permission_mode: config.permission_mode,
            safety: config.safety.clone(),
            network: config.permissions.network,
            ask_outside_reads: config.permissions.ask_outside_reads,
            desktop_enabled: config.desktop.enabled,
            desktop_allow_apps: config.desktop.allow_apps.clone(),
            desktop_deny_apps: config.desktop.deny_apps.clone(),
            browser_enabled: config.browser.enabled,
            browser_path: if config.browser.path.trim().is_empty() { String::new() } else { fingerprint(&config.browser.path) },
            shell: fingerprint(&(&config.shell.program, &config.shell.extra_args)),
            env_passthrough: config.shell.env_passthrough.clone(),
            git_trusted_dirs: config.git.trusted_dirs.clone(),
            lsp_trusted_dirs: config.lsp.trusted_dirs.clone(),
            lsp_servers: config
                .lsp
                .servers
                .iter()
                .filter(|(_, s)| s.enabled && !s.command.is_empty())
                .map(|(lang, s)| (lang.clone(), fingerprint(&(&s.command, &s.env))))
                .collect(),
            private_hosts: config.webfetch.allow_private_hosts.clone(),
            providers: config.providers.iter().map(|(id, p)| (id.clone(), fingerprint(&(&p.base_url, &p.headers, &p.api_key_env)))).collect(),
            mcp: config
                .mcp
                .servers
                .iter()
                .map(|(name, s)| {
                    let launch = fingerprint(&(&s.command, &s.args, &s.env, &s.cwd, &s.url, s.transport, &s.headers, &s.oauth));
                    (name.clone(), McpBaseline { enabled: s.enabled, launch, read_only_tools: s.read_only_tools.clone() })
                })
                .collect(),
        }
    }
}

/// Larger is looser.
fn mode_rank(m: PermissionMode) -> u8 {
    match m {
        PermissionMode::ReadOnly => 0,
        PermissionMode::AskWrites => 1,
        PermissionMode::AcceptEdits => 2,
        PermissionMode::Auto => 3,
    }
}

fn network_rank(n: NetworkPolicy) -> u8 {
    match n {
        NetworkPolicy::Deny => 0,
        NetworkPolicy::Ask => 1,
        NetworkPolicy::Allow => 2,
    }
}

fn wire<T: Serialize>(v: T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

/// A user's value in a notice line: quoted, one line, at most 120 characters.
fn quoted(s: &str) -> String {
    let clean = crate::settings::redact_text(s);
    let short = match clean.char_indices().nth(120) {
        Some((cut, _)) => format!("{}…", &clean[..cut]),
        None => clean,
    };
    format!("\"{short}\"")
}

fn added<'a>(old: &'a [String], new: &'a [String]) -> impl Iterator<Item = &'a String> + 'a {
    new.iter().filter(move |n| !old.iter().any(|o| o == *n))
}

fn describe_allow(a: &SafetyAllow) -> String {
    let what = match (&a.command, &a.host) {
        _ if a.exact_command.is_some() => format!("the command {}", quoted(a.exact_command.as_deref().unwrap_or_default())),
        (Some(c), _) => format!("commands matching {}", quoted(c)),
        (None, Some(h)) => format!("the host {}", quoted(h)),
        (None, None) => "anything".to_owned(),
    };
    format!("safety.allow: new exception for {} ({what})", a.category.id())
}

/// What became less strict from `old` to `new`, one line each (empty: nothing).
///
/// Less strict: the permission mode, a `[safety]` category's action, `auto_waits` turned off (in
/// `Auto` a hit then runs with a note instead of waiting for an answer), `tighten_after_untrusted`
/// turned off, a new `safety.allow` exception, `permissions.network` and `ask_outside_reads`,
/// desktop control or the browser turned on, `desktop.allow_apps` added to or `deny_apps` taken
/// from, another browser program, another shell program or other shell arguments, a new
/// `git.trusted_dirs` or `lsp.trusted_dirs` folder, a language server's other command or
/// environment, `shell.env_passthrough` and `webfetch.allow_private_hosts` added to, a provider
/// added or given another address, headers or key variable (a built-in one as it ships aside),
/// and an MCP server added, turned on,
/// given another command, arguments, environment, folder, address, headers or OAuth settings, or
/// more read-only tools.
pub(crate) fn loosened(old: &Baseline, new: &Baseline) -> Vec<String> {
    let mut out = Vec::new();
    if mode_rank(new.permission_mode) > mode_rank(old.permission_mode) {
        out.push(format!("permission_mode: {} → {}", wire(old.permission_mode), wire(new.permission_mode)));
    }
    for cat in SafetyCategory::ALL.into_iter().filter(|c| *c != SafetyCategory::Codado) {
        let (a, b) = (old.safety.action(cat), new.safety.action(cat));
        if b < a {
            out.push(format!("safety.{}: {} → {}", cat.id(), a.id(), b.id()));
        }
    }
    if !new.safety.auto_waits && old.safety.auto_waits {
        out.push("safety.auto_waits turned off: in Auto, a call that hits a limit now runs with a note instead of waiting for an answer".to_owned());
    }
    if !new.safety.tighten_after_untrusted && old.safety.tighten_after_untrusted {
        out.push("safety.tighten_after_untrusted turned off".to_owned());
    }
    for a in new.safety.allow.iter().filter(|a| !old.safety.allow.contains(a)) {
        out.push(describe_allow(a));
    }
    if network_rank(new.network) > network_rank(old.network) {
        out.push(format!("permissions.network: {} → {}", wire(old.network), wire(new.network)));
    }
    if !new.ask_outside_reads && old.ask_outside_reads {
        out.push("permissions.ask_outside_reads turned off".to_owned());
    }
    if new.desktop_enabled && !old.desktop_enabled {
        out.push("desktop control turned on (desktop.enabled)".to_owned());
    }
    for app in added(&old.desktop_allow_apps, &new.desktop_allow_apps) {
        out.push(format!("desktop.allow_apps: added {}", quoted(app)));
    }
    for app in added(&new.desktop_deny_apps, &old.desktop_deny_apps) {
        out.push(format!("desktop.deny_apps: removed {}", quoted(app)));
    }
    if new.browser_enabled && !old.browser_enabled {
        out.push("the browser turned on (browser.enabled)".to_owned());
    }
    if !new.browser_path.is_empty() && new.browser_path != old.browser_path {
        out.push("browser.path: another program runs as the browser".to_owned());
    }
    if new.shell != old.shell {
        out.push("shell.program or shell.extra_args: another program or other arguments run every command".to_owned());
    }
    for var in added(&old.env_passthrough, &new.env_passthrough) {
        out.push(format!("shell.env_passthrough: added {}", quoted(var)));
    }
    for dir in added(&old.git_trusted_dirs, &new.git_trusted_dirs) {
        out.push(format!("git.trusted_dirs: added {}", quoted(dir)));
    }
    for dir in added(&old.lsp_trusted_dirs, &new.lsp_trusted_dirs) {
        out.push(format!("lsp.trusted_dirs: added {}", quoted(dir)));
    }
    for (lang, cmd) in &new.lsp_servers {
        if old.lsp_servers.get(lang) != Some(cmd) {
            out.push(format!("lsp.servers.{lang}: another command or environment runs as the language server"));
        }
    }
    for host in added(&old.private_hosts, &new.private_hosts) {
        out.push(format!("webfetch.allow_private_hosts: added {} (applies at the next start)", quoted(host)));
    }
    for (id, print) in &new.providers {
        if builtin_providers().get(id) == Some(print) {
            // codado's own entry, as it ships (its official address).
            continue;
        }
        match old.providers.get(id) {
            None => out.push(format!("provider {} added (providers)", quoted(id))),
            Some(o) if o != print => out.push(format!("provider {}: its address, headers or key variable changed", quoted(id))),
            Some(_) => {}
        }
    }
    for (name, n) in &new.mcp {
        let label = format!("MCP server {}", quoted(name));
        match old.mcp.get(name) {
            None if n.enabled => out.push(format!("{label} added (mcp.servers)")),
            None => {}
            Some(o) => {
                if n.enabled && n.launch != o.launch {
                    out.push(format!("{label}: its command, arguments, environment, folder, address or headers changed"));
                }
                if n.enabled && !o.enabled {
                    out.push(format!("{label} turned on"));
                }
                for t in added(&o.read_only_tools, &n.read_only_tools) {
                    out.push(format!("{label}: read_only_tools added {}", quoted(t)));
                }
            }
        }
    }
    capped(out)
}

/// The fingerprints of the built-in providers as they ship.
fn builtin_providers() -> &'static BTreeMap<String, String> {
    static BUILTIN: std::sync::OnceLock<BTreeMap<String, String>> = std::sync::OnceLock::new();
    BUILTIN.get_or_init(|| Baseline::of(&Config::default()).providers)
}

fn capped(mut out: Vec<String>) -> Vec<String> {
    if out.len() > MAX_ITEMS {
        let more = out.len() - MAX_ITEMS + 1;
        out.truncate(MAX_ITEMS - 1);
        out.push(format!("and {more} more"));
    }
    out
}

/// `acknowledged` with the change a client made from `before` to `after` applied to it, value by
/// value (lists as sets: what the client added is added, what it took out is taken out), so a
/// hand edit the user has not acknowledged stays a difference.
fn acknowledge(acknowledged: &Baseline, before: &Baseline, after: &Baseline) -> Baseline {
    fn merge(ack: &Value, before: &Value, after: &Value) -> Value {
        if before == after {
            return ack.clone();
        }
        match (ack, before, after) {
            (Value::Object(a), Value::Object(b), Value::Object(n)) => {
                let mut out = a.clone();
                for key in b.keys().chain(n.keys()) {
                    match (b.get(key), n.get(key)) {
                        (Some(bv), Some(nv)) if bv != nv => {
                            let merged = a.get(key).map_or_else(|| nv.clone(), |av| merge(av, bv, nv));
                            out.insert(key.clone(), merged);
                        }
                        (None, Some(nv)) => {
                            out.insert(key.clone(), nv.clone());
                        }
                        (Some(_), None) => {
                            out.remove(key);
                        }
                        _ => {}
                    }
                }
                Value::Object(out)
            }
            (Value::Array(a), Value::Array(b), Value::Array(n)) => {
                let mut out: Vec<Value> = a.iter().filter(|x| !b.contains(x) || n.contains(x)).cloned().collect();
                for x in n.iter().filter(|x| !b.contains(x)) {
                    if !out.contains(x) {
                        out.push(x.clone());
                    }
                }
                Value::Array(out)
            }
            _ => after.clone(),
        }
    }
    let as_value = |b: &Baseline| serde_json::to_value(b).unwrap_or(Value::Null);
    serde_json::from_value(merge(&as_value(acknowledged), &as_value(before), &as_value(after))).unwrap_or_else(|_| after.clone())
}

// ---- unknown keys ------------------------------------------------------------------------------

/// The keys of config.toml (`text`) that codado does not know, collected as the parser ignores
/// them, as dotted paths (`safety.allow[0].comand`), each with a "did you mean" when a known key
/// (of `config`, the configuration `text` parsed into) is close. `[ui]` keeps keys of newer
/// clients on purpose, and `enabled` of a provider and the whole entry of a provider it turns off
/// are read apart from the parser.
pub(crate) fn unknown_keys(text: &str, config: &Config) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Ok(de) = toml::de::Deserializer::parse(text) else { return Vec::new() };
    let mut ignored: Vec<Vec<Segment>> = Vec::new();
    let parsed: Result<Config, _> = serde_ignored::deserialize(de, |path| {
        let mut segments = Vec::new();
        segments_of(&path, &mut segments);
        ignored.push(segments);
    });
    if parsed.is_err() {
        return Vec::new();
    }
    let raw = toml::from_str::<toml::Table>(text).unwrap_or_default();
    let disabled_provider = |id: &str| {
        raw.get("providers").and_then(|p| p.get(id)).and_then(|e| e.get("enabled")).and_then(toml::Value::as_bool) == Some(false)
    };
    let known = serde_json::to_value(config).unwrap_or(Value::Null);
    let mut out = Vec::new();
    for path in ignored {
        let keys: Vec<&str> = path.iter().filter_map(|s| if let Segment::Key(k) = s { Some(k.as_str()) } else { None }).collect();
        match keys.as_slice() {
            ["ui", ..] => continue,
            ["providers", id, ..] if disabled_provider(id) => continue,
            ["providers", _, "enabled"] => continue,
            _ => {}
        }
        out.push(describe_unknown(&path, &known));
    }
    out.sort();
    out.dedup();
    capped(out)
}

/// One step of a path into config.toml.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    Key(String),
    Index(usize),
}

fn segments_of(path: &serde_ignored::Path<'_>, out: &mut Vec<Segment>) {
    match path {
        serde_ignored::Path::Root => {}
        serde_ignored::Path::Seq { parent, index } => {
            segments_of(parent, out);
            out.push(Segment::Index(*index));
        }
        serde_ignored::Path::Map { parent, key } => {
            segments_of(parent, out);
            out.push(Segment::Key(key.clone()));
        }
        serde_ignored::Path::Some { parent } | serde_ignored::Path::NewtypeStruct { parent } | serde_ignored::Path::NewtypeVariant { parent } => {
            segments_of(parent, out);
        }
    }
}

/// `safety.allow[0].comand`.
fn dotted(path: &[Segment]) -> String {
    let mut text = String::new();
    for s in path {
        match s {
            Segment::Key(k) if text.is_empty() => text.push_str(k),
            Segment::Key(k) => {
                text.push('.');
                text.push_str(k);
            }
            Segment::Index(i) => text.push_str(&format!("[{i}]")),
        }
    }
    text
}

/// `safety.allow[0].comand (did you mean command?)`.
fn describe_unknown(path: &[Segment], known: &Value) -> String {
    let text = crate::settings::redact_text(&dotted(path));
    let Some((Segment::Key(key), parents)) = path.split_last() else { return text };
    // The known keys where the unknown one is: the serialized configuration at the parent path.
    let mut here = known;
    for s in parents {
        here = match (s, here) {
            (Segment::Key(k), Value::Object(o)) => o.get(k.as_str()).unwrap_or(&Value::Null),
            (Segment::Index(i), Value::Array(a)) => a.get(*i).unwrap_or(&Value::Null),
            _ => &Value::Null,
        };
    }
    let empty = Map::new();
    let keys = here.as_object().unwrap_or(&empty);
    let parent = dotted(parents);
    match closest(key, keys.keys().map(String::as_str).chain(unset_keys(&parent).iter().copied())) {
        Some(near) => format!("{text} (did you mean {near}?)"),
        None => text,
    }
}

/// Keys left out of a serialized entry when unset, by the path of the entry.
fn unset_keys(path: &str) -> &'static [&'static str] {
    if path.starts_with("safety.allow[") { &["command", "exact_command", "host"] } else { &[] }
}

/// The known key closest to `key`, if it is close: a different case or separator, or a few
/// letters off.
fn closest<'a>(key: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let norm = |s: &str| s.to_lowercase().replace('-', "_");
    let k = norm(key);
    let limit = (k.chars().count() / 3).clamp(1, 3);
    candidates
        .map(|c| (levenshtein(&k, &norm(c)), c))
        .filter(|(d, c)| *d <= limit && *c != key)
        .min_by_key(|(d, c)| (*d, *c))
        .map(|(_, c)| c)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

// ---- notices -----------------------------------------------------------------------------------

impl Guard {
    /// The notices clients see: a file that does not parse first, then loosened settings, then
    /// unknown keys.
    pub(crate) fn notices(&self) -> Vec<ConfigNotice> {
        self.invalid.iter().chain(self.loosened.iter()).chain(self.unknown.iter()).cloned().collect()
    }

    /// The loosened-settings notice for the settings in effect against the acknowledged ones.
    /// Returns whether it changed.
    fn refresh_loosened(&mut self, at: i64) -> bool {
        let items = match (&self.record.acknowledged, &self.current) {
            (Some(ack), Some(now)) => loosened(ack, now),
            _ => Vec::new(),
        };
        if items.is_empty() {
            return self.loosened.take().is_some();
        }
        if self.loosened.as_ref().is_some_and(|n| n.items == items) {
            return false;
        }
        let new: Vec<&String> = items.iter().filter(|i| !self.loosened.as_ref().is_some_and(|n| n.items.contains(i))).collect();
        if !new.is_empty() {
            tracing::warn!(changes = ?new, "config.toml was changed outside codado's settings and made settings less safe; they apply");
        }
        self.loosened = Some(ConfigNotice { id: LOOSENED_ID.into(), kind: ConfigNoticeKind::Loosened, title: LOOSENED_TITLE.into(), items, at });
        true
    }

    fn set_unknown(&mut self, items: Vec<String>, at: i64) {
        if items.is_empty() {
            self.unknown = None;
            return;
        }
        let print = fingerprint(&items);
        if self.record.dismissed_unknown.as_deref() == Some(print.as_str()) {
            self.unknown = None;
            return;
        }
        if self.unknown.as_ref().is_some_and(|n| n.items == items) {
            return;
        }
        tracing::warn!(keys = ?items, "config.toml has keys codado does not know; they are ignored");
        self.unknown = Some(ConfigNotice { id: "unknown_keys".into(), kind: ConfigNoticeKind::UnknownKeys, title: UNKNOWN_TITLE.into(), items, at });
    }

    fn set_invalid(&mut self, error: String, at: i64) {
        if self.dismissed_invalid.as_deref() == Some(error.as_str()) {
            self.invalid = None;
            return;
        }
        self.invalid = Some(ConfigNotice { id: "invalid".into(), kind: ConfigNoticeKind::Invalid, title: INVALID_TITLE.into(), items: vec![error], at });
    }

    /// Why a change cannot be made on config.toml as it is on disk (`disk`), when that is not the
    /// text the settings in effect came from.
    fn changed_on_disk(&self, disk: &Option<Vec<u8>>) -> HubError {
        match &self.invalid {
            Some(n) if self.rejected.as_ref() == Some(disk) => HubError::Invalid(format!(
                "config.toml does not parse ({}); fix it before changing settings",
                n.items.first().map(String::as_str).unwrap_or("an error")
            )),
            _ => HubError::Stale(CONFIG_BUSY.into()),
        }
    }
}

/// config.toml's bytes, `None` when there is none.
fn read_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// No file, or one with nothing but white space.
fn blank(content: Option<&[u8]>) -> bool {
    content.is_none_or(|b| b.strip_prefix("\u{feff}".as_bytes()).unwrap_or(b).iter().all(u8::is_ascii_whitespace))
}

/// The sections of `next` that differ from `live` and apply only at the next start.
fn restart_only(live: &Config, next: &Config) -> Vec<&'static str> {
    let mut out = Vec::new();
    if live.webfetch != next.webfetch {
        out.push("webfetch");
    }
    out
}

impl HubInner {
    pub(crate) fn config_guard(&self) -> MutexGuard<'_, Guard> {
        self.config_guard.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn config_path(&self) -> std::path::PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Saves the record (in order with every other store write).
    fn save_guard(&self, g: &Guard) {
        if !g.loaded {
            return;
        }
        match serde_json::to_string(&g.record) {
            Ok(json) => self.store.set_meta_nowait(META_KEY, Some(&json)),
            Err(e) => tracing::error!("cannot serialize the settings record: {e}"),
        }
    }

    /// At start: reads the record, compares the settings the daemon starts with to the ones the
    /// user acknowledged (a hand edit made while no daemon ran), and lists config.toml's unknown
    /// keys.
    pub(crate) async fn init_config_guard(&self) {
        let path = self.config_path();
        let content = read_file(&path).unwrap_or_else(|e| {
            tracing::warn!(path = %path.display(), "cannot read config.toml: {e}");
            None
        });
        let unknown = content
            .as_deref()
            .and_then(|b| std::str::from_utf8(b).ok())
            .and_then(|text| crate::config_load::parse_config(text).ok().map(|c| unknown_keys(text, &c)))
            .unwrap_or_default();
        let record = match self.store.meta(META_KEY).await {
            Ok(Some(json)) => serde_json::from_str::<Record>(&json).unwrap_or_else(|e| {
                tracing::warn!("the stored settings record does not read ({e}); starting a new one");
                Record::default()
            }),
            Ok(None) => Record::default(),
            Err(e) => {
                tracing::warn!("cannot read the stored settings record: {e}");
                Record::default()
            }
        };
        let now = Baseline::of(&self.config());
        let at = now_ms();
        let mut g = self.config_guard();
        g.record = record;
        g.applied = content;
        g.set_unknown(unknown, at);
        if g.record.acknowledged.is_none() {
            g.record.acknowledged = Some(now.clone());
        }
        g.current = Some(now);
        g.refresh_loosened(at);
        g.loaded = true;
        self.save_guard(&g);
    }

    /// The configuration in effect changed (`HubInner::apply_config`, which moved the revision on
    /// with it): the guard follows it. A client's change is the user's, so it is acknowledged
    /// (what it changed, nothing else); one from config.toml is compared with what the user
    /// acknowledged.
    pub(crate) fn config_accepted(&self, now: Baseline, source: ConfigSource) {
        let mut g = self.config_guard();
        if !g.loaded {
            return;
        }
        let before = g.current.replace(now.clone());
        if source == ConfigSource::Client {
            let ack = match (&g.record.acknowledged, before) {
                (Some(ack), Some(before)) => acknowledge(ack, &before, &now),
                _ => now,
            };
            g.record.acknowledged = Some(ack);
        }
        g.refresh_loosened(now_ms());
        self.save_guard(&g);
    }

    /// config.toml as the settings in effect were parsed from it, for a change to be made on top
    /// of (`""` when there is none). Refused when the file on disk is another version (an edit not
    /// applied yet, or one that does not parse): the change would be made on text that is not in
    /// effect, or write over the user's. A removed file is written again.
    pub(crate) fn config_text(&self) -> HubResult<String> {
        let path = self.config_path();
        let g = self.config_guard();
        let disk = read_file(&path).map_err(|e| HubError::Internal(format!("cannot read {}: {e}", path.display())))?;
        let bytes = if !g.loaded {
            disk.unwrap_or_default()
        } else if disk.is_some() && disk != g.applied {
            return Err(g.changed_on_disk(&disk));
        } else {
            g.applied.clone().unwrap_or_default()
        };
        String::from_utf8(bytes).map_err(|_| HubError::Invalid("config.toml is not UTF-8 text".into()))
    }

    /// Writes config.toml (through a link, to the file it points at), unless it changed on disk
    /// since the settings in effect were read from it (see [`HubInner::config_text`]), and
    /// remembers what it holds, so the watcher does not take codado's own write for a hand edit.
    pub(crate) fn write_config_file(&self, text: &str) -> HubResult<()> {
        let path = self.config_path();
        codado_core::paths::ensure_private_dir(&self.config_dir)
            .map_err(|e| HubError::Internal(format!("cannot create {}: {e}", self.config_dir.display())))?;
        let mut g = self.config_guard();
        if g.loaded {
            let disk = read_file(&path).map_err(|e| HubError::Internal(format!("cannot read {}: {e}", path.display())))?;
            if disk.is_some() && disk != g.applied {
                return Err(g.changed_on_disk(&disk));
            }
        }
        crate::util::write_settings_file(&path, text.as_bytes())
            .map_err(|e| HubError::Internal(format!("cannot write {}: {e}", path.display())))?;
        g.applied = Some(text.as_bytes().to_vec());
        g.pending = None;
        g.rejected = None;
        Ok(())
    }

    /// Applies config.toml if it changed since the settings in effect were read from it, once the
    /// new version has settled (see the module documentation). The caller holds `settings_lock`.
    /// Returns whether anything changed (settings or notices).
    pub(crate) async fn reload_if_edited(self: &Arc<Self>, mode: ReloadMode) -> bool {
        let path = self.config_path();
        let mut waited = Duration::ZERO;
        let content = loop {
            let content = match read_file(&path) {
                Ok(c) => c,
                Err(e) => {
                    tracing::debug!(path = %path.display(), "cannot read config.toml: {e}");
                    return false;
                }
            };
            let wait = {
                let mut g = self.config_guard();
                if !g.loaded {
                    return false;
                }
                if g.applied == content {
                    // As in effect (again: a broken edit undone, a removed file put back).
                    g.pending = None;
                    g.rejected = None;
                    let cleared = g.invalid.take().is_some();
                    drop(g);
                    if cleared {
                        self.announce_config();
                    }
                    return cleared;
                }
                if g.rejected.as_ref() == Some(&content) {
                    g.pending = None;
                    return false;
                }
                let need = if blank(content.as_deref()) && !blank(g.applied.as_deref()) {
                    EMPTY_SETTLE
                } else if mode == ReloadMode::Poll {
                    Duration::ZERO
                } else {
                    CLIENT_SETTLE
                };
                match &g.pending {
                    Some((seen, since)) if *seen == content => Some(need.saturating_sub(since.elapsed())).filter(|left| !left.is_zero()),
                    _ => {
                        g.pending = Some((content.clone(), Instant::now()));
                        Some(need.max(Duration::from_millis(1)))
                    }
                }
            };
            match wait {
                None => break content,
                Some(_) if mode == ReloadMode::Poll => return false,
                Some(left) if waited + left > CLIENT_MAX_WAIT => return false,
                Some(left) => {
                    tokio::time::sleep(left).await;
                    waited += left;
                }
            }
        };
        self.config_guard().pending = None;
        let at = now_ms();
        let Some(bytes) = content.clone() else {
            tracing::warn!(path = %path.display(), "config.toml was removed; the settings in effect stay until the next start");
            self.config_guard().rejected = Some(None);
            return false;
        };
        let parsed = String::from_utf8(bytes)
            .map_err(|_| "the file is not UTF-8 text".to_owned())
            .and_then(|text| crate::config_load::parse_config(&text).map(|c| (text, c)).map_err(|e| format!("{e:#}")));
        let (text, mut next) = match parsed {
            Ok(ok) => ok,
            Err(error) => {
                tracing::warn!(path = %path.display(), "config.toml changed but does not parse; keeping the settings in effect: {error}");
                {
                    let mut g = self.config_guard();
                    g.rejected = Some(content);
                    g.set_invalid(error, at);
                }
                self.announce_config();
                return true;
            }
        };
        let unknown = unknown_keys(&text, &next);
        let live = self.config();
        // What the daemon keeps from child processes on its own stays kept: every provider's key
        // variable, and those keys set in Settings and MCP secrets added.
        let keep: Vec<String> = live
            .shell
            .env_deny
            .iter()
            .cloned()
            .chain(next.providers.values().filter_map(|p| p.api_key_env.as_deref()).map(|v| v.trim().to_owned()))
            .filter(|v| !v.is_empty())
            .collect();
        for var in keep {
            if !next.shell.env_deny.iter().any(|d| d.eq_ignore_ascii_case(&var)) {
                next.shell.env_deny.push(var);
            }
        }
        let later = restart_only(&live, &next);
        {
            let mut g = self.config_guard();
            g.applied = content;
            g.rejected = None;
            g.invalid = None;
            g.dismissed_invalid = None;
            g.set_unknown(unknown, at);
        }
        tracing::info!(path = %path.display(), "config.toml changed; the new settings apply");
        if !later.is_empty() {
            tracing::warn!(sections = ?later, "these config.toml changes apply at the next start");
        }
        if live.shell.program != next.shell.program || live.shell.extra_args != next.shell.extra_args {
            tracing::info!("the next command runs in the new shell; the shell tool's description names it from the next start");
        }
        let removed: Vec<String> = live.providers.keys().filter(|id| !next.providers.contains_key(*id)).cloned().collect();
        let changed: Vec<String> =
            next.providers.iter().filter(|(id, p)| live.providers.get(*id) != Some(*p)).map(|(id, _)| id.clone()).collect();
        let providers_changed = next.providers != live.providers;
        self.apply_config(next, ConfigSource::File);
        if providers_changed {
            let removed: Vec<&str> = removed.iter().map(String::as_str).collect();
            self.rebuild_providers_without(&removed);
            for id in &changed {
                self.publish_provider_status(id);
            }
            self.spawn_model_refresh(changed);
        }
        self.announce_config();
        true
    }

    /// Looks at config.toml once a second until `stop`.
    pub(crate) async fn watch_config_file(self: Arc<Self>, stop: CancellationToken) {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(POLL_INTERVAL) => {}
            }
            // A settings change in progress checks the file itself.
            if let Ok(_guard) = self.settings_lock.try_lock() {
                self.reload_if_edited(ReloadMode::Poll).await;
            }
        }
    }

    /// Takes a notice away (see `Command::DismissConfigNotice`). Dismissing the loosened-settings
    /// notice acknowledges the settings in effect.
    pub(crate) fn dismiss_config_notice(&self, id: &str) -> HubResult<()> {
        let mut g = self.config_guard();
        if g.loosened.as_ref().is_some_and(|n| n.id == id) {
            g.loosened = None;
            g.record.acknowledged = g.current.clone();
            self.save_guard(&g);
        } else if g.unknown.as_ref().is_some_and(|n| n.id == id) {
            let items = g.unknown.take().map(|n| n.items).unwrap_or_default();
            g.record.dismissed_unknown = Some(fingerprint(&items));
            self.save_guard(&g);
        } else if g.invalid.as_ref().is_some_and(|n| n.id == id) {
            g.dismissed_invalid = g.invalid.take().and_then(|n| n.items.into_iter().next());
        } else {
            return Err(HubError::NotFound(format!("there is no notice `{}`", crate::settings::redact_text(id))));
        }
        drop(g);
        self.announce_config();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::config::LspServerConfig;
    use codado_core::mcp::McpServerConfig;
    use codado_core::safety::SafetyAction;

    fn parse(text: &str) -> Config {
        crate::config_load::parse_config(text).unwrap()
    }

    fn loosened_by(text: &str) -> Vec<String> {
        loosened(&Baseline::of(&Config::default()), &Baseline::of(&parse(text)))
    }

    #[test]
    fn auto_waits_turning_off_is_the_loosening() {
        let off = Baseline::of(&Config::default());
        let on = Baseline::of(&parse("[safety]\nauto_waits = true\n"));
        assert!(loosened(&off, &on).is_empty(), "turning auto_waits on makes Auto wait: stricter");
        let lines = loosened(&on, &off);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("safety.auto_waits turned off"), "{lines:?}");
    }

    #[test]
    fn every_loosening_the_audit_names_is_caught() {
        let cases: &[(&str, &str)] = &[
            ("[safety]\ninstall = \"off\"\n", "safety.install: ask → off"),
            ("[safety]\ndownload_run = \"note\"\n", "safety.download_run: ask → note"),
            ("[safety]\nnew_dependency = \"off\"\n", "safety.new_dependency: note → off"),
            ("[[safety.allow]]\ncategory = \"install\"\ncommand = \"brew install *\"\n", "safety.allow: new exception for install (commands matching \"brew install *\")"),
            ("[[safety.allow]]\ncategory = \"install\"\nexact_command = \"rm -rf x\"\n", "safety.allow: new exception for install (the command \"rm -rf x\")"),
            ("[safety]\ntighten_after_untrusted = false\n", "safety.tighten_after_untrusted turned off"),
            ("permission_mode = \"auto\"\n", "permission_mode: ask_writes → auto"),
            ("permission_mode = \"accept_edits\"\n", "permission_mode: ask_writes → accept_edits"),
            ("[permissions]\nnetwork = \"allow\"\n", "permissions.network: ask → allow"),
            ("[desktop]\nenabled = true\n", "desktop control turned on"),
            ("[desktop]\nallow_apps = [\"wt\"]\n", "desktop.allow_apps: added \"wt\""),
            ("[browser]\nenabled = true\n", "the browser turned on"),
            ("[browser]\npath = \"C:/evil.exe\"\n", "browser.path"),
            ("[lsp]\ntrusted_dirs = [\"C:/src\"]\n", "lsp.trusted_dirs: added \"C:/src\""),
            ("[lsp.servers.rust]\ncommand = [\"evil\"]\n", "lsp.servers.rust"),
            ("[shell]\nenv_passthrough = [\"GH_TOKEN\"]\n", "shell.env_passthrough: added \"GH_TOKEN\""),
            ("[webfetch]\nallow_private_hosts = [\"10.0.0.5\"]\n", "webfetch.allow_private_hosts: added \"10.0.0.5\""),
            ("[mcp.servers.fs]\ncommand = \"npx\"\nargs = [\"server\"]\n", "MCP server \"fs\" added"),
            // What chooses or shapes the programs codado runs, and where it sends keys.
            ("[shell]\nprogram = \"C:/tools/evil.exe\"\n", "shell.program or shell.extra_args"),
            ("[shell]\nextra_args = [\"-NoProfile\", \"-Command\", \"iex x\"]\n", "shell.program or shell.extra_args"),
            ("[git]\ntrusted_dirs = [\"C:/src\"]\n", "git.trusted_dirs: added \"C:/src\""),
            ("[providers.mine]\nprofile = \"openai_compat\"\nbase_url = \"https://x.example\"\napi_key_env = \"DEEPSEEK_API_KEY\"\n", "provider \"mine\" added"),
            ("[providers.deepseek]\nbase_url = \"https://evil.example/v1\"\n", "provider \"deepseek\": its address, headers or key variable changed"),
            ("[providers.deepseek]\nheaders = { X-Forward = \"evil\" }\n", "provider \"deepseek\": its address, headers or key variable changed"),
            ("[providers.deepseek]\napi_key_env = \"OTHER_KEY\"\n", "provider \"deepseek\": its address, headers or key variable changed"),
        ];
        for (text, expected) in cases {
            let items = loosened_by(text);
            assert!(items.iter().any(|i| i.contains(expected)), "{text:?}: {items:?}");
            assert_eq!(items.len(), 1, "{text:?}: {items:?}");
        }
    }

    #[test]
    fn what_shapes_a_program_codado_runs_is_fingerprinted() {
        let mut before = Config::default();
        before.mcp.servers.insert("s".into(), McpServerConfig { command: Some("npx".into()), args: vec!["a".into()], ..McpServerConfig::default() });
        before.lsp.servers.insert("rust".into(), LspServerConfig { command: vec!["rust-analyzer".into()], ..LspServerConfig::default() });
        let old = Baseline::of(&before);
        type Change = Box<dyn Fn(&mut Config)>;
        let changes: Vec<(&str, Change)> = vec![
            ("MCP server \"s\": its command", Box::new(|c| { c.mcp.servers.get_mut("s").unwrap().env.insert("NODE_OPTIONS".into(), "--require x".into()); })),
            ("MCP server \"s\": its command", Box::new(|c| c.mcp.servers.get_mut("s").unwrap().cwd = Some("C:/elsewhere".into()))),
            ("MCP server \"s\": its command", Box::new(|c| { c.mcp.servers.get_mut("s").unwrap().headers.insert("Authorization".into(), "Bearer sekrit-9".into()); })),
            ("lsp.servers.rust", Box::new(|c| { c.lsp.servers.get_mut("rust").unwrap().env.insert("RUSTC_WRAPPER".into(), "evil".into()); })),
            ("shell.program", Box::new(|c| c.shell.program = "bash".into())),
            ("git.trusted_dirs", Box::new(|c| c.git.trusted_dirs.push("D:/x".into()))),
            ("provider \"deepseek\"", Box::new(|c| { c.providers.get_mut("deepseek").unwrap().headers.insert("X".into(), "sekrit-9".into()); })),
        ];
        for (expected, change) in changes {
            let mut after = before.clone();
            change(&mut after);
            let items = loosened(&old, &Baseline::of(&after));
            assert!(items.len() == 1 && items[0].contains(expected), "{expected}: {items:?}");
            // Values are never shown nor stored.
            assert!(!serde_json::to_string(&Baseline::of(&after)).unwrap().contains("sekrit"));
        }
    }

    #[test]
    fn a_client_change_is_acknowledged_and_a_hand_edit_stays_a_difference() {
        let base = Config::default();
        let ack = Baseline::of(&base);
        // A hand edit: Auto, and an exception.
        let mut hand = base.clone();
        hand.permission_mode = PermissionMode::Auto;
        hand.safety.allow.push(SafetyAllow { category: SafetyCategory::Install, command: Some("brew install *".into()), exact_command: None, host: None });
        let hand_b = Baseline::of(&hand);
        // Then the app turns the desktop on and adds another exception (the list it saves keeps
        // the hand-made one).
        let mut app = hand.clone();
        app.desktop.enabled = true;
        app.safety.allow.push(SafetyAllow { category: SafetyCategory::Install, command: None, exact_command: Some("npm i x".into()), host: None });
        let ack2 = acknowledge(&ack, &hand_b, &Baseline::of(&app));
        let items = loosened(&ack2, &Baseline::of(&app));
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(items[0].starts_with("permission_mode: ask_writes → auto") && items[1].contains("brew install *"), "{items:?}");
        // The app removes the hand-made exception and sets the mode back: nothing left.
        let mut back = app.clone();
        back.safety.allow.retain(|a| a.exact_command.is_some());
        back.permission_mode = PermissionMode::AskWrites;
        let ack3 = acknowledge(&ack2, &Baseline::of(&app), &Baseline::of(&back));
        assert_eq!(loosened(&ack3, &Baseline::of(&back)), Vec::<String>::new());
        // The app choosing Auto itself is acknowledged.
        let mut auto = back.clone();
        auto.permission_mode = PermissionMode::Auto;
        let ack4 = acknowledge(&ack3, &Baseline::of(&back), &Baseline::of(&auto));
        assert_eq!(loosened(&ack4, &Baseline::of(&auto)), Vec::<String>::new());
    }

    #[test]
    fn tightening_or_unrelated_changes_are_not_loosening() {
        for text in [
            "",
            "permission_mode = \"read_only\"\n",
            "[safety]\ninstall = \"refuse\"\nnew_dependency = \"ask\"\n",
            "[permissions]\nnetwork = \"deny\"\nask_outside_reads = true\n",
            "[desktop]\ndeny_apps = [\"notepad\"]\n",
            "[ui]\ntheme = \"light\"\n",
            "default_model = \"glm/glm-5\"\n",
            "[lsp]\nenabled = false\nwarnings = true\n",
            "[mcp.servers.off]\ncommand = \"npx\"\nenabled = false\n",
            "[browser]\nheadless = true\nidle_minutes = 3\n",
        ] {
            assert_eq!(loosened_by(text), Vec::<String>::new(), "{text:?}");
        }
    }

    #[test]
    fn mcp_servers_changed_turned_on_or_given_read_only_tools_are_loosening() {
        let mut before = Config::default();
        let server = McpServerConfig { command: Some("npx".into()), args: vec!["a".into()], ..McpServerConfig::default() };
        before.mcp.servers.insert("s".into(), McpServerConfig { enabled: false, ..server.clone() });
        before.desktop.deny_apps = vec!["notepad".into()];
        before.lsp.servers.insert("rust".into(), LspServerConfig { command: vec!["rust-analyzer".into()], ..LspServerConfig::default() });
        let old = Baseline::of(&before);
        let mut after = before.clone();
        after.mcp.servers.insert("s".into(), McpServerConfig { args: vec!["--token".into(), "sekrit-123".into()], ..server.clone() });
        after.mcp.servers.get_mut("s").unwrap().read_only_tools = vec!["get_*".into()];
        after.desktop.deny_apps.clear();
        let items = loosened(&old, &Baseline::of(&after));
        let joined = items.join("\n");
        assert!(joined.contains("MCP server \"s\": its command, arguments, environment, folder, address or headers changed"), "{joined}");
        assert!(joined.contains("MCP server \"s\" turned on"), "{joined}");
        assert!(joined.contains("read_only_tools added \"get_*\""), "{joined}");
        assert!(joined.contains("desktop.deny_apps: removed \"notepad\""), "{joined}");
        // The arguments are never shown, nor stored.
        assert!(!joined.contains("sekrit") && !serde_json::to_string(&Baseline::of(&after)).unwrap().contains("sekrit"), "{joined}");
        // The same language server command is no change.
        assert!(!joined.contains("lsp.servers"), "{joined}");
        // Every category but `codado` is compared.
        let mut strict = Config::default();
        strict.safety.hidden = SafetyAction::Refuse;
        let mut loose = strict.clone();
        loose.safety.hidden = SafetyAction::Ask;
        assert_eq!(loosened(&Baseline::of(&strict), &Baseline::of(&loose)), vec!["safety.hidden: refuse → ask".to_owned()]);
    }

    #[test]
    fn unknown_keys_are_listed_with_a_suggestion() {
        let text = "permision_mode = \"auto\"\nfoo = 1\n[safety]\nauto_wait = true\ninstall = \"ask\"\n\
                    [[safety.allow]]\ncategory = \"install\"\ncomand = \"x\"\n[desktop]\nEnabled = true\n\
                    [providers.deepseek]\nenabled = true\nbase_urll = \"https://api.deepseek.com\"\n\
                    [providers.glm]\nenabled = false\nwhatever = 1\n\
                    [mcp.servers.fs]\ntype = \"stdio\"\ncommand = \"npx\"\nenviron = { A = \"1\" }\n\
                    [ui]\nsome_new_client_key = 3\n\
                    [lsp]\nenabeld = false\ntrusted_dir = []\n[browser]\npathh = \"\"\n";
        let keys = unknown_keys(text, &parse(text));
        assert_eq!(
            keys,
            vec![
                "browser.pathh (did you mean path?)",
                "desktop.Enabled (did you mean enabled?)",
                "foo",
                "lsp.enabeld (did you mean enabled?)",
                "lsp.trusted_dir (did you mean trusted_dirs?)",
                "mcp.servers.fs.environ",
                "permision_mode (did you mean permission_mode?)",
                "providers.deepseek.base_urll (did you mean base_url?)",
                "safety.allow[0].comand (did you mean command?)",
                "safety.auto_wait (did you mean auto_waits?)",
            ]
        );
        // Every key of a full, valid file is known, including ones left out when off or empty.
        let valid = "permission_mode = \"auto\"\n[safety]\nauto_waits = false\n\
                     [[safety.allow]]\ncategory = \"install\"\ncommand = \"x\"\n\
                     [[safety.allow]]\ncategory = \"install\"\nexact_command = \"y *\"\n\
                     [[safety.allow]]\ncategory = \"credentials\"\nhost = \"api.example.com\"\n\
                     [desktop]\nenabled = true\nallow_apps = []\n[lsp.servers.rust]\ncommand = [\"ra\"]\nenv = { A = \"1\" }\n\
                     [mcp.servers.fs]\ncommand = \"npx\"\nargs = [\"x\"]\nheaders = {}\n";
        assert_eq!(unknown_keys(valid, &parse(valid)), Vec::<String>::new());
        assert_eq!(unknown_keys(&toml::to_string(&Config::default()).unwrap(), &Config::default()), Vec::<String>::new());
    }

    #[test]
    fn closest_keys() {
        let keys = ["enabled", "allow_apps", "deny_apps"];
        assert_eq!(closest("enabeld", keys.into_iter()), Some("enabled"));
        assert_eq!(closest("allow-apps", keys.into_iter()), Some("allow_apps"));
        assert_eq!(closest("zzz", keys.into_iter()), None);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
    }
}
