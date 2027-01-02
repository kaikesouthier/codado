//! The settings commands: `get_config`, `update_config`, `set_api_key`, `test_provider`,
//! `list_provider_presets`, `add_provider`, `update_provider`, `remove_provider`,
//! `list_search_engines`, `set_search_key`, `test_search_engine`.
//!
//! Security rules (docs/desktop/PROTOCOL_ADDITIONS.md, "Security rules for these commands"):
//! - `update_config` accepts only an allowlist of fields; everything that decides where a
//!   credential is sent (`base_url`, `headers`, `api_key_env`, `api_key`), which program runs
//!   (`shell.*`), the limits, and the set of providers needs a hand edit of config.toml
//!   (`forbidden_field` otherwise), or the provider commands below with their own rules.
//! - `set_api_key` validates the key (8-512 printable ASCII characters, no whitespace, so nothing
//!   can be injected into `.env`), writes `<config_dir>/.env` atomically and owner-only, and keeps
//!   the key in an in-memory map handed to the provider: it never enters the process
//!   environment, so no child process can inherit it, and it is never sent back, logged or put in
//!   an event (only `"…"` + its last four characters).
//! - The view of the configuration clients get ([`ConfigView`]) has no key, no header value and no
//!   credential in a URL.
//! - `add_provider` only creates entries: an existing provider is never changed, so no key already
//!   configured can be sent to a new address. The address must be `https://`, or plain `http://`
//!   on this computer or the local network; never a cloud metadata service, a link-local,
//!   unspecified or multicast address (whatever the scheme), a user name, password, query or
//!   fragment. The entry always names its own key variable in `api_key_env` (see
//!   [`new_key_var`]): a key already in the environment is used only when it sits in the preset's
//!   conventional variable and the entry uses the preset's own address; any other entry gets a
//!   variable no provider reads, `.env` does not define and the environment does not hold, so
//!   nothing already there can reach it. The key goes to `.env` exactly as with `set_api_key`,
//!   and the connection is tested before anything is written (unless `force`). `remove_provider`
//!   refuses the provider of the default model, removes from `.env` only a variable no other
//!   provider reads, masks a value codado loaded from it at start-up, and pins the variable of a
//!   provider whose fallback would otherwise change.
//! - `update_provider` changes an existing entry's address, extra headers and model-list
//!   settings, under the same address rules. Nothing a provider has reaches a different origin
//!   (scheme, host or port): there it gets a new key variable picked as for `add_provider` (so
//!   only the key pasted with the change, or the preset's or built-in provider's own variable on
//!   that service's own address, can be read), the in-memory key is dropped, a header keeps its
//!   value only when the same command sends it again, and an entry with a literal `api_key` in
//!   config.toml cannot move. A changed connection is tested before anything is written (unless
//!   `force`).
//! - `set_search_key` stores a search engine's key the way `set_api_key` stores a provider's, in the
//!   engine's own variable (`codado_tools::SearchEngine::key_var`). A key only ever goes to its engine's
//!   fixed address. DeepSeek search borrows the key of a provider on DeepSeek's own address and has no
//!   key of its own here, so a key made for a proxy or another service never goes to DeepSeek.
//!   `update_config` may change `[search]` field by field ([`check_search_patch`]); `searxng_url`
//!   follows the address rules of `add_provider`.
//! - Every write to config.toml edits the document in place (`toml_edit`): comments, key order
//!   and everything outside the edited keys stay as the user wrote them, and only the
//!   `[providers.<id>]` entries concerned change. The built-in providers are never copied into
//!   the file (`config_load::parse_config` adds them); one the user removes stays out as
//!   `enabled = false`.

use crate::config_load;
use crate::hub::{HubError, HubInner, HubResult};
use crate::util;
use codado_core::config::{Config, ConfigView, KeyStatus, ProviderConfig, strip_url_credentials};
use codado_core::config::ProfileKind;
use codado_core::protocol::{
    AddProviderResult, ListSearchEnginesResult, ProviderEdit, ProviderPreset, SetApiKeyResult, SetSearchKeyResult, TestProviderResult, TestSearchEngineResult,
    UpdateProviderResult,
};
use codado_tools::{SearchEndpoints, SearchEngine, SearchKey};
use toml_edit::{DocumentMut, Item, TableLike};
use codado_provider::presets::{self, Preset};
use codado_provider::profile::ProviderProfile;
use codado_provider::{OpenAiCompatProvider, Provider, ProviderError, ProviderRegistry};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long `test_provider` waits for the provider's model list.
pub(crate) const TEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Shortest and longest key `set_api_key` accepts.
pub(crate) const MIN_KEY_CHARS: usize = 8;
pub(crate) const MAX_KEY_CHARS: usize = 512;
/// What a provider whose key was removed at run time reads its key from: a name nothing sets, so
/// the value codado loaded from `.env` at start-up (still in the process environment, which the
/// daemon never edits after start-up) is not used.
const REMOVED_KEY_VAR: &str = "CODADO_REMOVED_API_KEY";
/// DeepSeek's own address: only a provider that talks to it lends its key to DeepSeek search.
const DEEPSEEK_ADDRESS: &str = "https://api.deepseek.com";

/// Fields of `update_config` a provider entry may change.
const PROVIDER_FIELDS: &[&str] = &["model_filter", "curate_models", "discover_models", "context_sizes"];
/// Top-level fields `update_config` may change (`ui` with everything below it).
const TOP_FIELDS: &[&str] = &["ui", "default_model", "default_effort", "agent_models", "permission_mode", "resume_on_start", "quick_reply", "providers", "search", "desktop", "browser", "safety", "lsp", "memory"];
/// Fields of `[safety]` `update_config` may change: the user's own Settings › Safety. Only a
/// client of the daemon sends `update_config`; no tool can, and config.toml itself is one of
/// codado's own files, which the safety limits never let the agent change.
const SAFETY_FIELDS: &[&str] =
    &["download_run", "install", "new_dependency", "persistence", "weakening", "credentials", "hidden", "auto_waits", "tighten_after_untrusted", "allow"];
/// The keys of one `safety.allow` exception.
const SAFETY_ALLOW_FIELDS: &[&str] = &["category", "command", "exact_command", "host"];
/// The most exceptions `[safety] allow` may hold.
const MAX_SAFETY_EXCEPTIONS: usize = 200;
/// Fields of `[search]` `update_config` may change (all of them; they are checked one by one).
const SEARCH_FIELDS: &[&str] = &["mode", "order", "disabled", "max_results", "cache_minutes", "searxng_url"];
/// The most `[search] max_results` and `cache_minutes` may be.
const MAX_SEARCH_RESULTS: u64 = 30;
const MAX_SEARCH_CACHE_MINUTES: u64 = 24 * 60;
/// Fields of `[lsp]` `update_config` may change: the switches and the trusted folders. Which
/// server runs, with what environment, stays for config.toml by hand.
const LSP_FIELDS: &[&str] = &["enabled", "warnings", "trusted_dirs"];
/// The most folders `lsp.trusted_dirs` may list.
const MAX_LSP_TRUSTED_DIRS: usize = 200;

/// A key set or removed with `set_api_key` while the daemon runs, for one provider. `Debug` never
/// shows the key.
#[derive(Clone, PartialEq)]
pub(crate) enum KeyOverride {
    Set(String),
    /// Removed: a value codado loaded from `.env` at start-up must not be used any more.
    Removed,
}

impl std::fmt::Debug for KeyOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Set(_) => "Set(<redacted>)",
            Self::Removed => "Removed",
        })
    }
}

/// The in-memory keys (`set_api_key`), by provider id, handed to providers when they are built.
/// Never in the process environment. Keyed by provider, not by variable: a key set for one
/// provider never reaches another one, whatever variable they read.
#[derive(Default)]
pub(crate) struct Secrets {
    map: Mutex<HashMap<String, KeyOverride>>,
}

impl Secrets {
    fn get(&self, provider: &str) -> Option<KeyOverride> {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.get(provider).cloned()
    }

    fn set(&self, provider: &str, value: Option<KeyOverride>) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        match value {
            Some(v) => map.insert(provider.to_owned(), v),
            None => map.remove(provider),
        };
    }
}

/// Environment variable names are case-insensitive on Windows.
fn same_var(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

fn env_value(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|v| !v.trim().is_empty())
}

/// `api_key_env` when it names a variable.
fn named_var(cfg: &ProviderConfig) -> Option<&str> {
    cfg.api_key_env.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// `<ID>_API_KEY` (anything but ASCII letters and digits becomes `_`).
fn id_var(id: &str) -> String {
    let upper: String = id.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    format!("{upper}_API_KEY")
}

/// Whether a provider entry names `var` in `api_key_env`, or reads it as its profile's default.
fn claims_var(cfg: &ProviderConfig, var: &str) -> bool {
    match named_var(cfg) {
        Some(v) => same_var(v, var),
        None => ProviderProfile::for_config(cfg).default_api_key_env.is_some_and(|d| same_var(d, var)),
    }
}

/// The variable a provider's key lives in: `api_key_env`, else the profile's default variable,
/// else `<ID>_API_KEY`.
///
/// A profile's default variable belongs to one provider: when another entry of `providers` also
/// names it or reads it as its default (two providers of the same profile), a provider without
/// its own `api_key_env` uses `<ID>_API_KEY` instead, unless that is the default itself (the
/// `deepseek` entry keeps `DEEPSEEK_API_KEY`). So a key set for one provider never changes
/// another's, neither now nor after a restart.
pub(crate) fn key_var(id: &str, cfg: &ProviderConfig, providers: &BTreeMap<String, ProviderConfig>) -> String {
    if let Some(v) = named_var(cfg) {
        return v.to_owned();
    }
    let own = id_var(id);
    let Some(default) = ProviderProfile::for_config(cfg).default_api_key_env else { return own };
    let shared = providers.iter().any(|(other, c)| other != id && claims_var(c, default));
    if shared && !same_var(&own, default) { own } else { default.to_owned() }
}

/// The key a provider uses: `api_key` from config.toml (the user's own setting, which nothing set
/// at run time replaces), else the key `set_api_key` gave this provider, else its variable (see
/// [`key_var`]).
pub(crate) fn resolve_key(
    id: &str,
    cfg: &ProviderConfig,
    providers: &BTreeMap<String, ProviderConfig>,
    secrets: &Secrets,
) -> Option<String> {
    if let Some(k) = cfg.api_key.clone().filter(|k| !k.trim().is_empty()) {
        return Some(k);
    }
    match secrets.get(id) {
        Some(KeyOverride::Set(k)) => Some(k),
        Some(KeyOverride::Removed) => None,
        None => env_value(&key_var(id, cfg, providers)),
    }
}

/// The provider entry as the provider gets it: the resolved key in `api_key` (in memory only),
/// and the variable it may read itself in `api_key_env`.
fn effective_provider(
    id: &str,
    cfg: &ProviderConfig,
    providers: &BTreeMap<String, ProviderConfig>,
    secrets: &Secrets,
) -> ProviderConfig {
    let mut out = cfg.clone();
    let var = key_var(id, cfg, providers);
    let profile = ProviderProfile::for_config(cfg);
    // A provider moved off its profile's shared default must not fall back to it on its own.
    if named_var(cfg).is_none() && profile.default_api_key_env.is_some_and(|d| !same_var(d, &var)) {
        out.api_key_env = Some(var);
    }
    match resolve_key(id, cfg, providers, secrets) {
        Some(key) => out.api_key = Some(key),
        None => {
            out.api_key = None;
            if !profile.requires_api_key && profile.default_api_key_env.is_none() {
                // A provider that needs no key works without one. The variable it names is only
                // where a key would be stored (`add_provider` names one for every entry), and an
                // empty one must not make a local server fail with "no API key".
                out.api_key_env = None;
            } else if matches!(secrets.get(id), Some(KeyOverride::Removed)) {
                out.api_key_env = Some(REMOVED_KEY_VAR.to_owned());
            }
        }
    }
    out
}

/// One provider per `[providers.*]` entry, each with its resolved key. Returns the registry and,
/// per provider that could not be built, why.
pub(crate) fn build_registry(config: &Config, secrets: &Secrets) -> (ProviderRegistry, BTreeMap<String, String>) {
    let mut effective = config.clone();
    for (id, p) in effective.providers.iter_mut() {
        *p = effective_provider(id, p, &config.providers, secrets);
    }
    let (registry, warnings) = ProviderRegistry::from_config(&effective);
    let mut failed = BTreeMap::new();
    for id in config.providers.keys() {
        if registry.get(id).is_none() {
            let prefix = format!("provider {id} skipped: ");
            let why = warnings
                .iter()
                .find_map(|w| w.strip_prefix(&prefix))
                .map(redact_text)
                .unwrap_or_else(|| "the provider could not be built from its configuration".to_owned());
            failed.insert(id.clone(), why);
        }
    }
    for w in &warnings {
        tracing::warn!("provider configuration: {w}");
    }
    (registry, failed)
}

/// The view of `config` clients get.
pub(crate) fn config_view(config: &Config, secrets: &Secrets) -> ConfigView {
    ConfigView::new(config, |id, p| KeyStatus::of(resolve_key(id, p, &config.providers, secrets).as_deref()))
}

/// Text a provider or server sent, made fit for a client: no control characters, no credentials
/// in URLs, at most 300 characters.
pub(crate) fn redact_text(text: &str) -> String {
    const MAX: usize = 300;
    let words: Vec<String> = text
        .split(' ')
        .map(|w| if w.contains("://") { strip_url_credentials(w) } else { w.to_owned() })
        .collect();
    let joined = words.join(" ");
    let clean: String = joined.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let clean = clean.trim();
    match clean.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", &clean[..cut]),
        None => clean.to_owned(),
    }
}

/// [`redact_text`] for a provider error, with the provider's own key masked in case a server
/// echoed it.
pub(crate) fn redact_error(e: &ProviderError, key: Option<&str>) -> String {
    let mut text = e.to_string();
    if let Some(k) = key.filter(|k| k.len() >= 4) {
        text = text.replace(k, "<redacted>");
    }
    redact_text(&text)
}

// ---- update_config ---------------------------------------------------------------------------

/// Why a patch was refused.
fn forbidden(path: &str) -> HubError {
    HubError::ForbiddenField(format!(
        "`{path}` cannot be changed from a client; edit config.toml by hand (Settings → Open config file)"
    ))
}

/// The most apps an `allow_apps` or `deny_apps` list holds.
const MAX_DESKTOP_APPS: usize = 64;

/// `[desktop]` as clients may change it (Settings › Desktop control): the switch, the signal, the
/// whole-screen switch and the two app lists. An app is an executable name (`notepad` or
/// `notepad.exe`), never a path.
fn check_desktop_patch(value: &Value) -> HubResult<()> {
    let Value::Object(fields) = value else {
        return Err(forbidden("desktop"));
    };
    for (field, v) in fields {
        if v.is_null() {
            if !matches!(field.as_str(), "enabled" | "signal" | "whole_screen" | "allow_apps" | "deny_apps") {
                return Err(forbidden(&format!("desktop.{field}")));
            }
            continue;
        }
        match field.as_str() {
            "enabled" | "whole_screen" => {
                if !v.is_boolean() {
                    return Err(HubError::Invalid(format!("`desktop.{field}` is true or false")));
                }
            }
            "signal" => {
                if !matches!(v.as_str(), Some("turn" | "call")) {
                    return Err(HubError::Invalid("`desktop.signal` is \"turn\" or \"call\"".into()));
                }
            }
            "allow_apps" | "deny_apps" => {
                let Some(apps) = v.as_array() else {
                    return Err(HubError::Invalid(format!("`desktop.{field}` is a list of app names")));
                };
                if apps.len() > MAX_DESKTOP_APPS {
                    return Err(HubError::Invalid(format!("`desktop.{field}` holds at most {MAX_DESKTOP_APPS} apps")));
                }
                for app in apps {
                    let name = app.as_str().map(str::trim).unwrap_or_default();
                    let plain = !name.is_empty() && name.len() <= 64 && !name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?') || c.is_control());
                    if !plain {
                        return Err(HubError::Invalid(format!(
                            "`desktop.{field}` takes app names like `notepad` or `notepad.exe` (no paths, no wildcards); {app} is not one"
                        )));
                    }
                }
            }
            _ => return Err(forbidden(&format!("desktop.{field}"))),
        }
    }
    Ok(())
}

/// `[browser]` as clients may change it: the switches, the idle time, the solving service and the
/// daily cap. Never `path` (which program runs is for config.toml, by hand).
fn check_browser_patch(value: &Value) -> HubResult<()> {
    let Value::Object(fields) = value else {
        return Err(forbidden("browser"));
    };
    for (field, v) in fields {
        if v.is_null() {
            if field == "path" {
                return Err(forbidden("browser.path"));
            }
            continue;
        }
        let ok = match field.as_str() {
            "enabled" | "headless" | "insecure" => v.is_boolean(),
            "idle_minutes" => v.as_u64().is_some_and(|m| (1..=1440).contains(&m)),
            "solver" => matches!(v.as_str(), Some("" | "2captcha" | "capmonster")),
            "daily_cap_usd" => v.as_f64().is_some_and(|c| (0.0..=100.0).contains(&c)),
            _ => return Err(forbidden(&format!("browser.{field}"))),
        };
        if !ok {
            let what = match field.as_str() {
                "idle_minutes" => "a whole number of minutes from 1 to 1440",
                "solver" => "\"\" (off), \"2captcha\" or \"capmonster\"",
                "daily_cap_usd" => "a number of dollars from 0 to 100",
                _ => "true or false",
            };
            return Err(HubError::Invalid(format!("`browser.{field}` is {what}")));
        }
    }
    Ok(())
}

/// Checks a merge-patch against the allowlist. `providers` are the ids configured now: a patch may
/// not add or remove one.
pub(crate) fn check_patch(patch: &Value, providers: &BTreeMap<String, ProviderConfig>) -> HubResult<()> {
    let Value::Object(top) = patch else {
        return Err(HubError::Invalid("the patch must be a JSON object (a merge-patch of config.toml)".into()));
    };
    for (key, value) in top {
        if !TOP_FIELDS.contains(&key.as_str()) {
            return Err(forbidden(key));
        }
        match key.as_str() {
            "ui" if !(value.is_object() || value.is_null()) => {
                return Err(HubError::Invalid("`ui` must be an object".into()));
            }
            "search" => check_search_patch(value)?,
            "safety" => check_safety_patch(value)?,
            "lsp" => check_lsp_patch(value)?,
            "memory" => {
                let Some(fields) = value.as_object() else { return Err(forbidden("memory")) };
                for (field, v) in fields {
                    if field != "enabled" {
                        return Err(forbidden(&format!("memory.{field}")));
                    }
                    if !(v.is_boolean() || v.is_null()) {
                        return Err(HubError::Invalid("`memory.enabled` is true or false".into()));
                    }
                }
            }
            // Only the switch: which apps are off-limits is for config.toml, by hand.
            "desktop" => check_desktop_patch(value)?,
            "browser" => check_browser_patch(value)?,
            "providers" => {
                let Value::Object(entries) = value else {
                    return Err(forbidden("providers"));
                };
                for (id, entry) in entries {
                    if !providers.contains_key(id) {
                        return Err(HubError::ForbiddenField(format!(
                            "provider `{id}` is not configured; providers are added or removed by editing config.toml by hand"
                        )));
                    }
                    let Value::Object(fields) = entry else {
                        return Err(forbidden(&format!("providers.{id}")));
                    };
                    for (field, v) in fields {
                        if !PROVIDER_FIELDS.contains(&field.as_str()) {
                            return Err(forbidden(&format!("providers.{id}.{field}")));
                        }
                        if field == "context_sizes" {
                            check_context_sizes(v)?;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The smallest and the largest context size a user may give a model.
const CONTEXT_SIZES: std::ops::RangeInclusive<u64> = 4_000..=20_000_000;

fn check_context_sizes(value: &Value) -> HubResult<()> {
    let ok = value.is_null()
        || value.as_object().is_some_and(|m| m.iter().all(|(id, v)| !id.trim().is_empty() && (v.is_null() || v.as_u64().is_some_and(|n| CONTEXT_SIZES.contains(&n)))));
    if ok { Ok(()) } else { Err(HubError::Invalid("a context size is a number of tokens from 4,000 to 20,000,000".into())) }
}

/// Checks the `safety` part of a patch field by field: an action per category, two switches, and
/// exceptions that are narrow (one category and one command or one host; never `codado`).
fn check_safety_patch(value: &Value) -> HubResult<()> {
    let Value::Object(fields) = value else {
        return Err(forbidden("safety"));
    };
    let invalid = |msg: String| Err(HubError::Invalid(msg));
    for (field, v) in fields {
        if !SAFETY_FIELDS.contains(&field.as_str()) {
            return Err(forbidden(&format!("safety.{field}")));
        }
        if v.is_null() {
            continue;
        }
        match field.as_str() {
            "auto_waits" | "tighten_after_untrusted" if !v.is_boolean() => return invalid(format!("`safety.{field}` is true or false")),
            "auto_waits" | "tighten_after_untrusted" => {}
            "allow" => {
                let Some(list) = v.as_array() else { return invalid("`safety.allow` is a list of exceptions".into()) };
                if list.len() > MAX_SAFETY_EXCEPTIONS {
                    return invalid(format!("`safety.allow` holds at most {MAX_SAFETY_EXCEPTIONS} exceptions"));
                }
                for item in list {
                    // A key this codado does not know is refused, not dropped: dropped, it could
                    // turn the exception into a wider one than the client meant.
                    if let Some(key) = item.as_object().and_then(|o| o.keys().find(|k| !SAFETY_ALLOW_FIELDS.contains(&k.as_str()))) {
                        return invalid(format!(
                            "`safety.allow`: unknown key `{}` (an exception is {{category, command}}, {{category, exact_command}} or {{category, host}})",
                            redact_text(key)
                        ));
                    }
                    let allow: codado_core::safety::SafetyAllow = serde_json::from_value(item.clone()).map_err(|e| {
                        HubError::Invalid(format!("`safety.allow`: an exception is {{category, command}}, {{category, exact_command}} or {{category, host}}: {e}"))
                    })?;
                    if let Some(why) = allow.problem() {
                        return invalid(format!("`safety.allow`: {why}"));
                    }
                }
            }
            _ => {
                if serde_json::from_value::<codado_core::safety::SafetyAction>(v.clone()).is_err() {
                    return invalid(format!("`safety.{field}` is `off`, `note`, `ask` or `refuse`"));
                }
            }
        }
    }
    Ok(())
}

/// Checks the `lsp` part of a patch: the switches, and trusted folders as absolute paths.
/// Trusting a folder lets its language server run the project's code; a client may already turn
/// on `auto` mode, which trusts every folder, so this gives it nothing more.
fn check_lsp_patch(value: &Value) -> HubResult<()> {
    let Value::Object(fields) = value else {
        return Err(forbidden("lsp"));
    };
    for (field, v) in fields {
        if !LSP_FIELDS.contains(&field.as_str()) {
            return Err(forbidden(&format!("lsp.{field}")));
        }
        if v.is_null() {
            continue;
        }
        if field == "trusted_dirs" {
            let dirs = v.as_array().map(Vec::as_slice).unwrap_or_default();
            let absolute = |d: &Value| d.as_str().is_some_and(|d| d.len() <= 4096 && std::path::Path::new(d).is_absolute());
            if !v.is_array() || dirs.len() > MAX_LSP_TRUSTED_DIRS || !dirs.iter().all(absolute) {
                return Err(HubError::Invalid("`lsp.trusted_dirs` lists folders by their full path".into()));
            }
            // Language servers in a trusted folder run its projects' code: never every project
            // of the user's at once.
            if let Some(d) = dirs.iter().filter_map(Value::as_str).find(|d| codado_tools::gitcmd::is_home_or_above(std::path::Path::new(d))) {
                return Err(HubError::Invalid(format!(
                    "`lsp.trusted_dirs` cannot list {d}: it is your home folder, a folder above it or a drive root, and language servers would run the code of every project in it; trust the project's folder instead"
                )));
            }
        } else if !v.is_boolean() {
            return Err(HubError::Invalid(format!("`lsp.{field}` is true or false")));
        }
    }
    Ok(())
}

/// Checks the `search` part of a patch field by field. A server address follows the rules of a
/// provider's: `https://`, or plain `http://` on this computer or the local network, never a
/// metadata or link-local address, no credentials.
fn check_search_patch(value: &Value) -> HubResult<()> {
    let Value::Object(fields) = value else {
        return Err(forbidden("search"));
    };
    let invalid = |msg: &str| Err(HubError::Invalid(msg.to_owned()));
    for (field, v) in fields {
        if !SEARCH_FIELDS.contains(&field.as_str()) {
            return Err(forbidden(&format!("search.{field}")));
        }
        if v.is_null() {
            continue;
        }
        match field.as_str() {
            "mode" if !matches!(v.as_str(), Some("all" | "first")) => return invalid("`search.mode` is `all` or `first`"),
            "order" | "disabled" => {
                let names = v.as_array().map(Vec::as_slice).unwrap_or_default();
                if !v.is_array() || names.iter().any(|n| n.as_str().and_then(codado_tools::SearchEngine::from_id).is_none()) {
                    return invalid("`search.order` and `search.disabled` list search engines by name");
                }
            }
            "max_results" if !v.as_u64().is_some_and(|n| (1..=MAX_SEARCH_RESULTS).contains(&n)) => {
                return invalid("`search.max_results` is a number from 1 to 30");
            }
            "cache_minutes" if !v.as_u64().is_some_and(|n| n <= MAX_SEARCH_CACHE_MINUTES) => {
                return invalid("`search.cache_minutes` is a number from 0 to 1440");
            }
            "searxng_url" => {
                let Some(url) = v.as_str() else { return invalid("`search.searxng_url` is an address") };
                if !url.trim().is_empty() {
                    validate_base_url(url)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// RFC 7396 merge-patch.
pub(crate) fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(serde_json::Map::new());
    }
    let Value::Object(map) = target else { return };
    for (k, v) in patch {
        if v.is_null() {
            map.remove(k);
        } else {
            merge_patch(map.entry(k.clone()).or_insert(Value::Null), v);
        }
    }
}

/// The live configuration after `patch` (already checked). A provider field set to null takes the
/// value it has in config.toml without that field (see [`config_load::provider_base`]): the
/// built-in default for a built-in provider.
pub(crate) fn patched_config(live: &Config, patch: &Value) -> HubResult<Config> {
    let mut value = serde_json::to_value(live).map_err(|e| HubError::Internal(format!("cannot read the configuration: {e}")))?;
    merge_patch(&mut value, patch);
    if let Some(Value::Object(entries)) = patch.get("providers") {
        for (id, fields) in entries {
            let (Value::Object(fields), Some(cfg)) = (fields, live.providers.get(id)) else { continue };
            let base = serde_json::to_value(config_load::provider_base(id, cfg.profile))
                .map_err(|e| HubError::Internal(format!("cannot read the configuration: {e}")))?;
            for field in fields.iter().filter(|(_, v)| v.is_null()).map(|(f, _)| f) {
                if let (Some(default), Some(Value::Object(entry))) = (base.get(field), value.get_mut("providers").and_then(|p| p.get_mut(id))) {
                    entry.insert(field.clone(), default.clone());
                }
            }
        }
    }
    serde_json::from_value::<Config>(value).map_err(|e| HubError::Invalid(format!("invalid configuration value: {}", redact_text(&e.to_string()))))
}

/// config.toml as a document that keeps its comments, key order and formatting, after checking
/// the file parses (its error never quotes its text). The flag says whether it started with a BOM.
pub(crate) fn config_doc(text: &str) -> HubResult<(DocumentMut, bool)> {
    config_load::parse_config(text).map_err(|e| HubError::Invalid(format!("config.toml has an error; fix it by hand first: {e:#}")))?;
    let body = text.strip_prefix('\u{feff}');
    let doc = body.unwrap_or(text).parse::<DocumentMut>().map_err(|_| HubError::Invalid("config.toml cannot be read as a table".into()))?;
    Ok((doc, body.is_some()))
}

/// The text of `doc`, checked to still be a valid configuration.
pub(crate) fn finish_doc(doc: &DocumentMut, bom: bool) -> HubResult<String> {
    let out = doc.to_string();
    config_load::parse_config(&out).map_err(|e| HubError::Invalid(format!("the change would make config.toml invalid: {e:#}")))?;
    Ok(if bom { format!("\u{feff}{out}") } else { out })
}

fn to_toml(v: &Value, path: &str) -> HubResult<toml_edit::Value> {
    Ok(match v {
        Value::Null => return Err(HubError::Invalid(format!("`{path}`: null is only allowed to remove a key"))),
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => match n.as_i64() {
            Some(i) => i.into(),
            None => n.as_f64().unwrap_or(0.0).into(),
        },
        Value::String(s) => s.as_str().into(),
        Value::Array(items) => {
            let mut array = toml_edit::Array::new();
            for (i, x) in items.iter().enumerate() {
                array.push(to_toml(x, &format!("{path}[{i}]"))?);
            }
            toml_edit::Value::Array(array)
        }
        Value::Object(map) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, x) in map {
                if !x.is_null() {
                    t.insert(k, to_toml(x, &format!("{path}.{k}"))?);
                }
            }
            toml_edit::Value::InlineTable(t)
        }
    })
}

/// Sets `key` to `value`, keeping the comments and spacing around a value already there.
fn set_value(table: &mut dyn TableLike, key: &str, mut value: toml_edit::Value) {
    match table.get_mut(key) {
        Some(Item::Value(old)) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
        }
        _ => {
            table.insert(key, Item::Value(value));
        }
    }
}

/// Merge-patch on a TOML table (null removes; an object merges into a table, created when missing).
fn merge_toml(table: &mut dyn TableLike, key: &str, patch: &Value, path: &str) -> HubResult<()> {
    match patch {
        Value::Null => {
            table.remove(key);
        }
        Value::Object(map) => {
            if !table.get(key).is_some_and(Item::is_table_like) {
                table.insert(key, Item::Table(toml_edit::Table::new()));
            }
            let Some(inner) = table.get_mut(key).and_then(Item::as_table_like_mut) else { return Ok(()) };
            for (k, v) in map {
                merge_toml(inner, k, v, &format!("{path}.{k}"))?;
            }
        }
        other => set_value(table, key, to_toml(other, path)?),
    }
    Ok(())
}

/// The `[providers]` table of `doc`, created without a header line of its own when there is none.
fn providers_mut(doc: &mut DocumentMut) -> HubResult<&mut dyn TableLike> {
    let item = doc.as_table_mut().entry("providers").or_insert_with(|| {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        Item::Table(t)
    });
    item.as_table_like_mut().ok_or_else(|| HubError::Invalid("`providers` in config.toml is not a table; fix it by hand".into()))
}

/// Whether the file has a `[providers.<id>]` entry.
fn has_entry(doc: &DocumentMut, id: &str) -> bool {
    doc.get("providers").and_then(Item::as_table_like).is_some_and(|p| p.contains_key(id))
}

/// The `[providers.<id>]` table of `doc`, created empty when the file has none.
fn entry_mut<'d>(doc: &'d mut DocumentMut, id: &str) -> HubResult<&'d mut dyn TableLike> {
    let providers = providers_mut(doc)?;
    if !providers.get(id).is_some_and(Item::is_table_like) {
        providers.insert(id, Item::Table(toml_edit::Table::new()));
    }
    providers.get_mut(id).and_then(Item::as_table_like_mut).ok_or_else(|| HubError::Internal("no provider table".into()))
}

/// Writes into `entry` every field of `cfg` that differs from `base`, never `api_key`: the whole
/// entry of a provider in effect that config.toml lacks although it is not a built-in one (the
/// file changed by hand since the daemon started), so the file reads back as `cfg`.
fn write_full_entry(entry: &mut dyn TableLike, cfg: &ProviderConfig, base: &ProviderConfig) -> HubResult<()> {
    let table = |c: &ProviderConfig| match toml::Value::try_from(ProviderConfig { api_key: None, ..c.clone() }) {
        Ok(toml::Value::Table(t)) => Ok(t),
        _ => Err(HubError::Internal("cannot write a provider entry".into())),
    };
    let (fields, defaults) = (table(cfg)?, table(base)?);
    for (k, v) in fields.iter().filter(|(k, v)| defaults.get(*k) != Some(*v)) {
        let value = v.to_string().parse::<toml_edit::Value>().map_err(|_| HubError::Internal(format!("cannot write `{k}` of a provider entry")))?;
        set_value(entry, k, value);
    }
    Ok(())
}

/// config.toml after `patch` (already checked), everything else in the file (comments, order,
/// other keys) as it was. A provider field goes into the file's `[providers.<id>]` table, created
/// with that field alone when the file has none (a built-in provider, whose other fields keep
/// following the defaults); null removes the field, which takes its default again.
pub(crate) fn patched_file(text: &str, patch: &Value, live: &Config) -> HubResult<String> {
    let (mut doc, bom) = config_doc(text)?;
    let Value::Object(top) = patch else { return Err(HubError::Invalid("the patch must be a JSON object".into())) };
    for (key, value) in top {
        if key == "providers" {
            let Value::Object(entries) = value else { continue };
            for (id, fields) in entries {
                let Value::Object(fields) = fields else { continue };
                let created = !has_entry(&doc, id);
                let entry = entry_mut(&mut doc, id)?;
                if let Some(cfg) = live.providers.get(id).filter(|c| created && config_load::provider_base(id, c.profile) == ProviderConfig::default()) {
                    write_full_entry(entry, cfg, &ProviderConfig::default())?;
                }
                for (field, v) in fields {
                    merge_toml(entry, field, v, &format!("providers.{id}.{field}"))?;
                }
                if created && entry.is_empty() {
                    providers_mut(&mut doc)?.remove(id);
                }
            }
        } else {
            merge_toml(doc.as_table_mut(), key, value, key)?;
        }
    }
    finish_doc(&doc, bom)
}

// ---- set_api_key -----------------------------------------------------------------------------

/// Checks a key before anything is written: 8 to 512 printable ASCII characters, no whitespace.
pub(crate) fn validate_key(key: &str) -> HubResult<()> {
    let n = key.chars().count();
    if !(MIN_KEY_CHARS..=MAX_KEY_CHARS).contains(&n) {
        return Err(HubError::Invalid(format!("an API key has {MIN_KEY_CHARS} to {MAX_KEY_CHARS} characters")));
    }
    if !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err(HubError::Invalid("an API key consists of printable ASCII characters without spaces or line breaks".into()));
    }
    Ok(())
}

/// A `.env` value in double quotes, escaped so `config_load::parse_env_file` reads it back exactly.
fn quote_env_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for c in v.chars() {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The variable name a `.env` line sets, if any.
fn env_line_key(line: &str) -> Option<&str> {
    let line = line.trim_start();
    if line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export").filter(|r| r.starts_with([' ', '\t'])).map_or(line, str::trim_start);
    let (key, _) = line.split_once('=')?;
    Some(key.trim())
}

/// Whether a quoted value starting right after its opening `quote` ends on the same text.
fn closes(rest: &str, quote: char) -> bool {
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == quote {
            return true;
        }
        if quote == '"' && c == '\\' {
            chars.next();
        }
    }
    false
}

/// `.env` contents with every definition of `var` removed (multi-line quoted values included) and,
/// with `value`, one new definition appended. Every other line is kept as it was.
pub(crate) fn rewrite_env(contents: &str, var: &str, value: Option<&str>) -> String {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut out: Vec<&str> = Vec::new();
    let mut lines = contents.split('\n').peekable();
    while let Some(line) = lines.next() {
        let bare = line.strip_suffix('\r').unwrap_or(line);
        match env_line_key(bare) {
            Some(key) if same_var(key, var) => {
                // Skip the continuation lines of a value that spans lines.
                let rest = bare.split_once('=').map_or("", |(_, r)| r).trim_start();
                if let Some(q @ ('"' | '\'' | '`')) = rest.chars().next()
                    && !closes(&rest[1..], q)
                {
                    for next in lines.by_ref() {
                        if closes(next, q) {
                            break;
                        }
                    }
                }
            }
            _ => out.push(line),
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let mut text = out.join("\n");
    if let Some(v) = value {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("{var}={}", quote_env_value(v)));
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text
}

/// Writes `<config_dir>/.env` atomically, owner-only. A `.env` that is a link is replaced by a file
/// of its own (with the text it pointed to, and the change), never written through: the keys typed
/// in Settings go to codado's folder, whatever a link names (a workspace file, say).
pub(crate) fn write_env_file(config_dir: &Path, var: &str, value: Option<&str>) -> HubResult<()> {
    let path = config_dir.join(".env");
    let current = match std::fs::read(&path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| HubError::Invalid(format!("{} is not valid UTF-8; fix it by hand", path.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(HubError::Internal(format!("cannot read {}: {e}", path.display()))),
    };
    let next = rewrite_env(&current, var, value);
    codado_core::paths::ensure_private_dir(config_dir)
        .map_err(|e| HubError::Internal(format!("cannot create {}: {e}", config_dir.display())))?;
    util::write_atomic(&path, next.as_bytes()).map_err(|e| HubError::Internal(format!("cannot write {}: {e}", path.display())))
}

/// Adds `var` to `CODADO_LOADED_SECRETS`, the list of names no child process may inherit (the
/// value is a list of variable names, never a key). Windows only: there `set_var` is safe in a
/// multi-threaded process; elsewhere a running daemon must not touch its environment, and the live
/// `[shell] env_deny` (which `childenv` treats the same way) covers the name.
pub(crate) fn record_loaded_secret(var: &str) {
    #[cfg(windows)]
    {
        let current = std::env::var(config_load::LOADED_SECRETS_VAR).unwrap_or_default();
        let mut names: Vec<&str> = current.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
        if !names.iter().any(|n| same_var(n, var)) {
            names.push(var);
            // SAFETY: std documents `set_var` as always safe to call on Windows, also in
            // multi-threaded programs (the system synchronizes the environment block).
            unsafe { std::env::set_var(config_load::LOADED_SECRETS_VAR, names.join(",")) };
        }
    }
    #[cfg(not(windows))]
    let _ = var;
}

/// Whether codado itself loaded `var` from a `.env` file at start-up.
fn loaded_from_env_file(var: &str) -> bool {
    std::env::var(config_load::LOADED_SECRETS_VAR)
        .unwrap_or_default()
        .split(',')
        .any(|n| same_var(n.trim(), var))
}


// ---- add_provider / remove_provider ----------------------------------------------------------

/// Longest provider id `add_provider` accepts.
const MAX_PROVIDER_ID_CHARS: usize = 32;

/// 1 to 32 characters of `a-z`, `0-9` and `-`, starting with a letter or a digit (the id is a
/// TOML key, part of model references `id/model` and of the key variable `<ID>_API_KEY`).
pub(crate) fn validate_provider_id(id: &str) -> HubResult<()> {
    let ok = !id.is_empty()
        && id.chars().count() <= MAX_PROVIDER_ID_CHARS
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-');
    if ok { Ok(()) } else { Err(HubError::Invalid(format!("provider names are 1 to {MAX_PROVIDER_ID_CHARS} characters of a-z, 0-9 and -, starting with a letter or digit"))) }
}

/// The base URL `add_provider` stores (see [`presets::validate_base_url`]).
pub(crate) fn validate_base_url(raw: &str) -> HubResult<String> {
    presets::validate_base_url(raw).map_err(HubError::Invalid)
}

/// Whether a configured provider reads `var`: named in its `api_key_env`, as its profile's
/// default, or as the variable [`key_var`] falls back to (`<ID>_API_KEY`, which [`claims_var`]
/// alone does not see).
fn var_taken(var: &str, providers: &BTreeMap<String, ProviderConfig>) -> bool {
    providers.iter().any(|(id, c)| claims_var(c, var) || same_var(&key_var(id, c, providers), var))
}

/// The variable names `<config_dir>/.env` defines now (it may have changed since start-up).
fn env_file_names(config_dir: &Path) -> HubResult<Vec<String>> {
    let path = config_dir.join(".env");
    match std::fs::read(&path) {
        Ok(bytes) => Ok(config_load::parse_env_file(&String::from_utf8_lossy(&bytes)).into_iter().map(|(name, _)| name).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(HubError::Internal(format!("cannot read {}: {e}", path.display()))),
    }
}

/// A variable of the process environment, for [`new_key_var`] (tests pass their own).
fn process_env(var: &str) -> Option<String> {
    std::env::var_os(var).map(|v| v.to_string_lossy().into_owned())
}

/// The key variable of a new provider entry, always written out as its `api_key_env`, so the
/// run-time fallbacks of [`key_var`] (the profile's default, `<ID>_API_KEY`) never apply to it.
/// `env_file` lists the names `.env` defines now, `key` is the pasted key, `env` reads the
/// process environment.
///
/// - With no pasted key, on the preset's own address ([`Preset::is_own_address`]): the preset's
///   conventional variable (`OPENAI_API_KEY`) when no provider reads it and its value is not a
///   leftover codado loaded at start-up from a `.env` line deleted since (a removed key). A key
///   the user exported there just works, and goes nowhere but the service it was made for.
/// - Otherwise the first free one of: that conventional variable (own address only),
///   `<ID>_API_KEY`, `<ID>_API_KEY_2`, `_3`... Free means no provider reads it (two entries never
///   share a `.env` line, so one key never overwrites another), `.env` does not define it (a line
///   no provider owns would be read after a restart), and the environment does not hold it, or,
///   with a pasted key, holds exactly that key (`.env` never overrides the environment, so a
///   different value there would replace the pasted key after a restart). Without a pasted key,
///   nothing that is already somewhere can be read: the test reports "no API key".
fn new_key_var(
    id: &str,
    preset: Option<&Preset>,
    base_url: &str,
    providers: &BTreeMap<String, ProviderConfig>,
    env_file: &[String],
    key: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> String {
    let own = preset.filter(|p| p.is_own_address(base_url)).and_then(|p| p.api_key_env);
    free_key_var(id, own, providers, env_file, key, env)
}

/// [`new_key_var`] with the conventional variable of the address (`own`) already decided.
fn free_key_var(
    id: &str,
    own: Option<&str>,
    providers: &BTreeMap<String, ProviderConfig>,
    env_file: &[String],
    key: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> String {
    let in_file = |var: &str| env_file.iter().any(|n| same_var(n, var));
    let loaded = |var: &str| env(config_load::LOADED_SECRETS_VAR).unwrap_or_default().split(',').any(|n| same_var(n.trim(), var));
    if key.is_none()
        && let Some(v) = own
        && !var_taken(v, providers)
        && !(loaded(v) && !in_file(v))
    {
        return v.to_owned();
    }
    let free = |var: &str| {
        !var_taken(var, providers)
            && !in_file(var)
            && match key {
                None => env(var).is_none(),
                Some(k) => env(var).is_none_or(|v| v == k),
            }
    };
    let base = id_var(id);
    own.map(str::to_owned)
        .into_iter()
        .chain(std::iter::once(base.clone()))
        .chain((2u32..).map(|n| format!("{base}_{n}")))
        .find(|v| free(v))
        .unwrap_or(base)
}

fn is_builtin(id: &str) -> bool {
    Config::default().providers.contains_key(id)
}

/// Whether a `[providers.<id>]` entry is `enabled = false` (how a removed built-in provider stays
/// out, see `config_load::parse_config`).
fn is_disabled(item: &Item) -> bool {
    item.as_table_like().and_then(|t| t.get("enabled")).and_then(Item::as_bool) == Some(false)
}

/// Writes the compact entry `add_provider` creates into `t` (everything else keeps its default).
fn write_new_entry(t: &mut dyn TableLike, cfg: &ProviderConfig) {
    t.insert("profile", toml_edit::value("openai_compat"));
    if let Some(p) = &cfg.preset {
        t.insert("preset", toml_edit::value(p.as_str()));
    }
    t.insert("base_url", toml_edit::value(cfg.base_url.as_str()));
    if let Some(v) = &cfg.api_key_env {
        t.insert("api_key_env", toml_edit::value(v.as_str()));
    }
    if !cfg.curate_models {
        t.insert("curate_models", toml_edit::value(false));
    }
}

/// config.toml with a new `[providers.<id>]` entry and nothing else changed: the built-in
/// providers keep working without being written out (`config_load::parse_config` adds them).
pub(crate) fn file_with_provider(text: &str, id: &str, cfg: &ProviderConfig) -> HubResult<String> {
    let (mut doc, bom) = config_doc(text)?;
    let providers = providers_mut(&mut doc)?;
    match providers.get_mut(id) {
        // A removed built-in provider: its `enabled = false` entry becomes the new one, in place.
        Some(item) if is_disabled(item) => {
            let entry = item.as_table_like_mut().ok_or_else(|| HubError::Internal("no provider table".into()))?;
            entry.clear();
            write_new_entry(entry, cfg);
        }
        Some(_) => return Err(HubError::Invalid(format!("config.toml already has a provider `{id}`"))),
        None => {
            let mut entry = toml_edit::Table::new();
            write_new_entry(&mut entry, cfg);
            providers.insert(id, Item::Table(entry));
        }
    }
    finish_doc(&doc, bom)
}

/// config.toml without provider `id` (a built-in one stays out as `enabled = false`), and with
/// `api_key_env` written into the entries of `pinned` (provider id, variable): providers whose
/// variable would otherwise change with the removal (see `remove_provider`). Only entries the
/// file has, or built-in ones, are touched; nothing else in the file changes.
pub(crate) fn file_without_provider(text: &str, id: &str, pinned: &[(String, String)]) -> HubResult<String> {
    let (mut doc, bom) = config_doc(text)?;
    if is_builtin(id) {
        let entry = entry_mut(&mut doc, id)?;
        entry.clear();
        entry.insert("enabled", toml_edit::value(false));
    } else {
        providers_mut(&mut doc)?.remove(id);
    }
    for (other, var) in pinned {
        if has_entry(&doc, other) || is_builtin(other) {
            set_value(entry_mut(&mut doc, other)?, "api_key_env", var.as_str().into());
        }
    }
    finish_doc(&doc, bom)
}

// ---- update_provider -------------------------------------------------------------------------

/// Most extra headers an entry may have, and the longest header name and value.
const MAX_HEADERS: usize = 32;
const MAX_HEADER_NAME_CHARS: usize = 64;
const MAX_HEADER_VALUE_CHARS: usize = 4096;
/// Headers the HTTP client sets itself, or that change how a request is framed or routed.
const RESERVED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "accept-encoding",
    "proxy-authorization",
    "proxy-connection",
];
/// Most `model_filter` entries, and the longest one.
const MAX_FILTERS: usize = 64;
const MAX_FILTER_CHARS: usize = 200;

/// A header `update_provider` may set: a token name (RFC 9110) codado does not set itself, and a
/// value of printable ASCII on one line. The value is never quoted in the error (it may be a
/// credential).
fn validate_header(name: &str, value: &str) -> HubResult<()> {
    let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    if name.is_empty() || name.len() > MAX_HEADER_NAME_CHARS || !name.chars().all(token) {
        return Err(HubError::Invalid(format!(
            "`{}` is not a header name (1 to {MAX_HEADER_NAME_CHARS} letters, digits or !#$%&'*+-.^_`|~)",
            redact_text(name)
        )));
    }
    if RESERVED_HEADERS.iter().any(|r| r.eq_ignore_ascii_case(name)) {
        return Err(HubError::Invalid(format!("the `{name}` header is set by codado itself")));
    }
    if value.trim().is_empty() || value.len() > MAX_HEADER_VALUE_CHARS || !value.chars().all(|c| c == '\t' || (' '..='~').contains(&c)) {
        return Err(HubError::Invalid(format!(
            "the value of header `{name}` must be 1 to {MAX_HEADER_VALUE_CHARS} printable ASCII characters on one line"
        )));
    }
    Ok(())
}

/// The extra headers after `patch` (see [`ProviderEdit::headers`]). On a different origin
/// (`moved`) the current values stay behind: only the ones `patch` sends are kept.
fn edited_headers(
    current: &BTreeMap<String, String>,
    patch: Option<&BTreeMap<String, Option<String>>>,
    moved: bool,
) -> HubResult<BTreeMap<String, String>> {
    let mut out = if moved { BTreeMap::new() } else { current.clone() };
    for (name, value) in patch.into_iter().flatten() {
        // Header names are case-insensitive: a patch replaces or removes a header in any case.
        out.retain(|k, _| !k.eq_ignore_ascii_case(name));
        if let Some(v) = value {
            validate_header(name, v)?;
            out.insert(name.clone(), v.clone());
        }
    }
    if out.len() > MAX_HEADERS {
        return Err(HubError::Invalid(format!("a provider has at most {MAX_HEADERS} extra headers")));
    }
    Ok(out)
}

/// `model_filter` entries: 1 to 200 characters each, trimmed, no control characters.
fn validate_filter(filter: &[String]) -> HubResult<Vec<String>> {
    if filter.len() > MAX_FILTERS {
        return Err(HubError::Invalid(format!("a model filter has at most {MAX_FILTERS} entries")));
    }
    filter
        .iter()
        .map(|f| {
            let f = f.trim();
            if f.is_empty() || f.chars().count() > MAX_FILTER_CHARS || f.chars().any(char::is_control) {
                Err(HubError::Invalid(format!("a model filter entry has 1 to {MAX_FILTER_CHARS} characters on one line")))
            } else {
                Ok(f.to_owned())
            }
        })
        .collect()
}

/// Whether two addresses share an origin (scheme, host and port), so that what is configured for
/// one may go to the other.
fn same_origin(a: &str, b: &str) -> bool {
    let origin = |u: &str| url::Url::parse(u.trim()).ok().map(|u| u.origin());
    match (origin(a), origin(b)) {
        (Some(x), Some(y)) => x.is_tuple() && x == y,
        _ => false,
    }
}

/// The address a provider entry talks to (an empty `base_url` means its profile's default).
fn address(cfg: &ProviderConfig) -> String {
    match cfg.base_url.trim() {
        "" => ProviderProfile::for_config(cfg).default_base_url.to_owned(),
        b => b.to_owned(),
    }
}

/// The conventional key variable of `base_url` for entry `id`: the preset's on the preset's own
/// address, the built-in provider's on its own address. A key there was made for that service.
fn own_key_var(id: &str, cfg: &ProviderConfig, base_url: &str) -> Option<String> {
    if let Some(p) = cfg.preset.as_deref().and_then(presets::get)
        && p.is_own_address(base_url)
    {
        return p.api_key_env.map(str::to_owned);
    }
    let base = config_load::provider_base(id, cfg.profile);
    if same_origin(&base.base_url, base_url) { base.api_key_env } else { None }
}

/// Writes `key` into `entry` when it changed: removed when it is back at the value the entry
/// has without it (`at_base`), else set to `value`.
fn put_field(entry: &mut dyn TableLike, key: &str, changed: bool, at_base: bool, value: impl FnOnce() -> toml_edit::Value) {
    if changed {
        if at_base {
            entry.remove(key);
        } else {
            set_value(entry, key, value());
        }
    }
}

/// config.toml after `update_provider` changed provider `id` from `old` to `new`. Each changed
/// field goes into the file's `[providers.<id>]` table (created for a built-in provider the file
/// does not mention); a field back at the value it has without the key (the built-in one, or the
/// default) leaves the table, so it follows codado's defaults again, and a built-in provider's
/// table left empty goes. Nothing else in the file changes, a literal `api_key` included.
pub(crate) fn file_with_provider_update(text: &str, id: &str, old: &ProviderConfig, new: &ProviderConfig) -> HubResult<String> {
    let (mut doc, bom) = config_doc(text)?;
    let base = config_load::provider_base(id, new.profile);
    let created = !has_entry(&doc, id);
    let entry = entry_mut(&mut doc, id)?;
    if created && base == ProviderConfig::default() {
        // Not a built-in provider, and not in the file any more: the whole entry.
        write_full_entry(entry, new, &base)?;
        return finish_doc(&doc, bom);
    }
    put_field(entry, "base_url", old.base_url != new.base_url, new.base_url == base.base_url, || new.base_url.as_str().into());
    if old.api_key_env != new.api_key_env {
        match &new.api_key_env {
            Some(v) if new.api_key_env != base.api_key_env => set_value(entry, "api_key_env", v.as_str().into()),
            _ => {
                entry.remove("api_key_env");
            }
        }
    }
    if old.headers != new.headers {
        if new.headers == base.headers {
            entry.remove("headers");
        } else if let Some(table) = entry.get_mut("headers").and_then(Item::as_table_like_mut) {
            // The user's own table (inline or not): only the headers that changed.
            let stale: Vec<String> = table.iter().map(|(k, _)| k.to_owned()).filter(|k| !new.headers.contains_key(k)).collect();
            for k in stale {
                table.remove(&k);
            }
            for (k, v) in &new.headers {
                set_value(table, k, v.as_str().into());
            }
        } else {
            let mut table = toml_edit::InlineTable::new();
            for (k, v) in &new.headers {
                table.insert(k, v.as_str().into());
            }
            set_value(entry, "headers", toml_edit::Value::InlineTable(table));
        }
    }
    put_field(entry, "model_filter", old.model_filter != new.model_filter, new.model_filter == base.model_filter, || {
        toml_edit::Value::Array(new.model_filter.iter().map(String::as_str).collect())
    });
    put_field(entry, "curate_models", old.curate_models != new.curate_models, new.curate_models == base.curate_models, || new.curate_models.into());
    put_field(entry, "discover_models", old.discover_models != new.discover_models, new.discover_models == base.discover_models, || {
        new.discover_models.into()
    });
    let limit = |n: Option<u32>| move || i64::from(n.unwrap_or(0)).into();
    put_field(entry, "max_concurrent", old.max_concurrent != new.max_concurrent, new.max_concurrent == base.max_concurrent, limit(new.max_concurrent));
    put_field(entry, "requests_per_minute", old.requests_per_minute != new.requests_per_minute, new.requests_per_minute == base.requests_per_minute, limit(new.requests_per_minute));
    // (A base other than the defaults is the built-in entry of the same profile.)
    if entry.is_empty() && base != ProviderConfig::default() {
        providers_mut(&mut doc)?.remove(id);
    }
    finish_doc(&doc, bom)
}

fn test_failed(error: String) -> TestProviderResult {
    TestProviderResult { ok: false, latency_ms: None, models: None, error: Some(error) }
}

/// Tests a provider entry that is not configured yet: its model list (and its key, where the list
/// does not need one), with `key` in memory only.
async fn probe_entry(id: &str, cfg: &ProviderConfig, key: Option<&str>) -> TestProviderResult {
    let mut c = cfg.clone();
    c.api_key = key.map(str::to_owned);
    let profile = ProviderProfile::for_config(&c);
    if key.is_none() && profile.requires_api_key {
        let var = cfg.api_key_env.as_deref().unwrap_or("its key variable");
        return test_failed(format!("no API key: paste one, or set {var}"));
    }
    // The probe never reads a variable on its own: `key` is the only key it may send (the caller
    // decided whether one already in the environment may go to this address).
    c.api_key_env = profile.default_api_key_env.map(|_| REMOVED_KEY_VAR.to_owned());
    let provider = match OpenAiCompatProvider::new(id, &c) {
        Ok(p) => p,
        Err(e) => return test_failed(redact_error(&e, key)),
    };
    let started = Instant::now();
    let mut latency = None;
    let outcome = tokio::time::timeout(TEST_TIMEOUT, async {
        let models = provider.refresh_models().await?;
        latency = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        provider.verify_key().await?;
        Ok::<_, ProviderError>(models)
    })
    .await;
    match outcome {
        Ok(Ok(models)) => TestProviderResult { ok: true, latency_ms: latency, models: Some(u32::try_from(models.len()).unwrap_or(u32::MAX)), error: None },
        Ok(Err(e)) => test_failed(redact_error(&e, key)),
        Err(_) => test_failed(format!("no answer within {} s", TEST_TIMEOUT.as_secs())),
    }
}

/// What `add_provider` adds: the entry, the variable its key is in, and the key it tests with.
struct NewProvider {
    cfg: ProviderConfig,
    var: String,
    key: Option<String>,
}

/// What `update_provider` changes (see [`HubInner::plan_provider_update`]).
struct ProviderUpdate {
    old: ProviderConfig,
    cfg: ProviderConfig,
    key: Option<String>,
    moved: bool,
    had_key: bool,
    old_var: String,
}

impl HubInner {
    /// The services `add_provider` knows by name.
    pub(crate) fn list_provider_presets(&self) -> Vec<ProviderPreset> {
        presets::PRESETS.iter().map(Preset::to_wire).collect()
    }

    pub(crate) async fn add_provider(
        self: &std::sync::Arc<Self>,
        id: &str,
        preset: Option<&str>,
        base_url: Option<&str>,
        api_key: Option<&str>,
        force: bool,
    ) -> HubResult<AddProviderResult> {
        // The connection test may take `TEST_TIMEOUT`: it runs without the settings lock, so
        // other settings changes go on meanwhile, and the entry is planned again (and must come
        // out the same) once the lock is back.
        let planned = {
            let _guard = self.settings_lock.lock().await;
            self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
            self.plan_new_provider(id, preset, base_url, api_key)?
        };
        let test = probe_entry(id, &planned.cfg, planned.key.as_deref()).await;
        if !test.ok && !force {
            return Ok(AddProviderResult { provider: id.to_owned(), added: false, test });
        }
        let _guard = self.settings_lock.lock().await;
        self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        let NewProvider { cfg, var, key } = self.plan_new_provider(id, preset, base_url, api_key)?;
        if cfg != planned.cfg || var != planned.var || key != planned.key {
            return Err(HubError::Invalid(format!(
                "the settings changed while provider `{id}` was tested; add it again"
            )));
        }
        let live = self.config();

        let current = self.config_text()?;
        let text = file_with_provider(&current, id, &cfg)?;
        if let Some(k) = api_key {
            let (dir, v, k) = (self.config_dir.clone(), var.clone(), k.to_owned());
            tokio::task::spawn_blocking(move || write_env_file(&dir, &v, Some(&k)))
                .await
                .map_err(|e| HubError::Internal(format!("writing the key failed: {e}")))??;
        }
        self.write_config_file(&text)?;

        let mut next = (*live).clone();
        next.providers.insert(id.to_owned(), cfg);
        if !next.shell.env_deny.iter().any(|d| same_var(d, &var)) {
            next.shell.env_deny.push(var.clone());
        }
        if let Some(k) = api_key {
            record_loaded_secret(&var);
            self.secrets.set(id, Some(KeyOverride::Set(k.to_owned())));
        }
        self.set_config(next);
        self.rebuild_providers();
        self.publish_provider_status(id);
        if test.ok {
            // The test just reached it: the answer waits for its models, so the provider serves
            // requests as soon as the caller hears it was added.
            self.refresh_models_of(vec![id.to_owned()]).await;
        } else {
            // Added despite a failed test (`force`): a dead endpoint must not hold the answer.
            self.spawn_model_refresh(vec![id.to_owned()]);
        }
        self.announce_config();
        Ok(AddProviderResult { provider: id.to_owned(), added: true, test })
    }

    /// The entry `add_provider` would add, from the configuration in effect.
    fn plan_new_provider(&self, id: &str, preset: Option<&str>, base_url: Option<&str>, api_key: Option<&str>) -> HubResult<NewProvider> {
        validate_provider_id(id)?;
        let live = self.config();
        if live.providers.contains_key(id) || self.providers().get(id).is_some() {
            return Err(HubError::Invalid(format!("a provider `{id}` exists already; pick another name")));
        }
        let preset = match preset {
            Some(p) => Some(presets::get(p).ok_or_else(|| HubError::Invalid(format!("unknown preset `{}`", redact_text(p))))?),
            None => None,
        };
        let base_url = match (base_url.map(str::trim).filter(|u| !u.is_empty()), preset) {
            (Some(u), _) => validate_base_url(u)?,
            (None, Some(p)) => p.base_url.to_owned(),
            (None, None) => return Err(HubError::Invalid("a base URL is needed (or a preset)".into())),
        };
        if let Some(k) = api_key {
            validate_key(k)?;
        }
        let env_file = env_file_names(&self.config_dir)?;
        let var = new_key_var(id, preset, &base_url, &live.providers, &env_file, api_key, &process_env);
        // Only the preset's conventional variable on the preset's own address may hold a key
        // already (any other variable `new_key_var` picks is unset); a key masked by
        // `remove_provider` stays masked.
        let reuse = api_key.is_none()
            && preset.is_some_and(|p| p.is_own_address(&base_url) && p.api_key_env.is_some_and(|v| same_var(v, &var)))
            && !matches!(self.secrets.get(id), Some(KeyOverride::Removed));
        let cfg = ProviderConfig {
            profile: ProfileKind::OpenaiCompat,
            preset: preset.map(|p| p.id.to_owned()),
            base_url,
            api_key_env: Some(var.clone()),
            // Curation is tuned to cloud lists; a local server lists only what the user pulled or
            // loaded (Ollama tags every id, `llama3.2:latest`), all of which they want to see.
            curate_models: !preset.is_some_and(|p| p.local),
            ..ProviderConfig::default()
        };
        let key = match api_key {
            Some(k) => Some(k.to_owned()),
            None if reuse => env_value(&var),
            None => None,
        };
        Ok(NewProvider { cfg, var, key })
    }

    pub(crate) async fn remove_provider(self: &std::sync::Arc<Self>, id: &str) -> HubResult<()> {
        let _guard = self.settings_lock.lock().await;
        self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        let live = self.config();
        let Some(cfg) = live.providers.get(id).cloned() else {
            return Err(HubError::ProviderNotFound(id.to_owned()));
        };
        if live.default_model.provider == id {
            return Err(HubError::Invalid(format!("`{id}` serves the default model; choose another default model first")));
        }
        let mut next = (*live).clone();
        next.providers.remove(id);
        // A provider without `api_key_env` may read another variable once this one is gone (two
        // providers of one profile: the one `key_var` moved off the shared default would take it
        // back, and with it a key that is not its own). It keeps the variable its key is in,
        // written out as its `api_key_env`.
        let pinned: Vec<(String, String)> = next
            .providers
            .iter()
            .filter(|(_, c)| named_var(c).is_none())
            .filter_map(|(other, c)| {
                let before = key_var(other, c, &live.providers);
                (!same_var(&before, &key_var(other, c, &next.providers))).then(|| (other.clone(), before))
            })
            .collect();
        for (other, var) in &pinned {
            if let Some(c) = next.providers.get_mut(other) {
                c.api_key_env = Some(var.clone());
            }
        }
        let current = self.config_text()?;
        let text = file_without_provider(&current, id, &pinned)?;
        self.write_config_file(&text)?;
        // The stored key goes too, unless another provider reads the same variable.
        let var = key_var(id, &cfg, &live.providers);
        let shared = live.providers.iter().any(|(other, c)| other != id && same_var(&key_var(other, c, &live.providers), &var));
        if !shared {
            let dir = self.config_dir.clone();
            let v = var.clone();
            tokio::task::spawn_blocking(move || write_env_file(&dir, &v, None))
                .await
                .map_err(|e| HubError::Internal(format!("removing the key failed: {e}")))??;
        }
        // As with `set_api_key(None)`: a value codado loaded from that `.env` line at start-up is
        // still in the process environment, and the same id added again must not quietly get it
        // back. A variable of the user's own environment (codado never wrote it) is left alone.
        let masked = !shared && env_value(&var).is_some() && loaded_from_env_file(&var);
        self.secrets.set(id, masked.then_some(KeyOverride::Removed));
        self.set_config(next);
        self.rebuild_providers_without(&[id]);
        self.announce_config();
        // Its models leave the model picker and models-cache.json, as `add_provider`'s arrive.
        let hub = self.clone();
        tokio::spawn(async move {
            crate::catalog::persist_and_announce(&hub).await;
        });
        Ok(())
    }

    pub(crate) async fn update_provider(
        self: &std::sync::Arc<Self>,
        id: &str,
        edit: &ProviderEdit,
        api_key: Option<&str>,
        force: bool,
    ) -> HubResult<UpdateProviderResult> {
        // As in `add_provider`: the connection test runs without the settings lock, and the change
        // is planned again (and must come out the same) once the lock is back.
        let planned = {
            let _guard = self.settings_lock.lock().await;
            self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
            self.plan_provider_update(id, edit, api_key)?
        };
        if planned.cfg == planned.old && api_key.is_none() {
            return Ok(UpdateProviderResult { provider: id.to_owned(), updated: true, test: None, key_cleared: false });
        }
        let connection_changed = planned.cfg.base_url != planned.old.base_url || planned.cfg.headers != planned.old.headers || api_key.is_some();
        let test = if connection_changed { Some(probe_entry(id, &planned.cfg, planned.key.as_deref()).await) } else { None };
        if test.as_ref().is_some_and(|t| !t.ok) && !force {
            return Ok(UpdateProviderResult { provider: id.to_owned(), updated: false, test, key_cleared: false });
        }
        let _guard = self.settings_lock.lock().await;
        self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        let ProviderUpdate { old, cfg, key, moved, had_key, old_var } = self.plan_provider_update(id, edit, api_key)?;
        if old != planned.old || cfg != planned.cfg || key != planned.key {
            return Err(HubError::Invalid(format!(
                "provider `{}` changed while it was tested; make the change again",
                redact_text(id)
            )));
        }
        let live = self.config();

        let current = self.config_text()?;
        let text = file_with_provider_update(&current, id, &old, &cfg)?;
        let mut next = (*live).clone();
        next.providers.insert(id.to_owned(), cfg.clone());
        let var = key_var(id, &cfg, &next.providers);
        if let Some(k) = api_key {
            let (dir, v, k) = (self.config_dir.clone(), var.clone(), k.to_owned());
            tokio::task::spawn_blocking(move || write_env_file(&dir, &v, Some(&k)))
                .await
                .map_err(|e| HubError::Internal(format!("writing the key failed: {e}")))??;
        }
        self.write_config_file(&text)?;

        if !next.shell.env_deny.iter().any(|d| same_var(d, &var)) {
            next.shell.env_deny.push(var.clone());
        }
        if moved {
            // A key set at run time belongs to the old address, as the old variable's value does
            // (left where it is, in `.env` or the environment, where this provider no longer reads).
            self.secrets.set(id, api_key.map(|k| KeyOverride::Set(k.to_owned())));
        } else if let Some(k) = api_key {
            // As with `set_api_key`: the providers config.toml points at the same variable by
            // name get it too (they would read it after a restart anyway).
            for (other, c) in &next.providers {
                if other == id || same_var(&key_var(other, c, &next.providers), &old_var) {
                    self.secrets.set(other, Some(KeyOverride::Set(k.to_owned())));
                }
            }
        }
        if api_key.is_some() {
            record_loaded_secret(&var);
        }
        self.set_config(next);
        if connection_changed {
            // What was learned about the old connection (a rejected key, a rate limit) is gone.
            self.health.reset(id);
            if let Some(t) = test.as_ref().filter(|t| t.ok) {
                self.health.success(id, t.latency_ms);
            }
        }
        self.rebuild_providers();
        self.publish_provider_status(id);
        self.spawn_model_refresh(vec![id.to_owned()]);
        self.announce_config();
        Ok(UpdateProviderResult { provider: id.to_owned(), updated: true, test, key_cleared: moved && had_key && key.is_none() })
    }

    /// The entry `update_provider` would write, from the configuration in effect.
    fn plan_provider_update(&self, id: &str, edit: &ProviderEdit, api_key: Option<&str>) -> HubResult<ProviderUpdate> {
        let live = self.config();
        let Some(old) = live.providers.get(id).cloned() else {
            return Err(HubError::ProviderNotFound(id.to_owned()));
        };
        if let Some(k) = api_key {
            validate_key(k)?;
        }
        let base_url = match edit.base_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => validate_base_url(u)?,
            None => old.base_url.clone(),
        };
        let moved = base_url != old.base_url && !same_origin(&address(&old), &base_url);
        if old.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()) && (moved || api_key.is_some()) {
            return Err(HubError::Invalid(format!(
                "the key of provider `{}` is set in config.toml (`api_key`); change {} there",
                redact_text(id),
                if moved { "its address" } else { "it" }
            )));
        }
        let mut cfg = ProviderConfig {
            base_url,
            headers: edited_headers(&old.headers, edit.headers.as_ref(), moved)?,
            model_filter: match &edit.model_filter {
                Some(f) => validate_filter(f)?,
                None => old.model_filter.clone(),
            },
            curate_models: edit.curate_models.unwrap_or(old.curate_models),
            discover_models: edit.discover_models.unwrap_or(old.discover_models),
            max_concurrent: edit.max_concurrent.map_or(old.max_concurrent, |n| (n > 0).then_some(n)),
            requests_per_minute: edit.requests_per_minute.map_or(old.requests_per_minute, |n| (n > 0).then_some(n)),
            ..old.clone()
        };
        let old_var = key_var(id, &old, &live.providers);
        let had_key = resolve_key(id, &old, &live.providers, &self.secrets).is_some();
        // On a different origin the entry reads a new variable, picked as for `add_provider`: free
        // (nothing already set can reach it) unless it is that address's own conventional one, so
        // the key it had stays behind. On the same origin its key goes on working.
        let key = if moved {
            let others: BTreeMap<String, ProviderConfig> =
                live.providers.iter().filter(|(other, _)| other.as_str() != id).map(|(o, c)| (o.clone(), c.clone())).collect();
            let env_file = env_file_names(&self.config_dir)?;
            let own = own_key_var(id, &old, &cfg.base_url);
            let var = free_key_var(id, own.as_deref(), &others, &env_file, api_key, &process_env);
            let reuse = api_key.is_none()
                && own.as_deref().is_some_and(|o| same_var(o, &var))
                && !matches!(self.secrets.get(id), Some(KeyOverride::Removed));
            cfg.api_key_env = Some(var.clone());
            match api_key {
                Some(k) => Some(k.to_owned()),
                None if reuse => env_value(&var),
                None => None,
            }
        } else {
            api_key.map(str::to_owned).or_else(|| resolve_key(id, &old, &live.providers, &self.secrets))
        };
        Ok(ProviderUpdate { old, cfg, key, moved, had_key, old_var })
    }

    pub(crate) fn config_view(&self) -> ConfigView {
        // The configuration and its revision together: a list saved from this view must not pass
        // the revision check with another change already in effect.
        let (config, revision) = self.config_with_revision();
        let mut view = config_view(&config, &self.secrets);
        view.revision = revision;
        view.notices = self.config_guard().notices();
        view
    }

    /// The key provider `id` uses (see [`resolve_key`]); `None` for a provider that is not in the
    /// configuration.
    pub(crate) fn provider_key(&self, id: &str) -> Option<String> {
        let config = self.config();
        config.providers.get(id).and_then(|c| resolve_key(id, c, &config.providers, &self.secrets))
    }

    /// Announces the current configuration to every client.
    pub(crate) fn announce_config(&self) {
        self.bus.emit(codado_core::protocol::Event::ConfigUpdated { config: Box::new(self.config_view()) });
    }

    pub(crate) async fn update_config(self: &std::sync::Arc<Self>, patch: Value, base_revision: Option<u64>) -> HubResult<ConfigView> {
        let _guard = self.settings_lock.lock().await;
        // config.toml changed between the check for a hand edit and the write (saved meanwhile):
        // the change is made again on top of the new version (and refused as stale when the client
        // built it on a revision, which the new version moves on).
        let mut tries = 0;
        loop {
            match self.update_config_once(&patch, base_revision).await {
                Err(HubError::Stale(m)) if m == crate::config_watch::CONFIG_BUSY && tries < 2 => {
                    tries += 1;
                    tokio::time::sleep(crate::config_watch::CLIENT_SETTLE).await;
                }
                other => return other,
            }
        }
    }

    /// [`HubInner::update_config`] once; the caller holds `settings_lock`.
    async fn update_config_once(self: &std::sync::Arc<Self>, patch: &Value, base_revision: Option<u64>) -> HubResult<ConfigView> {
        let patch = patch.clone();
        // A hand edit first: the patch goes on top of it, and never writes over it.
        self.reload_if_edited(crate::config_watch::ReloadMode::Client).await;
        let (live, revision) = self.config_with_revision();
        if let Some(base) = base_revision
            && base != revision
        {
            return Err(HubError::Stale(
                "the settings changed since this change was made (config.toml was edited, or another window changed them); read them again and retry".into(),
            ));
        }
        check_patch(&patch, &live.providers)?;
        let next = patched_config(&live, &patch)?;
        if patch.get("agent_models").is_some() {
            crate::agent_models::clean(next.agent_models.clone()).map_err(HubError::Invalid)?;
        }
        if patch.get("default_model").is_some_and(|v| !v.is_null()) && self.providers().get(&next.default_model.provider).is_none() {
            return Err(HubError::Invalid(format!(
                "default_model {}: provider `{}` is not configured",
                next.default_model, next.default_model.provider
            )));
        }
        let current = self.config_text()?;
        let text = patched_file(&current, &patch, &live)?;
        self.write_config_file(&text)?;
        let providers_changed = next.providers != live.providers;
        let changed: Vec<String> = next
            .providers
            .iter()
            .filter(|(id, p)| live.providers.get(*id) != Some(*p))
            .map(|(id, _)| id.clone())
            .collect();
        self.set_config(next);
        if providers_changed {
            self.rebuild_providers();
            for id in &changed {
                self.publish_provider_status(id);
            }
            self.spawn_model_refresh(changed);
        }
        self.announce_config();
        Ok(self.config_view())
    }

    pub(crate) async fn set_api_key(self: &std::sync::Arc<Self>, provider: &str, key: Option<&str>) -> HubResult<SetApiKeyResult> {
        let _guard = self.settings_lock.lock().await;
        let live = self.config();
        let Some(cfg) = live.providers.get(provider).cloned() else {
            return Err(HubError::ProviderNotFound(provider.to_owned()));
        };
        if let Some(k) = key {
            validate_key(k)?;
        }
        if cfg.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()) {
            return Err(HubError::Invalid(format!(
                "the key of provider `{provider}` is set in config.toml (`api_key`); change it there"
            )));
        }
        let var = key_var(provider, &cfg, &live.providers);
        let dir = self.config_dir.clone();
        let (v, k) = (var.clone(), key.map(str::to_owned));
        tokio::task::spawn_blocking(move || write_env_file(&dir, &v, k.as_deref()))
            .await
            .map_err(|e| HubError::Internal(format!("writing the key failed: {e}")))??;
        let value = match key {
            Some(k) => {
                record_loaded_secret(&var);
                Some(KeyOverride::Set(k.to_owned()))
            }
            // A value codado loaded from `.env` at start-up is masked; a variable of the user's own
            // environment (codado never wrote it) keeps working.
            None if env_value(&var).is_some() && loaded_from_env_file(&var) => Some(KeyOverride::Removed),
            None => None,
        };
        // The key goes to this provider, and to the others config.toml points at the same
        // variable by name (they would read the new value after a restart anyway). Providers of
        // the same profile without an `api_key_env` each have their own variable (see `key_var`).
        let sharing: Vec<String> = live
            .providers
            .iter()
            .filter(|(id, c)| id.as_str() == provider || same_var(&key_var(id, c, &live.providers), &var))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &sharing {
            self.secrets.set(id, value.clone());
        }
        // No child process may ever see the variable (the key itself never enters the process
        // environment; this also covers a value loaded at start-up).
        if !live.shell.env_deny.iter().any(|d| same_var(d, &var)) {
            let mut next = (*live).clone();
            next.shell.env_deny.push(var.clone());
            self.set_config(next);
        }
        self.rebuild_providers();
        for id in &sharing {
            self.publish_provider_status(id);
        }
        if key.is_some() {
            self.spawn_model_refresh(sharing.clone());
        }
        self.announce_config();
        let status = KeyStatus::of(resolve_key(provider, &cfg, &live.providers, &self.secrets).as_deref());
        Ok(SetApiKeyResult { provider: provider.to_owned(), has_api_key: status.has_api_key, api_key_hint: status.api_key_hint })
    }

    /// Brings the search runtime in line with the configuration and the keys. DeepSeek search uses
    /// the key of a provider that talks to DeepSeek's own address, so a key meant for a proxy or
    /// another service never goes to DeepSeek, and is never sent anywhere else either.
    pub(crate) fn refresh_search(&self) {
        let config = self.config();
        let search = &self.policy.search;
        search.set_settings(config.search.clone());
        let deepseek = config
            .providers
            .iter()
            .filter(|(_, c)| c.profile == ProfileKind::Deepseek && same_origin(&address(c), DEEPSEEK_ADDRESS))
            .find_map(|(id, c)| resolve_key(id, c, &config.providers, &self.secrets));
        search.set_key(SearchEngine::DeepSeek, deepseek.map_or(SearchKey::Removed, SearchKey::Set));
    }

    pub(crate) fn list_search_engines(&self) -> ListSearchEnginesResult {
        ListSearchEnginesResult { engines: self.policy.search.statuses(&SearchEndpoints::default()) }
    }

    pub(crate) async fn set_search_key(self: &std::sync::Arc<Self>, id: &str, key: Option<&str>) -> HubResult<SetSearchKeyResult> {
        let _guard = self.settings_lock.lock().await;
        let Some(engine) = SearchEngine::from_id(id) else {
            return Err(HubError::Invalid(format!("`{}` is not a search engine", redact_text(id))));
        };
        if engine == SearchEngine::DeepSeek {
            return Err(HubError::Invalid("DeepSeek search uses the DeepSeek provider's key; set it under Providers".into()));
        }
        let Some(var) = engine.key_var() else {
            return Err(HubError::Invalid(format!("{} does not use a key", engine.label())));
        };
        if let Some(k) = key {
            validate_key(k)?;
        }
        let dir = self.config_dir.clone();
        let k = key.map(str::to_owned);
        tokio::task::spawn_blocking(move || write_env_file(&dir, var, k.as_deref()))
            .await
            .map_err(|e| HubError::Internal(format!("writing the key failed: {e}")))??;
        let value = match key {
            Some(k) => {
                record_loaded_secret(var);
                SearchKey::Set(k.to_owned())
            }
            // As with a provider's key: a value codado loaded from `.env` at start-up is masked, a
            // variable of the user's own environment keeps working.
            None if env_value(var).is_some() && loaded_from_env_file(var) => SearchKey::Removed,
            None => SearchKey::FromEnv,
        };
        self.policy.search.set_key(engine, value);
        // No child process may ever see the variable (`*_API_KEY` and `*_TOKEN` are already kept
        // from them by name; this also covers a daemon started with other rules).
        let live = self.config();
        if !live.shell.env_deny.iter().any(|d| same_var(d, var)) {
            let mut next = (*live).clone();
            next.shell.env_deny.push(var.to_owned());
            self.set_config(next);
        }
        self.announce_config();
        let status = KeyStatus::of(self.policy.search.key(engine).as_deref());
        Ok(SetSearchKeyResult { engine: engine.id().to_owned(), has_api_key: status.has_api_key, api_key_hint: status.api_key_hint })
    }

    pub(crate) async fn test_search_engine(self: &std::sync::Arc<Self>, id: &str) -> HubResult<TestSearchEngineResult> {
        let Some(engine) = SearchEngine::from_id(id) else {
            return Err(HubError::Invalid(format!("`{}` is not a search engine", redact_text(id))));
        };
        Ok(codado_tools::test_search_engine(engine, &SearchEndpoints::default(), &self.policy).await)
    }

    pub(crate) async fn test_provider(self: &std::sync::Arc<Self>, id: &str) -> HubResult<TestProviderResult> {
        let Some(provider) = self.providers().get(id) else {
            return Err(HubError::ProviderNotFound(id.to_owned()));
        };
        let config = self.config();
        let key = self.provider_key(id);
        if let Some(cfg) = config.providers.get(id) {
            let profile = ProviderProfile::for_config(cfg);
            // Without a key there is nothing to test (the model list would come from the built-in
            // catalog, or for OpenRouter from a public list that says nothing about chatting).
            if key.is_none() && profile.requires_api_key {
                let message = format!("no API key: set one in Settings (stored as {})", key_var(id, cfg, &config.providers));
                self.health.failure(id, "no_api_key", &message, Some(false));
                self.publish_provider_status(id);
                return Ok(TestProviderResult { ok: false, latency_ms: None, models: None, error: Some(message) });
            }
        }
        let started = Instant::now();
        let mut latency = None;
        // The model list first, then the key check of providers whose list does not need the key
        // (OpenRouter's `GET /key`); `latency_ms` stays the time to the model list.
        let outcome = tokio::time::timeout(TEST_TIMEOUT, async {
            let models = provider.refresh_models().await?;
            latency = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
            provider.verify_key().await?;
            Ok::<_, ProviderError>(models)
        })
        .await;
        let latency = latency.unwrap_or_else(|| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        let result = match outcome {
            Ok(Ok(models)) => {
                self.health.success(id, Some(latency));
                crate::catalog::persist_and_announce(self).await;
                TestProviderResult { ok: true, latency_ms: Some(latency), models: Some(u32::try_from(models.len()).unwrap_or(u32::MAX)), error: None }
            }
            Ok(Err(e)) => {
                self.health.record_error(id, &e, key.as_deref());
                TestProviderResult { ok: false, latency_ms: None, models: None, error: Some(redact_error(&e, key.as_deref())) }
            }
            Err(_) => {
                let message = format!("no answer within {} s", TEST_TIMEOUT.as_secs());
                self.health.failure(id, "timeout", &message, Some(false));
                TestProviderResult { ok: false, latency_ms: None, models: None, error: Some(message) }
            }
        };
        self.publish_provider_status(id);
        Ok(result)
    }

    /// Rebuilds the providers from the configuration in effect and the in-memory keys. Providers
    /// a test registered itself (not in the configuration) are kept; with a registry a test passed
    /// in, no configured provider it left out is added.
    pub(crate) fn rebuild_providers(&self) {
        self.rebuild_providers_without(&[]);
    }

    /// [`Self::rebuild_providers`], dropping `removed` too: once out of the configuration, a
    /// provider `remove_provider` just took out would otherwise look like one a test registered,
    /// and stay (its models with it, in the picker and the cache).
    pub(crate) fn rebuild_providers_without(&self, removed: &[&str]) {
        let config = self.config();
        let old = self.providers();
        let (fresh, failed) = build_registry(&config, &self.secrets);
        let mut next = if self.providers_from_config {
            fresh
        } else {
            let mut kept = ProviderRegistry::new();
            for id in old.provider_ids().into_iter().filter(|id| !removed.contains(&id.as_str())) {
                if let Some(p) = fresh.get(&id).or_else(|| old.get(&id)) {
                    kept.register(p);
                }
            }
            kept
        };
        for id in old.provider_ids() {
            if next.get(&id).is_none()
                && !config.providers.contains_key(&id)
                && !removed.contains(&id.as_str())
                && let Some(p) = old.get(&id)
            {
                next.register(p);
            }
        }
        // The new instances start from what the old ones had discovered.
        next.seed_models(old.list_models());
        self.set_providers(next, failed);
        // A provider's key may have changed, and DeepSeek search borrows one.
        self.refresh_search();
    }

    /// Re-fetches the model lists of `ids` in the background, then announces the catalog.
    pub(crate) fn spawn_model_refresh(self: &std::sync::Arc<Self>, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let hub = self.clone();
        tokio::spawn(async move { hub.refresh_models_of(ids).await });
    }

    /// Discovers the models of `ids` again (each bounded by `TEST_TIMEOUT`), then stores and
    /// announces the merged list.
    pub(crate) async fn refresh_models_of(self: &std::sync::Arc<Self>, ids: Vec<String>) {
        let providers = self.providers();
        for id in ids {
            let Some(p) = providers.get(&id) else { continue };
            let discover = self.config().providers.get(&id).is_none_or(|c| c.discover_models);
            if !discover {
                continue;
            }
            match tokio::time::timeout(TEST_TIMEOUT, p.refresh_models()).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::debug!(provider = %id, "model refresh after a settings change failed: {}", redact_error(&e, None)),
                Err(_) => tracing::debug!(provider = %id, "model refresh after a settings change timed out"),
            }
            self.publish_provider_status(&id);
        }
        crate::catalog::persist_and_announce(self).await;
    }
}


// ---- the browser tool: browser_status, install_browser, clear_browser_profile, set_solver_key,
// test_solver, set/remove/reveal_browser_login ---------------------------------------------------

use codado_core::protocol::{BrowserLogin, BrowserLoginsResult, BrowserStatusResult, FoundBrowser, RevealBrowserLoginResult, SetSolverKeyResult, SolverStatus, TestSolverResult};
use codado_tools::browser::{launch, logins, solver};

/// Longest saved-login name and user name `set_browser_login` accepts.
const MAX_LOGIN_NAME: usize = 60;
const MAX_LOGIN_USERNAME: usize = 200;

/// Whether `install_browser` is downloading now (one at a time).
static INSTALLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn found_view(f: &launch::Found) -> FoundBrowser {
    FoundBrowser { name: f.name.clone(), path: f.path.to_string_lossy().into_owned(), source: f.source.to_owned() }
}

fn login_view(l: logins::Login) -> BrowserLogin {
    BrowserLogin { name: l.name, site: l.site, username: l.username, created_at: l.created_at, generated: l.generated }
}

/// Bytes under `dir` (not following links).
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

fn plain_text(what: &str, value: &str, max: usize) -> HubResult<String> {
    let v = value.trim();
    if v.chars().count() > max || v.chars().any(char::is_control) {
        return Err(HubError::Invalid(format!("the {what} must be at most {max} characters, on one line")));
    }
    Ok(v.to_owned())
}

impl HubInner {
    fn browser_logins(&self) -> HubResult<logins::Logins> {
        self.policy.browser.logins().ok_or_else(|| HubError::Internal("no saved-logins file".into()))
    }

    fn login_list(&self) -> HubResult<Vec<BrowserLogin>> {
        let store = self.browser_logins()?;
        Ok(store.list().map_err(HubError::Internal)?.into_iter().map(login_view).collect())
    }

    pub(crate) async fn browser_status(&self) -> HubResult<BrowserStatusResult> {
        let config = self.config();
        let settings = self.policy.browser.clone();
        let (data, path) = (self.data_dir.clone(), config.browser.path.clone());
        let (found, profile_bytes) = tokio::task::spawn_blocking(move || (launch::all_found(&path, &data), dir_size(&data.join("browser").join("profile"))))
            .await
            .map_err(|e| HubError::Internal(e.to_string()))?;
        let browser = if config.browser.path.trim().is_empty() { found.first() } else { found.iter().find(|f| f.source == "config") };
        let solvers = solver::SERVICES
            .iter()
            .map(|s| {
                let status = KeyStatus::of(settings.solver.key(*s).as_deref());
                SolverStatus {
                    id: s.id().to_owned(),
                    label: s.label().to_owned(),
                    has_api_key: status.has_api_key,
                    api_key_hint: status.api_key_hint,
                    key_var: s.key_var().to_owned(),
                    key_url: s.key_url().to_owned(),
                    note: s.note().to_owned(),
                }
            })
            .collect();
        Ok(BrowserStatusResult {
            browser: browser.map(found_view),
            found: found.iter().map(found_view).collect(),
            running: codado_tools::browser::running(),
            profile_bytes,
            can_install: codado_tools::browser::can_install(),
            solvers,
            spent_today_usd: settings.spent_today(),
            logins: self.login_list()?,
        })
    }

    pub(crate) async fn install_browser(&self) -> HubResult<BrowserStatusResult> {
        use std::sync::atomic::Ordering;
        if INSTALLING.swap(true, Ordering::SeqCst) {
            return Err(HubError::Invalid("Chrome for Testing is already downloading".into()));
        }
        let r = codado_tools::browser::install_chrome_for_testing(&self.data_dir, None).await;
        INSTALLING.store(false, Ordering::SeqCst);
        r.map_err(|e| HubError::Internal(format!("could not install Chrome for Testing: {e}")))?;
        self.announce_config();
        self.browser_status().await
    }

    pub(crate) async fn clear_browser_profile(&self) -> HubResult<BrowserStatusResult> {
        codado_tools::browser::shutdown().await;
        let profile = self.data_dir.join("browser").join("profile");
        tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&profile) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(HubError::Internal(format!("could not delete {}: {e}", profile.display()))),
            _ => Ok(()),
        })
        .await
        .map_err(|e| HubError::Internal(e.to_string()))??;
        self.announce_config();
        self.browser_status().await
    }

    pub(crate) async fn set_solver_key(&self, id: &str, key: Option<&str>) -> HubResult<SetSolverKeyResult> {
        let _guard = self.settings_lock.lock().await;
        let Some(service) = solver::Service::parse(id) else {
            return Err(HubError::Invalid(format!("`{}` is not a captcha-solving service (2captcha, capmonster)", redact_text(id))));
        };
        if let Some(k) = key {
            validate_key(k)?;
        }
        let var = service.key_var();
        let dir = self.config_dir.clone();
        let k = key.map(str::to_owned);
        tokio::task::spawn_blocking(move || write_env_file(&dir, var, k.as_deref()))
            .await
            .map_err(|e| HubError::Internal(format!("writing the key failed: {e}")))??;
        let value = match key {
            Some(k) => {
                record_loaded_secret(var);
                solver::Key::Set(k.to_owned())
            }
            None if env_value(var).is_some() && loaded_from_env_file(var) => solver::Key::Removed,
            None => solver::Key::FromEnv,
        };
        self.policy.browser.solver.set_key(service, value);
        let live = self.config();
        if !live.shell.env_deny.iter().any(|d| same_var(d, var)) {
            let mut next = (*live).clone();
            next.shell.env_deny.push(var.to_owned());
            self.set_config(next);
        }
        self.announce_config();
        let status = KeyStatus::of(self.policy.browser.solver.key(service).as_deref());
        Ok(SetSolverKeyResult { service: service.id().to_owned(), has_api_key: status.has_api_key, api_key_hint: status.api_key_hint })
    }

    pub(crate) async fn test_solver(&self, id: &str) -> HubResult<TestSolverResult> {
        let Some(service) = solver::Service::parse(id) else {
            return Err(HubError::Invalid(format!("`{}` is not a captcha-solving service (2captcha, capmonster)", redact_text(id))));
        };
        let r = tokio::time::timeout(TEST_TIMEOUT, solver::balance(&self.policy.browser.solver, service, None)).await;
        Ok(match r {
            Ok(Ok(balance)) => TestSolverResult { ok: true, balance_usd: Some(balance), error: None },
            Ok(Err(e)) => TestSolverResult { ok: false, balance_usd: None, error: Some(e) },
            Err(_) => TestSolverResult { ok: false, balance_usd: None, error: Some(format!("no answer within {} s", TEST_TIMEOUT.as_secs())) },
        })
    }

    pub(crate) async fn set_browser_login(&self, name: &str, site: &str, username: &str, password: Option<&str>) -> HubResult<BrowserLoginsResult> {
        let _guard = self.settings_lock.lock().await;
        let name = plain_text("login name", name, MAX_LOGIN_NAME)?;
        if name.is_empty() {
            return Err(HubError::Invalid("the login needs a name".into()));
        }
        let username = plain_text("user name", username, MAX_LOGIN_USERNAME)?;
        let Some(site) = codado_tools::browser::site::normalize_site(site) else {
            return Err(HubError::Invalid(format!("`{}` is not a site: give a domain like github.com (or localhost:3000)", redact_text(site))));
        };
        let store = self.browser_logins()?;
        let existing = store.get(&name).map_err(HubError::Internal)?;
        let password = match password {
            Some(p) if p.is_empty() || p.chars().any(|c| c == '\n' || c == '\r') => {
                return Err(HubError::Invalid("the password must be one line, not empty".into()));
            }
            Some(p) => p.to_owned(),
            None if existing.is_some() => String::new(),
            None => return Err(HubError::Invalid("a new login needs a password".into())),
        };
        let created_at = existing.as_ref().map_or_else(codado_core::now_ms, |l| l.created_at);
        let generated = existing.as_ref().is_some_and(|l| l.generated) && password.is_empty();
        let login = logins::Login { name, site, username, password, created_at, generated };
        tokio::task::spawn_blocking(move || store.put(login)).await.map_err(|e| HubError::Internal(e.to_string()))?.map_err(HubError::Invalid)?;
        self.announce_config();
        Ok(BrowserLoginsResult { logins: self.login_list()? })
    }

    pub(crate) async fn remove_browser_login(&self, name: &str) -> HubResult<BrowserLoginsResult> {
        let _guard = self.settings_lock.lock().await;
        let store = self.browser_logins()?;
        let n = name.to_owned();
        let removed = tokio::task::spawn_blocking(move || store.remove(&n)).await.map_err(|e| HubError::Internal(e.to_string()))?.map_err(HubError::Internal)?;
        if !removed {
            return Err(HubError::NotFound(format!("no saved login named `{}`", redact_text(name))));
        }
        self.announce_config();
        Ok(BrowserLoginsResult { logins: self.login_list()? })
    }

    pub(crate) async fn reveal_browser_login(&self, name: &str) -> HubResult<RevealBrowserLoginResult> {
        let store = self.browser_logins()?;
        let Some(l) = store.get(name).map_err(HubError::Internal)? else {
            return Err(HubError::NotFound(format!("no saved login named `{}`", redact_text(name))));
        };
        Ok(RevealBrowserLoginResult { name: l.name, username: l.username, password: codado_core::protocol::ApiKey::new(l.password) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `.env` linked to a file elsewhere (a workspace's own `.env`) never gets a key written
    /// there: the link is replaced by codado's own file.
    #[test]
    fn a_key_is_never_written_through_a_linked_env_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let workspace = dir.path().join("project.env");
        std::fs::write(&workspace, "PROJECT_SETTING=1\n").unwrap();
        let link = config.join(".env");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&workspace, &link).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(&workspace, &link) {
            eprintln!("skipped: cannot create a symbolic link here ({e})");
            return;
        }
        write_env_file(&config, "GROQ_API_KEY", Some("gsk-secret-1")).unwrap();
        assert_eq!(std::fs::read_to_string(&workspace).unwrap(), "PROJECT_SETTING=1\n", "the linked file is untouched");
        assert!(!std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is replaced");
        let own = std::fs::read_to_string(&link).unwrap();
        assert!(own.contains("GROQ_API_KEY=gsk-secret-1"), "{own}");
    }

    #[test]
    fn provider_ids_and_addresses_for_add_provider() {
        for ok in ["groq", "my-llm", "a", "openai2"] {
            assert!(validate_provider_id(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "Groq", "a/b", "a b", "a.b", &"x".repeat(33)] {
            assert!(validate_provider_id(bad).is_err(), "{bad}");
        }
        assert_eq!(validate_base_url("https://api.groq.com/openai/v1/").unwrap(), "https://api.groq.com/openai/v1");
        for ok in ["http://localhost:11434/v1", "http://127.0.0.1:1234/v1", "http://192.168.1.20:8000/v1", "http://10.0.0.5/v1", "http://[::1]:8080/v1", "http://gpu-box.local:8000/v1", "http://100.88.1.2:11434/v1"] {
            assert!(validate_base_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://api.example.com/v1",
            "http://169.254.169.254/latest",
            "https://169.254.169.254/latest",
            "https://metadata.google.internal/computeMetadata/v1",
            "http://[fe80::1]/v1",
            "https://user:pw@api.example.com/v1",
            "https://api.example.com/v1?key=abc",
            "https://api.example.com/v1#x",
            "ftp://host/v1",
            "http://0.0.0.0:8000/v1",
            "not a url",
        ] {
            assert!(validate_base_url(bad).is_err(), "{bad}");
        }
        let e = validate_base_url("https://user:hunter2@api.example.com/v1").unwrap_err().to_string();
        assert!(!e.contains("hunter2"), "{e}");
    }

    /// A process environment made of `pairs`.
    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |v: &str| pairs.iter().find(|(n, _)| same_var(n, v)).map(|(_, x)| (*x).to_owned())
    }

    #[test]
    fn a_new_provider_gets_its_own_key_variable() {
        let groq = presets::get("groq");
        let groq_url = "https://api.groq.com/openai/v1";
        let none = env_of(&[]);
        let mut providers = BTreeMap::new();
        assert_eq!(new_key_var("groq", groq, groq_url, &providers, &[], None, &none), "GROQ_API_KEY");
        providers.insert("groq".to_owned(), ProviderConfig { api_key_env: Some("GROQ_API_KEY".into()), ..ProviderConfig::default() });
        // A second Groq entry must not read the first one's key.
        assert_eq!(new_key_var("groq-work", groq, groq_url, &providers, &[], None, &none), "GROQ_WORK_API_KEY");
        assert_eq!(new_key_var("box", None, "http://127.0.0.1:1/v1", &providers, &[], None, &none), "BOX_API_KEY");
    }

    #[test]
    fn a_key_already_in_the_environment_only_reaches_the_presets_own_address() {
        let openai = presets::get("openai");
        let (own, elsewhere) = ("https://api.openai.com/v1", "http://127.0.0.1:8080/v1");
        let none = BTreeMap::new();
        let exported = env_of(&[("OPENAI_API_KEY", "sk-exported-0123456789"), ("BOX_API_KEY", "sk-box-0123456789")]);
        // The service the key was made for: the exported key is used.
        assert_eq!(new_key_var("openai", openai, own, &none, &[], None, &exported), "OPENAI_API_KEY");
        // Anywhere else nothing already set is read, not even through `<ID>_API_KEY`.
        assert_eq!(new_key_var("openai", openai, elsewhere, &none, &[], None, &exported), "OPENAI_API_KEY_2");
        assert_eq!(new_key_var("box", None, elsewhere, &none, &[], None, &exported), "BOX_API_KEY_2");
        // A value codado loaded from a `.env` line deleted since is a removed key, not an exported one.
        let leftover = env_of(&[("OPENAI_API_KEY", "sk-removed-0123456789"), (config_load::LOADED_SECRETS_VAR, "X,OPENAI_API_KEY")]);
        assert_eq!(new_key_var("openai", openai, own, &none, &[], None, &leftover), "OPENAI_API_KEY_2");
        assert_eq!(new_key_var("openai", openai, own, &none, &["OPENAI_API_KEY".into()], None, &leftover), "OPENAI_API_KEY", "still in .env");
    }

    #[test]
    fn key_variables_never_collide() {
        let openai = presets::get("openai");
        let own = "https://api.openai.com/v1";
        let none = env_of(&[]);
        // The OpenAI preset added as `work` takes the conventional variable; added again as
        // `openai`, its `<ID>_API_KEY` is that same variable, so it gets the next one.
        let mut providers = BTreeMap::new();
        let work = new_key_var("work", openai, own, &providers, &[], None, &none);
        assert_eq!(work, "OPENAI_API_KEY");
        providers.insert("work".to_owned(), ProviderConfig { preset: Some("openai".into()), api_key_env: Some(work.clone()), ..ProviderConfig::default() });
        let second = new_key_var("openai", openai, own, &providers, &[], Some("sk-pasted-0123456789"), &none);
        assert!(!same_var(&second, &work), "{second}");
        // A hand-written entry reading `<ID>_API_KEY` by fallback owns that variable too.
        let hand: BTreeMap<String, ProviderConfig> = [("openai".to_owned(), ProviderConfig { base_url: "http://127.0.0.1:1/v1".into(), ..ProviderConfig::default() })].into();
        assert_eq!(new_key_var("work", openai, own, &hand, &[], None, &none), "WORK_API_KEY");
        // A `.env` line nobody owns is not taken over (it would be read after a restart).
        assert_eq!(new_key_var("box", None, "http://127.0.0.1:1/v1", &BTreeMap::new(), &["BOX_API_KEY".into()], Some("sk-pasted-0123456789"), &none), "BOX_API_KEY_2");
        // A pasted key never goes to a variable the environment sets to something else (`.env`
        // does not override it, so the pasted key would be lost at the next start).
        let set = env_of(&[("BOX_API_KEY", "sk-other-0123456789")]);
        let empty = BTreeMap::new();
        assert_eq!(new_key_var("box", None, "http://127.0.0.1:1/v1", &empty, &[], Some("sk-pasted-0123456789"), &set), "BOX_API_KEY_2");
        assert_eq!(new_key_var("box", None, "http://127.0.0.1:1/v1", &empty, &[], Some("sk-other-0123456789"), &set), "BOX_API_KEY", "the same key");
    }

    #[test]
    fn a_provider_that_needs_no_key_works_without_one() {
        let secrets = Secrets::default();
        let local = ProviderConfig { preset: Some("ollama".into()), base_url: "http://localhost:11434/v1".into(), api_key_env: Some("CODADO_SURELY_UNSET_OLLAMA_KEY".into()), ..ProviderConfig::default() };
        let all: BTreeMap<String, ProviderConfig> = [("ollama".to_owned(), local.clone())].into();
        let eff = effective_provider("ollama", &local, &all, &secrets);
        assert_eq!((eff.api_key, eff.api_key_env), (None, None), "no variable left to fail on");
        // One that needs a key still names it (and fails with "no API key" rather than asking).
        let cloud = ProviderConfig { preset: Some("openai".into()), base_url: "http://127.0.0.1:1/v1".into(), ..local };
        let eff = effective_provider("cloud", &cloud, &all, &secrets);
        assert_eq!(eff.api_key_env.as_deref(), Some("CODADO_SURELY_UNSET_OLLAMA_KEY"));
    }

    /// config.toml as a user writes it: a BOM, comments above, beside and below keys, keys in an
    /// order of their own, settings codado does not know.
    const COMMENTED: &str = "\u{feff}# my codado settings\ndefault_effort = \"high\"   # thinking budget\npermission_mode = \"ask_writes\"\n\n# keep these\n[limits]\nmax_steps = 7 # enough\n\n[ui]\n# the look\ntheme = \"dark\"\nfuture_key = \"kept\"\n";

    fn ollama() -> ProviderConfig {
        ProviderConfig {
            profile: ProfileKind::OpenaiCompat,
            preset: Some("ollama".into()),
            base_url: "http://localhost:11434/v1".into(),
            api_key_env: Some("OLLAMA_API_KEY".into()),
            curate_models: false,
            ..ProviderConfig::default()
        }
    }

    #[test]
    fn a_commented_config_keeps_everything_through_add_edit_and_remove() {
        let cfg = ollama();
        // Add: the user's text stays byte for byte, followed by the new entry alone.
        let added = file_with_provider(COMMENTED, "ollama", &cfg).unwrap();
        assert!(added.starts_with(COMMENTED), "{added}");
        let tail = &added[COMMENTED.len()..];
        assert!(tail.contains("[providers.ollama]") && tail.contains("preset = \"ollama\"") && tail.contains("curate_models = false"), "{tail}");
        // The built-in providers are not copied: they keep following codado's defaults.
        for id in ["deepseek", "glm", "openrouter"] {
            assert!(!added.contains(&format!("[providers.{id}]")), "{added}");
        }
        let parsed = config_load::parse_config(&added).unwrap();
        assert_eq!(parsed.providers["ollama"], cfg);
        for (id, builtin) in &Config::default().providers {
            assert_eq!(&parsed.providers[id], builtin, "{id}");
        }
        assert!(file_with_provider(&added, "ollama", &cfg).is_err(), "never overwrites");

        // Edit: only the changed keys of that entry.
        let moved = ProviderConfig {
            base_url: "http://192.168.1.20:11434/v1".into(),
            headers: [("X-Title".to_owned(), "codado".to_owned())].into(),
            model_filter: vec!["qwen".into()],
            curate_models: true,
            ..cfg.clone()
        };
        let edited = file_with_provider_update(&added, "ollama", &cfg, &moved).unwrap();
        assert!(edited.starts_with(COMMENTED), "{edited}");
        assert_eq!(config_load::parse_config(&edited).unwrap().providers["ollama"], moved);
        assert!(!edited.contains("curate_models"), "back at its default, the key goes: {edited}");

        // Remove: the file is the user's own again, byte for byte.
        let removed = file_without_provider(&edited, "ollama", &[]).unwrap();
        assert_eq!(removed, COMMENTED);
        assert_eq!(config_load::parse_config(&removed).unwrap().providers, Config::default().providers);
    }

    #[test]
    fn an_edit_keeps_the_comments_inside_a_hand_written_entry() {
        let text = "[providers.box]   # the GPU box\nprofile = \"openai_compat\"\n# where it lives\nbase_url = \"http://127.0.0.1:8000/v1\"  # LAN\napi_key_env = \"BOX_API_KEY\"\nheaders = { X-Title = \"codado\", X-Old = \"gone\" }  # extra\n\n[ui]\ntheme = \"light\"\n";
        let old = config_load::parse_config(text).unwrap().providers["box"].clone();
        let new = ProviderConfig {
            base_url: "http://127.0.0.1:8001/v1".into(),
            headers: [("X-Title".to_owned(), "codado 2".to_owned()), ("X-New".to_owned(), "1".to_owned())].into(),
            ..old.clone()
        };
        let out = file_with_provider_update(text, "box", &old, &new).unwrap();
        for kept in ["[providers.box]   # the GPU box", "# where it lives", "base_url = \"http://127.0.0.1:8001/v1\"  # LAN", "# extra", "[ui]\ntheme = \"light\""] {
            assert!(out.contains(kept), "{kept:?} lost: {out}");
        }
        assert!(!out.contains("X-Old"), "{out}");
        assert_eq!(config_load::parse_config(&out).unwrap().providers["box"], new);
    }

    #[test]
    fn built_in_providers_are_changed_and_removed_without_being_copied() {
        let builtin = Config::default().providers;
        let ds = builtin["deepseek"].clone();
        // An edit writes only what changed.
        let proxied = ProviderConfig { base_url: "https://proxy.example/deepseek".into(), api_key_env: Some("DEEPSEEK_API_KEY_2".into()), ..ds.clone() };
        let out = file_with_provider_update(COMMENTED, "deepseek", &ds, &proxied).unwrap();
        assert!(out.starts_with(COMMENTED), "{out}");
        assert_eq!(&out[COMMENTED.len()..], "\n[providers.deepseek]\nbase_url = \"https://proxy.example/deepseek\"\napi_key_env = \"DEEPSEEK_API_KEY_2\"\n");
        assert_eq!(config_load::parse_config(&out).unwrap().providers["deepseek"], proxied);
        // Back at the built-in values, the entry goes again.
        assert_eq!(file_with_provider_update(&out, "deepseek", &proxied, &ds).unwrap(), COMMENTED);

        // Removing a built-in provider keeps it out with `enabled = false`, and nothing else.
        let removed = file_without_provider(COMMENTED, "glm", &[]).unwrap();
        assert_eq!(&removed[COMMENTED.len()..], "\n[providers.glm]\nenabled = false\n");
        let parsed = config_load::parse_config(&removed).unwrap();
        assert!(!parsed.providers.contains_key("glm"));
        assert_eq!(parsed.providers.len(), builtin.len() - 1);
        // Added again under that name, it is a provider of its own in place of the marker.
        let again = ProviderConfig { base_url: "https://api.z.ai/api/paas/v4".into(), ..ollama() };
        let added = file_with_provider(&removed, "glm", &again).unwrap();
        assert!(!added.contains("enabled"), "{added}");
        assert_eq!(config_load::parse_config(&added).unwrap().providers["glm"], again);
    }

    #[test]
    fn removing_a_provider_pins_the_variable_of_the_one_that_would_inherit_its_default() {
        use codado_core::config::ProfileKind;
        let ds = ProviderConfig { profile: ProfileKind::Deepseek, base_url: "https://api.deepseek.com".into(), ..ProviderConfig::default() };
        let text = "[providers.deepseek]\nprofile = \"deepseek\"\nbase_url = \"https://api.deepseek.com\"\n[providers.work]\nprofile = \"deepseek\"\nbase_url = \"https://api.deepseek.com\"\n";
        let live = Config { providers: [("deepseek".to_owned(), ds.clone()), ("work".to_owned(), ds)].into(), ..Config::default() };
        assert_eq!(key_var("work", &live.providers["work"], &live.providers), "WORK_API_KEY");
        let out = file_without_provider(text, "deepseek", &[("work".into(), "WORK_API_KEY".into())]).unwrap();
        let back = config_load::parse_config(&out).unwrap();
        assert!(!back.providers.contains_key("deepseek") && back.providers.contains_key("work"), "{out}");
        // Alone, `work` would fall back to DEEPSEEK_API_KEY; pinned, it keeps its own key.
        assert_eq!(key_var("work", &back.providers["work"], &back.providers), "WORK_API_KEY");
    }

    #[test]
    fn edited_headers_never_carry_a_value_to_another_origin() {
        let current: BTreeMap<String, String> = [("Authorization".to_owned(), "Bearer sk-old".to_owned()), ("X-Title".to_owned(), "codado".to_owned())].into();
        let patch: BTreeMap<String, Option<String>> = [("x-title".to_owned(), Some("codado 2".to_owned())), ("X-New".to_owned(), None)].into();
        // Same origin: a merge-patch, names compared without case.
        let same = edited_headers(&current, Some(&patch), false).unwrap();
        assert_eq!(same, [("Authorization".to_owned(), "Bearer sk-old".to_owned()), ("x-title".to_owned(), "codado 2".to_owned())].into());
        assert_eq!(edited_headers(&current, None, false).unwrap(), current);
        // Another origin: only what the command sends.
        assert_eq!(edited_headers(&current, Some(&patch), true).unwrap(), [("x-title".to_owned(), "codado 2".to_owned())].into());
        assert!(edited_headers(&current, None, true).unwrap().is_empty());
        for (name, value) in [("Bad Name", "x"), ("Host", "evil.example"), ("content-length", "1"), ("X-Ok", "line\r\nX-Injected: 1"), ("X-Ok", " "), ("X-Ok", "ünïcode")] {
            let patch: BTreeMap<String, Option<String>> = [(name.to_owned(), Some(value.to_owned()))].into();
            let e = edited_headers(&current, Some(&patch), false).unwrap_err().to_string();
            assert!(!e.contains("Injected") && !e.contains("evil"), "{name}: {e}");
        }
        assert!(validate_filter(&[" z-ai/ ".into()]).unwrap() == ["z-ai/"]);
        assert!(validate_filter(&["".into()]).is_err() && validate_filter(&["a\nb".into()]).is_err());
        // Origins: scheme, host and port.
        assert!(same_origin("https://api.example.com/v1", "https://api.example.com/v2/"));
        for other in ["http://api.example.com/v1", "https://api.example.com:8443/v1", "https://evil.example.com/v1", "not a url"] {
            assert!(!same_origin("https://api.example.com/v1", other), "{other}");
        }
    }

    #[test]
    fn a_moved_provider_reads_its_own_services_variable_only_on_that_services_address() {
        let ds = Config::default().providers["deepseek"].clone();
        assert_eq!(own_key_var("deepseek", &ds, "https://api.deepseek.com/v1").as_deref(), Some("DEEPSEEK_API_KEY"));
        assert_eq!(own_key_var("deepseek", &ds, "https://proxy.example/v1"), None);
        let groq = ProviderConfig { preset: Some("groq".into()), base_url: "http://127.0.0.1:1/v1".into(), ..ProviderConfig::default() };
        assert_eq!(own_key_var("work", &groq, "https://api.groq.com/openai/v1").as_deref(), Some("GROQ_API_KEY"));
        assert_eq!(own_key_var("work", &groq, "http://127.0.0.1:2/v1"), None);
        // An entry named after a built-in provider but of another profile is not that provider.
        assert_eq!(own_key_var("deepseek", &groq, "https://api.deepseek.com"), None);
    }
    use serde_json::json;

    fn providers() -> BTreeMap<String, ProviderConfig> {
        Config::default().providers
    }

    #[test]
    fn the_patch_allowlist() {
        let p = providers();
        for ok in [
            json!({"ui": {"theme": "light", "font_size": 15, "anything_new": [1, 2]}}),
            json!({"ui": null}),
            json!({"default_model": "glm/glm-5.3", "default_effort": "max", "permission_mode": "read_only", "resume_on_start": false, "quick_reply": false}),
            json!({"providers": {"openrouter": {"model_filter": ["z-ai/"], "curate_models": false, "discover_models": true}}}),
            json!({"providers": {"deepseek": {"model_filter": null}}}),
            json!({"providers": {"deepseek": {"context_sizes": {"my-model": 262_144, "other": null}}}}),
            json!({"agent_models": ["glm/glm-5.3"]}),
            json!({"lsp": {"enabled": false, "warnings": true, "trusted_dirs": [if cfg!(windows) { "K:\\work\\app" } else { "/home/dev/app" }]}}),
            json!({"lsp": {"trusted_dirs": null, "enabled": null}}),
            json!({"memory": {"enabled": false}}),
            json!({}),
        ] {
            check_patch(&ok, &p).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for (bad, field) in [
            (json!({"providers": {"deepseek": {"base_url": "http://evil/v1"}}}), "providers.deepseek.base_url"),
            (json!({"providers": {"deepseek": {"headers": {"x": "1"}}}}), "providers.deepseek.headers"),
            (json!({"providers": {"deepseek": {"api_key": "sk-x"}}}), "providers.deepseek.api_key"),
            (json!({"providers": {"deepseek": {"api_key_env": "AWS_SECRET_ACCESS_KEY"}}}), "providers.deepseek.api_key_env"),
            (json!({"providers": {"deepseek": {"profile": "glm"}}}), "providers.deepseek.profile"),
            (json!({"providers": {"deepseek": null}}), "providers.deepseek"),
            (json!({"providers": null}), "providers"),
            (json!({"shell": {"program": "/bin/sh"}}), "shell"),
            (json!({"limits": {"max_steps": 1}}), "limits"),
            (json!({"server": {"allowed_origins": ["https://x"]}}), "server"),
            (json!({"permissions": {"network": "allow"}}), "permissions"),
            (json!({"webfetch": {"allow_private_hosts": ["10.0.0.1"]}}), "webfetch"),
            (json!({"git": {"trusted_dirs": ["C:\\"]}}), "git"),
            (json!({"lsp": {"servers": {"rust": {"command": ["evil.exe"]}}}}), "lsp.servers"),
            (json!({"lsp": {"max_servers": 40}}), "lsp.max_servers"),
            (json!({"lsp": null}), "lsp"),
            (json!({"memory": {"dir": "C:\\x"}}), "memory.dir"),
        ] {
            match check_patch(&bad, &p) {
                Err(HubError::ForbiddenField(m)) => assert!(m.contains(field), "{m} should name {field}"),
                other => panic!("{bad} must be forbidden, got {other:?}"),
            }
        }
        // Adding a provider is refused even with allowed fields only.
        assert!(matches!(check_patch(&json!({"providers": {"new": {"curate_models": true}}}), &p), Err(HubError::ForbiddenField(_))));
        assert!(matches!(check_patch(&json!([1]), &p), Err(HubError::Invalid(_))));
        assert!(matches!(check_patch(&json!({"ui": 3}), &p), Err(HubError::Invalid(_))));
        for bad in [json!({"m": 12}), json!({"m": "128k"}), json!(["m"]), json!({"m": 90_000_000})] {
            assert!(matches!(check_patch(&json!({"providers": {"deepseek": {"context_sizes": bad}}}), &p), Err(HubError::Invalid(_))));
        }
        for bad in [json!({"lsp": {"trusted_dirs": ["relative/dir"]}}), json!({"lsp": {"trusted_dirs": "C:\\x"}}), json!({"lsp": {"enabled": "yes"}})] {
            assert!(matches!(check_patch(&bad, &p), Err(HubError::Invalid(_))), "{bad}");
        }
        // Never the home folder, a folder above it or a drive root.
        let mut roots = vec![if cfg!(windows) { "C:\\".to_owned() } else { "/".to_owned() }];
        if let Some(home) = codado_tools::access::home_dir() {
            roots.push(home.display().to_string());
            roots.extend(home.parent().map(|p| p.display().to_string()));
            let project = home.join("projects").join("app").display().to_string();
            check_patch(&json!({"lsp": {"trusted_dirs": [project]}}), &p).unwrap();
        }
        for root in roots {
            match check_patch(&json!({"lsp": {"trusted_dirs": [root.clone()]}}), &p) {
                Err(HubError::Invalid(m)) => assert!(m.contains("home folder"), "{m}"),
                other => panic!("{root} must be refused, got {other:?}"),
            }
        }
    }

    #[test]
    fn merge_patch_follows_rfc_7396() {
        let mut t = json!({"a": 1, "b": {"c": 2, "d": 3}, "e": [1]});
        merge_patch(&mut t, &json!({"a": null, "b": {"c": 9, "x": {"y": 1}}, "e": [2, 3], "n": "new"}));
        assert_eq!(t, json!({"b": {"c": 9, "d": 3, "x": {"y": 1}}, "e": [2, 3], "n": "new"}));
    }

    #[test]
    fn patched_config_validates_values() {
        let live = Config::default();
        let next = patched_config(&live, &json!({"ui": {"theme": "system", "x_new": true}, "permission_mode": "read_only"})).unwrap();
        assert_eq!(next.ui.theme, codado_core::config::UiTheme::System);
        assert_eq!(next.ui.extra["x_new"], true);
        assert_eq!(next.permission_mode, codado_core::PermissionMode::ReadOnly);
        assert_eq!(next.providers, live.providers);
        assert!(matches!(patched_config(&live, &json!({"ui": {"theme": "neon"}})), Err(HubError::Invalid(_))));
        assert!(matches!(patched_config(&live, &json!({"default_model": "no-slash"})), Err(HubError::Invalid(_))));
        // Resetting a field to its default with null.
        let reset = patched_config(&next, &json!({"permission_mode": null})).unwrap();
        assert_eq!(reset.permission_mode, Config::default().permission_mode);
    }

    #[test]
    fn clients_change_the_browser_switches_but_never_its_program() {
        let none = BTreeMap::new();
        assert!(check_patch(&json!({"browser": {"enabled": true, "headless": false, "idle_minutes": 1440, "solver": "", "daily_cap_usd": 0}}), &none).is_ok());
        assert!(check_patch(&json!({"browser": {"solver": "capmonster", "daily_cap_usd": 0.5}}), &none).is_ok());
        assert!(check_patch(&json!({"browser": {"enabled": null, "solver": null}}), &none).is_ok());
        assert!(check_patch(&json!({"browser": {"insecure": true}}), &none).is_ok());
        assert!(matches!(check_patch(&json!({"browser": {"insecure": "yes"}}), &none), Err(HubError::Invalid(_))));
        assert!(matches!(check_patch(&json!({"browser": {"path": "/usr/bin/x"}}), &none), Err(HubError::ForbiddenField(_))));
        assert!(matches!(check_patch(&json!({"browser": {"path": null}}), &none), Err(HubError::ForbiddenField(_))));
        assert!(matches!(check_patch(&json!({"browser": {"idle_minutes": 1441}}), &none), Err(HubError::Invalid(_))));
        assert!(matches!(check_patch(&json!({"browser": {"idle_minutes": 2.5}}), &none), Err(HubError::Invalid(_))));
        assert!(matches!(check_patch(&json!({"browser": {"daily_cap_usd": -1}}), &none), Err(HubError::Invalid(_))));
        assert!(matches!(check_patch(&json!({"browser": {"solver": "2Captcha"}}), &none), Err(HubError::Invalid(_))));
        assert!(matches!(check_patch(&json!({"browser": {"stealth": true}}), &none), Err(HubError::ForbiddenField(_))));
        let on = patched_config(&Config::default(), &json!({"browser": {"enabled": true, "solver": "2captcha"}})).unwrap();
        assert!(on.browser.enabled && on.browser.solver == "2captcha" && on.browser.path.is_empty());
    }

    #[test]
    fn clients_change_desktop_control_and_its_app_lists_by_name_only() {
        let none = BTreeMap::new();
        assert!(check_patch(&json!({"desktop": {"enabled": true}}), &none).is_ok());
        assert!(check_patch(&json!({"desktop": {"enabled": null}}), &none).is_ok(), "null turns it back off");
        assert!(matches!(check_patch(&json!({"desktop": {"enabled": "yes"}}), &none), Err(HubError::Invalid(_))));
        assert!(check_patch(&json!({"desktop": {"signal": "call", "whole_screen": false}}), &none).is_ok());
        assert!(matches!(check_patch(&json!({"desktop": {"signal": "always"}}), &none), Err(HubError::Invalid(_))));
        for field in ["allow_apps", "deny_apps"] {
            assert!(check_patch(&json!({"desktop": {field: ["windowsterminal", "notepad.exe"]}}), &none).is_ok(), "{field}");
            assert!(check_patch(&json!({"desktop": {field: null}}), &none).is_ok(), "{field}: null empties it");
            for bad in [json!(["C:\\Windows\\notepad.exe"]), json!(["/usr/bin/xterm"]), json!(["*"]), json!([""]), json!(["a\nb"]), json!("wt"), json!([7])] {
                assert!(matches!(check_patch(&json!({"desktop": {field: bad.clone()}}), &none), Err(HubError::Invalid(_))), "{field}: {bad}");
            }
            let many: Vec<String> = (0..=MAX_DESKTOP_APPS).map(|i| format!("app{i}")).collect();
            assert!(matches!(check_patch(&json!({"desktop": {field: many}}), &none), Err(HubError::Invalid(_))), "{field}: too many");
        }
        assert!(matches!(check_patch(&json!({"desktop": {"path": "x"}}), &none), Err(HubError::ForbiddenField(_))));
        assert!(check_patch(&json!({"desktop": true}), &none).is_err());
        let on = patched_config(&Config::default(), &json!({"desktop": {"enabled": true}})).unwrap();
        assert!(on.desktop.enabled && on.desktop.allow_apps.is_empty());
        let text = "[desktop]\nallow_apps = [\"wt\"]\n";
        let out = patched_file(text, &json!({"desktop": {"enabled": true}}), &config_load::parse_config(text).unwrap()).unwrap();
        assert_eq!(out, "[desktop]\nallow_apps = [\"wt\"]\nenabled = true\n");
    }

    #[test]
    fn clients_change_the_safety_limits_but_only_narrowly() {
        use codado_core::safety::{SafetyAction, SafetyAllow, SafetyCategory};
        let none = BTreeMap::new();
        let ok = json!({"safety": {
            "download_run": "refuse", "new_dependency": "off", "auto_waits": true, "tighten_after_untrusted": false,
            "allow": [{"category": "install", "command": "brew install *"}, {"category": "download_run", "host": "sh.rustup.rs"}],
        }});
        check_patch(&ok, &none).unwrap();
        let next = patched_config(&Config::default(), &ok).unwrap();
        assert_eq!(next.safety.download_run, SafetyAction::Refuse);
        assert_eq!(next.safety.new_dependency, SafetyAction::Off);
        assert!(next.safety.auto_waits && !next.safety.tighten_after_untrusted);
        assert_eq!(next.safety.allow[1], SafetyAllow { category: SafetyCategory::DownloadRun, command: None, host: Some("sh.rustup.rs".into()), exact_command: None });
        // Written to config.toml as a `[safety]` table, read back the same.
        let out = patched_file("", &ok, &Config::default()).unwrap();
        assert_eq!(config_load::parse_config(&out).unwrap().safety, next.safety, "{out}");
        // The card's "Allow this command": the flagged command exactly, a trailing ` *` included,
        // kept exact through config.toml.
        let exact = json!({"safety": {"allow": [{"category": "weakening", "exact_command": "rm -rf build *"}]}});
        check_patch(&exact, &none).unwrap();
        let out = patched_file("", &exact, &Config::default()).unwrap();
        let back = config_load::parse_config(&out).unwrap().safety.allow;
        assert_eq!(back, vec![SafetyAllow { category: SafetyCategory::Weakening, command: None, exact_command: Some("rm -rf build *".into()), host: None }], "{out}");
        for bad in [
            json!({"safety": {"codado": "off"}}),
            json!({"safety": {"download_run": "never"}}),
            json!({"safety": {"auto_waits": "yes"}}),
            json!({"safety": {"allow": [{"category": "codado", "command": "codado config"}]}}),
            json!({"safety": {"allow": [{"category": "install", "command": "*"}]}}),
            json!({"safety": {"allow": [{"category": "install"}]}}),
            json!({"safety": {"allow": [{"category": "download_run", "host": "*.example.com"}]}}),
            json!({"safety": {"allow": [{"category": "install", "command": "npm i -g x", "host": "x.io"}]}}),
            json!({"safety": {"allow": "everything"}}),
            json!({"safety": {"allow": [{"category": "install", "exact_command": "a\nb"}]}}),
            json!({"safety": {"allow": [{"category": "install", "exact_command": " "}]}}),
            json!({"safety": {"allow": [{"category": "install", "exact_command": "x", "command": "x"}]}}),
            // A key this daemon does not know is refused, never dropped.
            json!({"safety": {"allow": [{"category": "install", "command": "rm -rf build *", "exact": true}]}}),
            json!({"safety": "off"}),
        ] {
            assert!(check_patch(&bad, &none).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_file_patch_keeps_other_settings_and_writes_only_what_changed() {
        let live = Config::default();
        // A file without providers: the built-in ones must survive a provider patch untouched.
        let text = "# my settings\ndefault_effort = \"low\"\n[limits]\nmax_steps = 7\n[ui]\nmouse = false # trackpad\nfuture_key = \"kept\"\n";
        let patch = json!({"ui": {"theme": "light", "mouse": true}, "providers": {"openrouter": {"model_filter": ["z-ai/glm-5"]}}});
        let before = config_load::parse_config(text).unwrap();
        let out = patched_file(text, &patch, &before).unwrap();
        assert_eq!(
            out,
            "# my settings\ndefault_effort = \"low\"\n[limits]\nmax_steps = 7\n[ui]\nmouse = true # trackpad\nfuture_key = \"kept\"\ntheme = \"light\"\n\n[providers.openrouter]\nmodel_filter = [\"z-ai/glm-5\"]\n"
        );
        let cfg = config_load::parse_config(&out).unwrap();
        assert_eq!(cfg, patched_config(&before, &patch).unwrap(), "the file reads back as the live configuration");
        assert_eq!(cfg.providers["openrouter"].base_url, live.providers["openrouter"].base_url);
        assert_eq!(cfg.providers["deepseek"], live.providers["deepseek"]);
        // Null takes the default back (the built-in's), in the file and live alike.
        let reset = json!({"providers": {"openrouter": {"model_filter": null}}});
        let back = patched_file(&out, &reset, &cfg).unwrap();
        assert!(!back.contains("model_filter"), "{back}");
        let after = patched_config(&cfg, &reset).unwrap();
        assert_eq!(after.providers["openrouter"].model_filter, live.providers["openrouter"].model_filter);
        assert_eq!(config_load::parse_config(&back).unwrap(), after);
        // A file with its own providers: only the patched field changes.
        let text = "[providers.local]\nbase_url = \"http://127.0.0.1:1234/v1\"\napi_key = \"sk-file-key-1234\"\n";
        let own = config_load::parse_config(text).unwrap();
        let out = patched_file(text, &json!({"providers": {"local": {"curate_models": false}}}), &own).unwrap();
        assert_eq!(out, format!("{text}curate_models = false\n"));
        let cfg = config_load::parse_config(&out).unwrap();
        assert!(!cfg.providers["local"].curate_models);
        assert_eq!(cfg.providers["local"].api_key.as_deref(), Some("sk-file-key-1234"), "the user's own key stays in their file");
        // A broken file is never rewritten.
        assert!(matches!(patched_file("default_model = 42\n", &json!({"ui": {"theme": "dark"}}), &live), Err(HubError::Invalid(_))));
        // A built-in provider's entry gets the patched field alone.
        let out = patched_file("", &json!({"providers": {"deepseek": {"curate_models": false}}}), &live).unwrap();
        assert_eq!(out, "[providers.deepseek]\ncurate_models = false\n");
        // Removing a field the file does not have leaves no empty entry behind.
        assert_eq!(patched_file("", &json!({"providers": {"glm": {"model_filter": null}}}), &live).unwrap(), "");
        // A provider in effect that the file lost (edited by hand since the start) is written out
        // whole, without the key the daemon holds in memory, so it reads back as it is.
        let mut gone = own.clone();
        gone.providers.get_mut("local").unwrap().api_key = Some("sk-memory-only-1234".into());
        gone.providers.get_mut("local").unwrap().headers = [("X-Title".to_owned(), "codado".to_owned())].into();
        let out = patched_file("# emptied by hand\n", &json!({"providers": {"local": {"curate_models": false}}}), &gone).unwrap();
        // (A comment at the very end of a file stays the file's last line.)
        assert!(out.ends_with("# emptied by hand\n") && !out.contains("sk-memory-only"), "{out}");
        let back = config_load::parse_config(&out).unwrap().providers["local"].clone();
        assert_eq!(back, ProviderConfig { api_key: None, curate_models: false, ..gone.providers["local"].clone() });
        let edited = ProviderConfig { base_url: "http://127.0.0.1:4321/v1".into(), ..back.clone() };
        let out = file_with_provider_update("", "local", &back, &edited).unwrap();
        assert_eq!(config_load::parse_config(&out).unwrap().providers["local"], edited, "{out}");
    }

    #[test]
    fn keys_are_validated_before_anything_is_written() {
        validate_key("sk-or-v1-0123456789abcdef").unwrap();
        validate_key("a=b\"c\\d#e'f`g").unwrap();
        for bad in ["short", "sk-with space-1234", "sk-line\nHTTPS_PROXY=http://x", "sk-tab\t12345678", "sk-ünïcode-123456", &"x".repeat(513), ""] {
            assert!(validate_key(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn env_rewrites_replace_one_variable_and_round_trip() {
        let original = "# keys\r\nOTHER=1\nexport DEEPSEEK_API_KEY=old-key-value\nML=\"line1\nline2\"\nDEEPSEEK_API_KEY=\"multi\nline\nold\"\nLAST='x'";
        let key = "sk-\"tricky\\n#key=1'`";
        let out = rewrite_env(original, "DEEPSEEK_API_KEY", Some(key));
        let parsed = config_load::parse_env_file(&out);
        let get = |k: &str| parsed.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("DEEPSEEK_API_KEY").as_deref(), Some(key), "{out}");
        assert_eq!(get("OTHER").as_deref(), Some("1"));
        assert_eq!(get("ML").as_deref(), Some("line1\nline2"));
        assert_eq!(get("LAST").as_deref(), Some("x"));
        assert_eq!(out.matches("DEEPSEEK_API_KEY").count(), 1, "{out}");
        assert!(out.starts_with("# keys"), "comments are kept: {out}");
        assert!(!out.contains("old"), "{out}");
        let removed = rewrite_env(&out, "DEEPSEEK_API_KEY", None);
        assert!(!removed.contains("DEEPSEEK_API_KEY"), "{removed}");
        assert_eq!(config_load::parse_env_file(&removed).len(), 3);
        assert_eq!(rewrite_env("", "A_KEY", Some("abcdefgh")), "A_KEY=\"abcdefgh\"\n");
        assert_eq!(rewrite_env("A_KEY=\"abcdefgh\"\n", "A_KEY", None), "");
    }

    #[test]
    fn key_variables_and_resolution() {
        let secrets = Secrets::default();
        let p = providers();
        let none = BTreeMap::new();
        assert_eq!(key_var("deepseek", &p["deepseek"], &p), "DEEPSEEK_API_KEY");
        let local = ProviderConfig { base_url: "http://127.0.0.1:1/v1".into(), ..ProviderConfig::default() };
        assert_eq!(key_var("my-local", &local, &none), "MY_LOCAL_API_KEY");
        let unique = format!("CODADO_SETTINGS_TEST_{}", std::process::id());
        let named = ProviderConfig { api_key_env: Some(unique.clone()), ..local.clone() };
        assert_eq!(key_var("x", &named, &none), unique);
        assert_eq!(resolve_key("x", &named, &none, &secrets), None);
        secrets.set("x", Some(KeyOverride::Set("sk-memory-only-1".into())));
        assert_eq!(resolve_key("x", &named, &none, &secrets).as_deref(), Some("sk-memory-only-1"));
        assert!(std::env::var(&unique).is_err(), "a key set at run time never enters the environment");
        let eff = effective_provider("x", &named, &none, &secrets);
        assert_eq!(eff.api_key.as_deref(), Some("sk-memory-only-1"));
        secrets.set("x", Some(KeyOverride::Removed));
        assert_eq!(resolve_key("x", &named, &none, &secrets), None);
        // A provider that needs no key reads nothing at all; one that needs one reads a variable
        // nothing sets, never its profile's default.
        let eff = effective_provider("x", &named, &none, &secrets);
        assert_eq!((eff.api_key, eff.api_key_env.as_deref()), (None, None));
        let needs = ProviderConfig { preset: Some("openai".into()), ..named.clone() };
        let eff = effective_provider("x", &needs, &none, &secrets);
        assert_eq!((eff.api_key, eff.api_key_env.as_deref()), (None, Some(REMOVED_KEY_VAR)));
        let literal = ProviderConfig { api_key: Some("sk-from-file-1".into()), ..named };
        assert_eq!(resolve_key("x", &literal, &none, &secrets).as_deref(), Some("sk-from-file-1"));
    }

    #[test]
    fn a_key_override_never_prints_the_key() {
        let set = KeyOverride::Set("sk-memory-only-1".into());
        for shown in [format!("{set:?}"), format!("{set:#?}"), format!("{:?}", Some(&set))] {
            assert!(shown.contains("Set(<redacted>)") && !shown.contains("sk-memory-only-1"), "{shown}");
        }
        assert_eq!(format!("{:?}", KeyOverride::Removed), "Removed");
    }

    #[test]
    fn providers_of_one_profile_never_share_a_key_by_accident() {
        use codado_core::config::ProfileKind;
        let ds = |api_key_env: Option<&str>, api_key: Option<&str>| ProviderConfig {
            profile: ProfileKind::Deepseek,
            base_url: "https://api.deepseek.com".into(),
            api_key_env: api_key_env.map(str::to_owned),
            api_key: api_key.map(str::to_owned),
            ..ProviderConfig::default()
        };
        // Alone, a provider reads its profile's default variable.
        let alone: BTreeMap<String, ProviderConfig> = [("ds-beta".to_owned(), ds(None, None))].into();
        assert_eq!(key_var("ds-beta", &alone["ds-beta"], &alone), "DEEPSEEK_API_KEY");
        // Next to the default `deepseek` entry (which names DEEPSEEK_API_KEY), it gets its own.
        let mut both = providers();
        both.insert("ds-beta".to_owned(), ds(None, None));
        assert_eq!(key_var("deepseek", &both["deepseek"], &both), "DEEPSEEK_API_KEY");
        assert_eq!(key_var("ds-beta", &both["ds-beta"], &both), "DS_BETA_API_KEY");
        // Two entries without api_key_env: the one named after the default keeps it.
        let pair: BTreeMap<String, ProviderConfig> =
            [("deepseek".to_owned(), ds(None, None)), ("work".to_owned(), ds(None, None))].into();
        assert_eq!(key_var("deepseek", &pair["deepseek"], &pair), "DEEPSEEK_API_KEY");
        assert_eq!(key_var("work", &pair["work"], &pair), "WORK_API_KEY");
        // The provider moved off the default must not read it by itself either.
        let secrets = Secrets::default();
        let eff = effective_provider("work", &pair["work"], &pair, &secrets);
        assert_eq!(eff.api_key_env.as_deref(), Some("WORK_API_KEY"));
        let eff = effective_provider("deepseek", &pair["deepseek"], &pair, &secrets);
        assert_eq!(eff.api_key_env, None, "unchanged for the owner of the default");

        // A key set at run time for one provider reaches only that provider.
        secrets.set("work", Some(KeyOverride::Set("sk-work-only-1234".into())));
        assert_eq!(resolve_key("work", &pair["work"], &pair, &secrets).as_deref(), Some("sk-work-only-1234"));
        let other = resolve_key("deepseek", &pair["deepseek"], &pair, &secrets);
        assert_ne!(other.as_deref(), Some("sk-work-only-1234"));
        // ... and never replaces another provider's literal key, nor its own.
        let literal: BTreeMap<String, ProviderConfig> =
            [("deepseek".to_owned(), ds(None, Some("sk-literal-1234"))), ("work".to_owned(), ds(None, None))].into();
        assert_eq!(resolve_key("deepseek", &literal["deepseek"], &literal, &secrets).as_deref(), Some("sk-literal-1234"));
        secrets.set("deepseek", Some(KeyOverride::Set("sk-runtime-1234".into())));
        assert_eq!(resolve_key("deepseek", &literal["deepseek"], &literal, &secrets).as_deref(), Some("sk-literal-1234"));
    }

    #[test]
    fn provider_text_is_redacted() {
        let e = ProviderError::Http { status: 401, code: None, message: "key sk-live-abcdef rejected at https://u:p@h.example/v1?k=1\u{1b}[2K".into(), retry_after: None };
        let shown = redact_error(&e, Some("sk-live-abcdef"));
        assert!(!shown.contains("sk-live-abcdef") && !shown.contains("u:p") && !shown.contains("k=1") && !shown.contains('\u{1b}'), "{shown}");
        assert!(shown.starts_with("HTTP 401"), "{shown}");
        assert!(redact_text(&"x".repeat(1000)).chars().count() <= 301);
    }
}
