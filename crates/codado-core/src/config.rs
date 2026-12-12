//! Configuration schema (`config.toml`). Parsing from TOML happens in the daemon; this module only
//! defines the shape and defaults so every crate agrees on it.

use crate::model::{Effort, ModelInfo, ModelRef, PermissionMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub default_model: ModelRef,
    pub default_effort: Effort,
    pub permission_mode: PermissionMode,
    /// Continue sessions that were running when the daemon stopped.
    pub resume_on_start: bool,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub shell: ShellConfig,
    pub limits: Limits,
    pub ui: UiConfig,
    /// Network and out-of-workspace read policy of the permission layer (user-only settings).
    pub permissions: PermissionsConfig,
    /// The `webfetch` tool's destination policy (user-only settings).
    pub webfetch: WebfetchConfig,
    /// How `web_search` picks its engines (user-only settings).
    pub search: SearchConfig,
    /// Which workspaces the daemon may inspect with `git status` when a session starts.
    pub git: GitConfig,
    /// The `desktop` tool (desktop control): whether sessions have it, and which apps it may not
    /// touch. Only `enabled` can be changed by clients (`update_config`).
    pub desktop: DesktopConfig,
}

impl Default for Config {
    fn default() -> Self {
        let mut providers = BTreeMap::new();
        providers.insert(
            "deepseek".to_owned(),
            ProviderConfig {
                profile: ProfileKind::Deepseek,
                base_url: "https://api.deepseek.com".to_owned(),
                api_key_env: Some("DEEPSEEK_API_KEY".to_owned()),
                ..ProviderConfig::default()
            },
        );
        providers.insert(
            "glm".to_owned(),
            ProviderConfig {
                profile: ProfileKind::Glm,
                base_url: "https://api.z.ai/api/coding/paas/v4".to_owned(),
                api_key_env: Some("ZAI_API_KEY".to_owned()),
                ..ProviderConfig::default()
            },
        );
        providers.insert(
            "openrouter".to_owned(),
            ProviderConfig {
                profile: ProfileKind::Openrouter,
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                api_key_env: Some("OPENROUTER_API_KEY".to_owned()),
                model_filter: vec!["z-ai/glm-5".to_owned(), "deepseek/deepseek-v4".to_owned()],
                ..ProviderConfig::default()
            },
        );
        Self {
            default_model: ModelRef::new("deepseek", "deepseek-flash"),
            default_effort: Effort::High,
            permission_mode: PermissionMode::AskWrites,
            resume_on_start: true,
            providers,
            shell: ShellConfig::default(),
            limits: Limits::default(),
            ui: UiConfig::default(),
            permissions: PermissionsConfig::default(),
            webfetch: WebfetchConfig::default(),
            search: SearchConfig::default(),
            git: GitConfig::default(),
            desktop: DesktopConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    Deepseek,
    Glm,
    Openrouter,
    #[default]
    OpenaiCompat,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    pub profile: ProfileKind,
    /// A known OpenAI-compatible service (`openai`, `groq`, `ollama`, …; see
    /// `codado_provider::presets`) whose request quirks and model-list cleanup apply on top of
    /// the profile. `None`: the profile alone.
    pub preset: Option<String>,
    pub base_url: String,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub max_retries: u32,
    pub connect_timeout_secs: u64,
    /// Seconds without any byte (data or keep-alive) before the stream is considered dead.
    pub idle_timeout_secs: u64,
    /// Extra or overriding model entries for this provider.
    pub models: Vec<ModelInfo>,
    /// Fetch the live model list from the provider's `GET /models`.
    pub discover_models: bool,
    /// When non-empty, only discovered models whose id matches one of these substrings are kept
    /// (OpenRouter lists hundreds).
    pub model_filter: Vec<String>,
    /// Hide noise from discovered lists: `:batch`/`:free` variants, `~` aliases, dated
    /// snapshots, expired and tool-less models, and versions superseded within a family.
    pub curate_models: bool,
}

// A stray `{:?}` of a config (log line, error chain, panic message) must never print a credential:
// the key is redacted, header values are left out (header-borne credentials are common), and the
// base URL loses any user name, password, query string and fragment.
impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let api_key = self.api_key.as_ref().map(|_| "<redacted>");
        let header_names: Vec<&str> = self.headers.keys().map(String::as_str).collect();
        f.debug_struct("ProviderConfig")
            .field("profile", &self.profile)
            .field("preset", &self.preset)
            .field("base_url", &redact_url(&self.base_url))
            .field("api_key", &api_key)
            .field("api_key_env", &self.api_key_env)
            .field("header_names", &header_names)
            .field("max_retries", &self.max_retries)
            .field("connect_timeout_secs", &self.connect_timeout_secs)
            .field("idle_timeout_secs", &self.idle_timeout_secs)
            .field("models", &self.models)
            .field("discover_models", &self.discover_models)
            .field("model_filter", &self.model_filter)
            .field("curate_models", &self.curate_models)
            .finish()
    }
}

/// A URL for messages and logs: scheme, host, port and path only. A user name or password is
/// masked, and the query string and fragment (where tokens often travel) are replaced by a marker.
/// Text that does not look like a URL is returned as is (it holds no credential-bearing part the
/// function could recognize), except that a query or fragment is still cut.
fn redact_url(raw: &str) -> String {
    let raw = raw.trim();
    let (head, elided) = match raw.find(['?', '#']) {
        Some(i) => (&raw[..i], true),
        None => (raw, false),
    };
    let mut out = match head.split_once("://") {
        Some((scheme, rest)) => {
            let authority_end = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(authority_end);
            let host = match authority.rsplit_once('@') {
                Some((_, host)) => format!("<redacted>@{host}"),
                None => authority.to_owned(),
            };
            format!("{scheme}://{host}{path}")
        }
        None => head.to_owned(),
    };
    if elided {
        out.push_str("?<elided>");
    }
    out
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            profile: ProfileKind::OpenaiCompat,
            preset: None,
            base_url: String::new(),
            api_key: None,
            api_key_env: None,
            headers: BTreeMap::new(),
            max_retries: 5,
            connect_timeout_secs: 15,
            idle_timeout_secs: 300,
            models: Vec::new(),
            discover_models: true,
            model_filter: Vec::new(),
            curate_models: true,
        }
    }
}

impl ProviderConfig {
    pub fn resolve_api_key(&self) -> Option<String> {
        self.api_key
            .clone()
            .filter(|k| !k.is_empty())
            .or_else(|| self.api_key_env.as_ref().and_then(|v| std::env::var(v).ok()).filter(|k| !k.is_empty()))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// `auto` → Git Bash if found, else pwsh, else powershell (Windows) / bash, sh (Unix).
    pub program: String,
    pub extra_args: Vec<String>,
    /// Environment variable names no child process may inherit, on top of the built-in provider
    /// key names and anything that looks like a credential (`*_API_KEY`, `*_TOKEN`, `*_SECRET`,
    /// `*_PASSWORD`...). The daemon adds every provider's `api_key_env` here.
    pub env_deny: Vec<String>,
    /// Credential-looking variable names children may still inherit (for example `GH_TOKEN` when
    /// the agent should be able to push). Never overrides `env_deny` or the provider key names.
    pub env_passthrough: Vec<String>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self { program: "auto".to_owned(), extra_args: Vec::new(), env_deny: Vec::new(), env_passthrough: Vec::new() }
    }
}

/// What `webfetch` does in `read_only` mode, where nothing else leaves the machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    /// Ask once per host (the default).
    #[default]
    Ask,
    /// Refuse every fetch.
    Deny,
    /// Fetch without asking per host (URLs carrying a query string, fragment or credentials still ask).
    Allow,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionsConfig {
    /// `webfetch` in `read_only` mode: `ask` (default), `deny` or `allow`. In `ask_writes` and
    /// `accept_edits` the first fetch from each host always asks.
    pub network: NetworkPolicy,
    /// Ask before reading any file outside the session directory, not only protected locations
    /// (credential stores, codado's own files) and secret-named files.
    pub ask_outside_reads: bool,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        Self { network: NetworkPolicy::Ask, ask_outside_reads: false }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebfetchConfig {
    /// `false` makes every `webfetch` call fail without touching the network.
    pub enabled: bool,
    /// Host names or IP addresses on private networks (loopback, LAN, CGNAT) the tool may
    /// reach, for example a local documentation server. Empty by default. Link-local and cloud
    /// metadata addresses stay blocked whatever is listed here.
    pub allow_private_hosts: Vec<String>,
    /// Route requests through the system proxy. Off by default: a proxy resolves names itself, so
    /// the address checks that protect private networks cannot apply to what it connects to.
    pub use_system_proxy: bool,
}

impl Default for WebfetchConfig {
    fn default() -> Self {
        Self { enabled: true, allow_private_hosts: Vec::new(), use_system_proxy: false }
    }
}

/// How `web_search` uses the engines it has when the model does not name one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    /// Every engine that is ready at the same moment, results merged (the default).
    #[default]
    All,
    /// One at a time in `order`, moving on when an engine fails or finds nothing useful.
    First,
}

/// `[search]`: how `web_search` picks its engines. The keys are not here: they live in `.env` or the
/// environment (`SERPER_API_KEY`...), and DeepSeek uses the DeepSeek provider's key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub mode: SearchMode,
    /// Engines by priority; ties in a merged list go to the earlier one. Unknown names are ignored,
    /// engines left out follow in codado's own order. The scrapers (`bing`, `duckduckgo`) are always
    /// the last resort, whatever this says.
    pub order: Vec<String>,
    /// Engines switched off. An engine runs when it is not listed here and has what it needs (a key,
    /// or `searxng_url`). DuckDuckGo starts here: it refused every automated request when measured.
    pub disabled: Vec<String>,
    /// Results a search returns unless the model asks for another number (1 to 30).
    pub max_results: u32,
    /// How long answers are reused for the same query; 0 keeps nothing.
    pub cache_minutes: u32,
    /// Base address of a SearXNG server (empty: none).
    pub searxng_url: String,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            mode: SearchMode::All,
            order: ["serper", "deepseek", "brave", "tavily", "exa", "searxng"].map(str::to_owned).to_vec(),
            disabled: vec!["duckduckgo".to_owned()],
            max_results: 8,
            cache_minutes: 15,
            searxng_url: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitConfig {
    /// Folders (and everything below them) whose repositories the daemon may run `git status`
    /// in when a session starts. For any other folder it only reads the branch and the recent
    /// commit subjects with repository-controlled configuration switched off, because
    /// `status` runs programs named in a repository's own configuration (content filters).
    pub trusted_dirs: Vec<String>,
}

/// `[desktop]`: the desktop-control tool. Off unless `enabled`: sessions without it never see the
/// tool (it costs prompt space, and it acts on the real desktop).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    /// Give sessions the `desktop` tool (screenshots, mouse and keyboard on the user's desktop).
    pub enabled: bool,
    /// Apps (executable names, `notepad` or `notepad.exe`) the tool may never act on, beyond the
    /// built-in ones (codado itself, credential prompts, password managers, and terminals).
    pub deny_apps: Vec<String>,
    /// Apps blocked by default (terminals) that the tool may act on after all. Cannot lift the
    /// always-blocked ones.
    pub allow_apps: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub tool_output_chars: usize,
    pub read_default_lines: usize,
    pub read_max_line_chars: usize,
    pub shell_timeout_ms: u64,
    pub shell_max_timeout_ms: u64,
    pub max_steps: u32,
    pub glob_max_results: usize,
    pub grep_max_results: usize,
    pub max_attachment_bytes: u64,
    pub delta_flush_ms: u64,
    pub checkpoint_ms: u64,
    pub max_output_tokens: Option<u32>,
    /// The most agents running at once anywhere in a session's whole agent tree (the root session
    /// is not an agent and is not counted). A `task` call beyond it is refused: the model waits for
    /// one (`agent_wait`) or stops one (`agent_stop`) first.
    pub max_subagents: u32,
    /// How deep agents may nest. 1 lets a session start agents but they cannot start their own; a
    /// higher value lets agents spawn teammates that many levels deep; 0 turns agents off. The
    /// tree-wide `max_subagents` budget is the real limit; this is a sanity bound on the shape.
    pub max_agent_depth: u32,
    /// Turns an agent's report may start in its idle parent per user message (the count resets
    /// when the user writes). Beyond it a report waits in the parent's queue like any note.
    pub agent_wakes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            tool_output_chars: 30_000,
            read_default_lines: 2_000,
            read_max_line_chars: 2_000,
            shell_timeout_ms: 120_000,
            shell_max_timeout_ms: 600_000,
            max_steps: 500,
            glob_max_results: 1_000,
            grep_max_results: 500,
            max_attachment_bytes: 20 * 1024 * 1024,
            delta_flush_ms: 8,
            checkpoint_ms: 500,
            max_output_tokens: None,
            max_subagents: 4,
            max_agent_depth: 3,
            agent_wakes: 6,
        }
    }
}

/// Color theme of the graphical clients.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTheme {
    #[default]
    Dark,
    Light,
    /// Follow the operating system.
    System,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub collapse_reasoning: bool,
    pub fps: u32,
    pub mouse: bool,
    pub inline_images: bool,
    /// Desktop color theme (default `dark`).
    pub theme: UiTheme,
    /// Desktop base font size in px (default 14).
    pub font_size: u8,
    /// Desktop notifications when a session finishes or needs an answer (default on).
    pub notifications: bool,
    /// Keys this build does not know (settings of a newer client): kept exactly as they are, so a
    /// round trip through `update_config` never drops them.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            collapse_reasoning: true,
            fps: 60,
            mouse: true,
            inline_images: true,
            theme: UiTheme::Dark,
            font_size: 14,
            notifications: true,
            extra: BTreeMap::new(),
        }
    }
}

/// `Config` as clients see it (`get_config`, `update_config`, `config_updated`): the same shape,
/// except that no provider carries `api_key`, every `headers` value is `"<redacted>"`, `base_url`
/// has no user name, password, query or fragment, and every provider says whether a key is
/// available (`has_api_key`) with a hint of its last four characters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigView {
    pub default_model: ModelRef,
    pub default_effort: Effort,
    pub permission_mode: PermissionMode,
    pub resume_on_start: bool,
    pub providers: BTreeMap<String, ProviderConfigView>,
    pub shell: ShellConfig,
    pub limits: Limits,
    pub ui: UiConfig,
    pub permissions: PermissionsConfig,
    pub webfetch: WebfetchConfig,
    pub search: SearchConfig,
    pub git: GitConfig,
    pub desktop: DesktopConfig,
}

impl Default for ConfigView {
    fn default() -> Self {
        ConfigView::new(&Config::default(), |_, _| KeyStatus::default())
    }
}

/// Whether a provider has a usable API key, for [`ConfigView`] and provider status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyStatus {
    pub has_api_key: bool,
    /// `"…"` + the last four characters, never more (see [`api_key_hint`]).
    pub api_key_hint: Option<String>,
}

impl KeyStatus {
    /// The status of a resolved key (`None` = no key).
    pub fn of(key: Option<&str>) -> Self {
        match key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(k) => KeyStatus { has_api_key: true, api_key_hint: Some(api_key_hint(k)) },
            None => KeyStatus::default(),
        }
    }
}

/// A provider entry of [`ConfigView`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfigView {
    pub profile: ProfileKind,
    pub preset: Option<String>,
    /// Without user name, password, query string or fragment.
    pub base_url: String,
    pub api_key_env: Option<String>,
    /// Header names with every value replaced by `"<redacted>"`.
    pub headers: BTreeMap<String, String>,
    pub max_retries: u32,
    pub connect_timeout_secs: u64,
    pub idle_timeout_secs: u64,
    pub models: Vec<ModelInfo>,
    pub discover_models: bool,
    pub model_filter: Vec<String>,
    pub curate_models: bool,
    pub has_api_key: bool,
    pub api_key_hint: Option<String>,
}

impl Default for ProviderConfigView {
    fn default() -> Self {
        ProviderConfigView::new(&ProviderConfig::default(), KeyStatus::default())
    }
}

/// What a redacted header value reads as in a [`ConfigView`].
pub const REDACTED: &str = "<redacted>";

impl ProviderConfigView {
    pub fn new(p: &ProviderConfig, key: KeyStatus) -> Self {
        Self {
            profile: p.profile,
            preset: p.preset.clone(),
            base_url: strip_url_credentials(&p.base_url),
            api_key_env: p.api_key_env.clone(),
            headers: p.headers.keys().map(|k| (k.clone(), REDACTED.to_owned())).collect(),
            max_retries: p.max_retries,
            connect_timeout_secs: p.connect_timeout_secs,
            idle_timeout_secs: p.idle_timeout_secs,
            models: p.models.clone(),
            discover_models: p.discover_models,
            model_filter: p.model_filter.clone(),
            curate_models: p.curate_models,
            has_api_key: key.has_api_key,
            api_key_hint: key.api_key_hint,
        }
    }
}

impl ConfigView {
    /// The client view of `config`; `key` tells for each provider (id, entry) whether a key is
    /// available. The key itself never enters the view.
    pub fn new(config: &Config, key: impl Fn(&str, &ProviderConfig) -> KeyStatus) -> Self {
        Self {
            default_model: config.default_model.clone(),
            default_effort: config.default_effort,
            permission_mode: config.permission_mode,
            resume_on_start: config.resume_on_start,
            providers: config
                .providers
                .iter()
                .map(|(id, p)| (id.clone(), ProviderConfigView::new(p, key(id, p))))
                .collect(),
            shell: config.shell.clone(),
            limits: config.limits.clone(),
            ui: config.ui.clone(),
            permissions: config.permissions.clone(),
            webfetch: config.webfetch.clone(),
            search: SearchConfig { searxng_url: strip_url_credentials(&config.search.searxng_url), ..config.search.clone() },
            git: config.git.clone(),
            desktop: config.desktop.clone(),
        }
    }
}

/// `"…"` + the last four characters of a key. A key of eight characters or fewer gets `"…"` alone:
/// four characters would be half of it.
pub fn api_key_hint(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.len() <= 8 {
        return "…".to_owned();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("…{tail}")
}

/// A URL with any user name and password removed and the query string and fragment cut (where
/// tokens travel): what a client may be shown of a provider's `base_url`.
pub fn strip_url_credentials(raw: &str) -> String {
    let raw = raw.trim();
    let head = match raw.find(['?', '#']) {
        Some(i) => &raw[..i],
        None => raw,
    };
    match head.split_once("://") {
        Some((scheme, rest)) => {
            let authority_end = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(authority_end);
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}{path}")
        }
        // Not a URL: nothing recognizable to strip except a `user@` prefix.
        None => head.rsplit_once('@').map_or(head, |(_, rest)| rest).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_redacted_for_messages() {
        assert_eq!(redact_url("https://api.example.com/v1"), "https://api.example.com/v1");
        assert_eq!(redact_url("http://user:pw@127.0.0.1:11434/v1"), "http://<redacted>@127.0.0.1:11434/v1");
        assert_eq!(redact_url("https://host/v1?api_key=abc#frag"), "https://host/v1?<elided>");
        assert_eq!(redact_url("https://tok@host?x=1"), "https://<redacted>@host?<elided>");
        assert_eq!(redact_url(""), "");
    }

    #[test]
    fn provider_debug_hides_credentials() {
        let mut p = ProviderConfig { base_url: "https://u:pw@h.example/v1?key=zzz".into(), api_key: Some("sk-secret".into()), ..ProviderConfig::default() };
        p.headers.insert("X-Token".into(), "hdr-secret".into());
        let shown = format!("{p:?}");
        for secret in ["sk-secret", "hdr-secret", "pw", "zzz"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains("X-Token") && shown.contains("<redacted>"), "{shown}");
        assert!(format!("{:?}", ProviderConfig::default()).contains("api_key: None"));
    }

    #[test]
    fn empty_config_gets_defaults() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
        assert!(c.providers.contains_key("deepseek"));
    }

    #[test]
    fn ui_defaults_and_unknown_keys_are_kept() {
        let ui = UiConfig::default();
        assert_eq!((ui.theme, ui.font_size, ui.notifications), (UiTheme::Dark, 14, true));
        let parsed: UiConfig =
            serde_json::from_value(serde_json::json!({"theme": "system", "font_size": 16, "sidebar_width": 280, "accent": {"hue": 210}}))
                .unwrap();
        assert_eq!(parsed.theme, UiTheme::System);
        assert_eq!(parsed.font_size, 16);
        assert!(parsed.collapse_reasoning, "missing keys keep their defaults");
        assert_eq!(parsed.extra["sidebar_width"], 280);
        let back = serde_json::to_value(&parsed).unwrap();
        assert_eq!(back["sidebar_width"], 280);
        assert_eq!(back["accent"]["hue"], 210);
        assert_eq!(back["theme"], "system");
        assert!(serde_json::from_value::<UiConfig>(serde_json::json!({"theme": "neon"})).is_err());
    }

    #[test]
    fn config_view_never_carries_credentials() {
        let mut config = Config::default();
        let mut p = ProviderConfig {
            base_url: "https://user:pw-secret@gw.example/v1?key=q-secret#f-secret".into(),
            api_key: Some("sk-live-key-secret".into()),
            ..ProviderConfig::default()
        };
        p.headers.insert("X-Api-Key".into(), "hdr-secret".into());
        config.providers.insert("custom".into(), p);
        let view = ConfigView::new(&config, |id, _| {
            if id == "custom" { KeyStatus::of(Some("sk-live-key-secret")) } else { KeyStatus::default() }
        });
        let json = serde_json::to_string(&view).unwrap();
        for secret in ["pw-secret", "q-secret", "f-secret", "sk-live-key-secret", "hdr-secret", "\"api_key\""] {
            assert!(!json.contains(secret), "{secret} in {json}");
        }
        let custom = &view.providers["custom"];
        assert_eq!(custom.base_url, "https://gw.example/v1");
        assert_eq!(custom.headers["X-Api-Key"], REDACTED);
        assert!(custom.has_api_key);
        assert_eq!(custom.api_key_hint.as_deref(), Some("…cret"));
        assert!(!view.providers["deepseek"].has_api_key);
        // Every key of `Config` is in the view (a field added to Config must be added here too).
        let full = serde_json::to_value(&config).unwrap();
        let shown = serde_json::to_value(&view).unwrap();
        for key in full.as_object().unwrap().keys() {
            assert!(shown.get(key).is_some(), "ConfigView lacks `{key}`");
        }
        for key in full["providers"]["custom"].as_object().unwrap().keys() {
            assert!(key == "api_key" || shown["providers"]["custom"].get(key).is_some(), "ProviderConfigView lacks `{key}`");
        }
        // A view read back with serde defaults is the same.
        assert_eq!(serde_json::from_value::<ConfigView>(shown).unwrap(), view);
    }

    #[test]
    fn key_hints_and_url_stripping() {
        assert_eq!(api_key_hint("sk-or-v1-0123456789abcdef"), "…cdef");
        assert_eq!(api_key_hint("short"), "…");
        assert_eq!(api_key_hint("12345678"), "…");
        assert_eq!(KeyStatus::of(Some("  ")), KeyStatus::default());
        assert_eq!(strip_url_credentials("http://u:p@127.0.0.1:11434/v1"), "http://127.0.0.1:11434/v1");
        assert_eq!(strip_url_credentials("https://host/v1?api_key=x"), "https://host/v1");
        assert_eq!(strip_url_credentials("https://api.deepseek.com"), "https://api.deepseek.com");
        assert_eq!(strip_url_credentials("tok@host/v1"), "host/v1");
        assert_eq!(strip_url_credentials(""), "");
    }
}
