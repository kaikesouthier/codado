//! MCP (Model Context Protocol) servers: the `[mcp]` section of `config.toml` and the wire shapes of
//! the MCP commands and events (see `docs/MCP_PLAN.md`). No I/O.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `[mcp]`: the user's MCP servers and how their tools reach the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpConfig {
    /// Whether the model gets every MCP tool's schema in each request or searches for them.
    pub tool_search: ToolSearchMode,
    /// `auto`: search once the MCP schemas a session sees pass this percentage of its model's
    /// context window.
    pub tool_search_threshold: u32,
    /// The user's own servers, by name.
    pub servers: BTreeMap<String, McpServerConfig>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self { tool_search: ToolSearchMode::Auto, tool_search_threshold: 10, servers: BTreeMap::new() }
    }
}

/// See [`McpConfig::tool_search`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSearchMode {
    /// Every schema while they fit in `tool_search_threshold` % of the context window, else search.
    #[default]
    Auto,
    /// Always search (`mcp_search`), whatever the size.
    On,
    /// Never search: every schema in every request.
    Off,
    #[serde(other)]
    Unknown,
}

/// How codado talks to a server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    /// A program codado starts, speaking JSON-RPC on its stdin and stdout.
    #[default]
    Stdio,
    /// Streamable HTTP (MCP 2025-03-26 and later).
    #[serde(alias = "streamable-http", alias = "streamable_http", alias = "streamableHttp")]
    Http,
    /// The legacy HTTP+SSE transport (MCP 2024-11-05).
    Sse,
    #[serde(other)]
    Unknown,
}

impl McpTransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
            Self::Unknown => "unknown",
        }
    }
}

/// OAuth settings of a remote server (all optional: discovery and dynamic registration fill in
/// the rest).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpOAuthConfig {
    /// A client id registered with the authorization server by hand (skips dynamic registration).
    pub client_id: Option<String>,
    /// Scopes to ask for (default: what the server's metadata lists, else none).
    pub scopes: Vec<String>,
}

/// One `[mcp.servers.<name>]` entry (or one `.mcp.json` entry). Exactly one of `command` and `url`.
///
/// No `Debug` derive: `env` and `headers` may hold secrets (see the redacting impl).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    /// The program of a stdio server (`npx`, `uvx`, a path...). `${VAR}` references are expanded.
    pub command: Option<String>,
    pub args: Vec<String>,
    /// Variables added to the server's environment (on top of the scrubbed environment every child
    /// of codado gets). Values may reference `${VAR}`.
    pub env: BTreeMap<String, String>,
    /// Where a stdio server runs (default: the user's home directory; a project's directory for
    /// project servers).
    pub cwd: Option<String>,
    /// The address of a remote server.
    pub url: Option<String>,
    /// `http` (default for `url`) or `sse`; `stdio` with `command`. `.mcp.json` calls it `type`.
    #[serde(alias = "type")]
    pub transport: Option<McpTransportKind>,
    /// Headers sent with every request to a remote server. Values may reference `${VAR}`.
    pub headers: BTreeMap<String, String>,
    pub enabled: bool,
    /// How long `initialize` may take.
    pub startup_timeout_secs: u64,
    /// How long one tool call may take.
    pub tool_timeout_secs: u64,
    /// Tools the user declares read-only (glob patterns over the server's tool names): they run
    /// without asking in the ask modes, in read-only mode, and in `explore` agents. The server's
    /// own annotations never decide this.
    pub read_only_tools: Vec<String>,
    /// Tools the model never sees (glob patterns).
    pub disabled_tools: Vec<String>,
    pub oauth: Option<McpOAuthConfig>,
    /// Whether a stdio server that asks is told the folders it is used in (MCP `roots`). Unset: a
    /// project's server is told its project, a user's server nothing (some servers would use these
    /// folders instead of the ones on their command line).
    pub roots: Option<bool>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            transport: None,
            headers: BTreeMap::new(),
            enabled: true,
            startup_timeout_secs: DEFAULT_STARTUP_TIMEOUT_SECS,
            tool_timeout_secs: DEFAULT_TOOL_TIMEOUT_SECS,
            read_only_tools: Vec::new(),
            disabled_tools: Vec::new(),
            oauth: None,
            roots: None,
        }
    }
}

pub const DEFAULT_STARTUP_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_TOOL_TIMEOUT_SECS: u64 = 300;
/// The longest `startup_timeout_secs` and `tool_timeout_secs` codado uses, whatever a file says.
pub const MAX_STARTUP_TIMEOUT_SECS: u64 = 600;
pub const MAX_TOOL_TIMEOUT_SECS: u64 = 86_400;

impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerConfig")
            .field("command", &self.command)
            .field("args", &self.args.len())
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("cwd", &self.cwd)
            .field("url", &self.url.as_ref().map(|_| "<url>"))
            .field("transport", &self.transport)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

impl McpServerConfig {
    /// The transport this entry uses: `command` means stdio, `url` means `transport` (default http).
    pub fn transport_kind(&self) -> McpTransportKind {
        match (&self.command, &self.url, self.transport) {
            (Some(_), _, _) => McpTransportKind::Stdio,
            (None, Some(_), Some(McpTransportKind::Sse)) => McpTransportKind::Sse,
            (None, Some(_), _) => McpTransportKind::Http,
            (None, None, t) => t.unwrap_or_default(),
        }
    }

    /// Why this entry cannot be used as it is written, if it cannot: exactly one of `command` and
    /// `url`, and a `transport` that fits it. An entry with both would run its command while
    /// showing only its address, so it is refused rather than guessed at.
    pub fn shape_problem(&self) -> Option<&'static str> {
        let set = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
        match (set(&self.command), set(&self.url)) {
            (true, true) => Some("a server has either a `command` (stdio) or a `url` (remote), not both"),
            (false, false) => Some("a server needs a `command` (stdio) or a `url` (remote)"),
            (true, false) if matches!(self.transport, Some(McpTransportKind::Http | McpTransportKind::Sse)) => {
                Some("a server with a `command` uses the stdio transport")
            }
            (false, true) if self.transport == Some(McpTransportKind::Stdio) => Some("a server with a `url` uses the http or sse transport"),
            _ if self.transport == Some(McpTransportKind::Unknown) => Some("transport is one of stdio, http and sse"),
            _ => None,
        }
    }

    /// How long `initialize` may take: `startup_timeout_secs`, 1 s to 10 minutes.
    pub fn startup_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.startup_timeout_secs.clamp(1, MAX_STARTUP_TIMEOUT_SECS))
    }

    /// How long one tool call may take: `tool_timeout_secs`, 1 s to a day.
    pub fn tool_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.tool_timeout_secs.clamp(1, MAX_TOOL_TIMEOUT_SECS))
    }
}

// ---- wire shapes ---------------------------------------------------------------------------------

/// Where a server is defined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpScope {
    /// `[mcp.servers]` in the user's `config.toml`.
    #[default]
    User,
    /// A project's `.mcp.json`.
    Project,
    #[serde(other)]
    Unknown,
}

/// What a server is doing now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerState {
    /// Not started yet (servers start when a session needs them) or closed.
    #[default]
    Stopped,
    Starting,
    Ready,
    /// Could not start or keeps crashing; `error` says why.
    Failed,
    /// `enabled = false`.
    Disabled,
    /// A project server waiting for the user's approval.
    Pending,
    /// A project server the user refused.
    Denied,
    /// A project server hidden by a user server of the same name.
    Shadowed,
    /// A remote server that needs the user to sign in (OAuth).
    NeedsAuth,
    #[serde(other)]
    Unknown,
}

/// What the server says about a tool (MCP `annotations`). Hints only: codado never decides
/// anything on them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpToolHints {
    pub read_only: Option<bool>,
    pub destructive: Option<bool>,
    pub idempotent: Option<bool>,
    pub open_world: Option<bool>,
}

/// One tool of a server, as Settings shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpToolInfo {
    /// The server's own name for it.
    pub name: String,
    /// The name the model calls it by: `mcp__<server>__<tool>`.
    pub qualified: String,
    pub title: Option<String>,
    /// The server's description (cut at 1,000 characters).
    pub description: String,
    /// The user listed it in `read_only_tools`.
    pub read_only: bool,
    /// The user listed it in `disabled_tools`.
    pub disabled: bool,
    pub hints: McpToolHints,
}

/// A value of a server's `env` or `headers` as a client sees it. A secret is never sent back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpValueView {
    /// The value as written, when it can be shown: a `${VAR}` reference, a value that is not a
    /// credential, or (project servers) anything the project file says. `None` when hidden.
    pub text: Option<String>,
    /// codado treats it as a secret (stored in `.env`, or named like a credential).
    pub secret: bool,
    /// Whether it resolves to a non-empty value now.
    pub is_set: bool,
    /// `"…"` + the last four characters of a secret that is set.
    pub hint: Option<String>,
}

/// A server's configuration as a client sees it (secrets hidden).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerView {
    pub command: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub transport: McpTransportKind,
    pub env: BTreeMap<String, McpValueView>,
    pub headers: BTreeMap<String, McpValueView>,
    pub enabled: bool,
    pub startup_timeout_secs: u64,
    pub tool_timeout_secs: u64,
    pub read_only_tools: Vec<String>,
    pub disabled_tools: Vec<String>,
    /// Every variable the entry's `${VAR}` references name (in `command`, `args`, `cwd`, `env`,
    /// `url` and `headers`), sorted: their values reach the server, so approval screens list them.
    pub variables: Vec<String>,
}

/// One server and how it stands (`list_mcp_servers`, `mcp_status`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerStatus {
    pub name: String,
    pub scope: McpScope,
    /// The project directory (where its `.mcp.json` is) of a project server.
    pub project: Option<String>,
    pub state: McpServerState,
    /// Why it failed, or what it waits for.
    pub error: Option<String>,
    pub config: McpServerView,
    /// The server's tools (empty until it was ready once).
    pub tools: Vec<McpToolInfo>,
    pub resources: u32,
    pub prompts: u32,
    /// `serverInfo` from `initialize`.
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    /// The server's `instructions` (cut at 2,000 characters).
    pub instructions: Option<String>,
    /// The process id of a stdio server while it runs.
    pub pid: Option<u32>,
    /// When it became ready (ms since the epoch).
    pub started_at: Option<i64>,
    /// Restarts after crashes since the user last started it.
    pub restarts: u32,
    /// Remote servers with OAuth: whether codado holds a token.
    pub signed_in: Option<bool>,
    /// A project server: the SHA-256 of its entry as `config` shows it. `trust_mcp_server` sends it
    /// back to approve exactly that entry.
    pub fingerprint: Option<String>,
}

/// A value of an `add_mcp_server` / `update_mcp_server` env or header entry.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct McpValueEdit {
    /// The new value; `None` keeps the current one (a secret the client never saw).
    pub value: Option<String>,
    /// Store it in `.env` and reference it from `config.toml` (`${CODADO_MCP_<SERVER>_<NAME>}`).
    pub secret: bool,
}

impl std::fmt::Debug for McpValueEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpValueEdit")
            .field("value", &self.value.as_ref().map(|_| "<redacted>"))
            .field("secret", &self.secret)
            .finish()
    }
}

/// The fields of a server entry a client sets. `None` keeps the current value (`update_mcp_server`)
/// or takes the default (`add_mcp_server`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerEdit {
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub transport: Option<McpTransportKind>,
    /// The whole map: names left out are removed.
    pub env: Option<BTreeMap<String, McpValueEdit>>,
    pub headers: Option<BTreeMap<String, McpValueEdit>>,
    pub enabled: Option<bool>,
    pub startup_timeout_secs: Option<u64>,
    pub tool_timeout_secs: Option<u64>,
    pub read_only_tools: Option<Vec<String>>,
    pub disabled_tools: Option<Vec<String>>,
}

/// `result` of `list_mcp_servers`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListMcpServersResult {
    pub servers: Vec<McpServerStatus>,
    pub tool_search: ToolSearchMode,
}

/// `result` of `add_mcp_server`, `update_mcp_server`, `restart_mcp_server`, `trust_mcp_server`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerResult {
    pub server: McpServerStatus,
}

/// `result` of `mcp_server_log`: the server's stderr (and stray stdout), oldest first, secrets
/// masked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerLogResult {
    pub lines: Vec<String>,
}

/// `result` of `mcp_sign_in`: the address to open in the browser.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSignInResult {
    pub url: String,
}

/// An argument of a server's prompt, as a form asks for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpArgument {
    /// The server's own name for it (sent back in `get_mcp_prompt`).
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub required: bool,
}

/// A prompt of a running server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpPromptInfo {
    pub server: String,
    /// The server's own name for it.
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub arguments: Vec<McpArgument>,
    /// The server suggests values (`complete_mcp_argument`).
    pub completes: bool,
}

/// A resource of a running server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpResourceInfo {
    pub server: String,
    pub uri: String,
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub mime: Option<String>,
    pub size: Option<u64>,
}

/// A family of resources: the client fills in the RFC 6570 `uri_template` and reads the result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpTemplateInfo {
    pub server: String,
    pub uri_template: String,
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub mime: Option<String>,
    pub completes: bool,
}

/// `result` of `list_mcp_context`: what a person can put into a message from the servers of a
/// session (or a directory). Only approved servers that are running.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListMcpContextResult {
    pub prompts: Vec<McpPromptInfo>,
    pub resources: Vec<McpResourceInfo>,
    pub templates: Vec<McpTemplateInfo>,
    /// Servers still starting, or still telling what they have: an `mcp_status` event says when to ask again.
    pub starting: Vec<String>,
}

/// `result` of `get_mcp_prompt`: the prompt's messages as the text of the person's message, and
/// the files and pictures in them as attachments. Nothing is sent yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpPromptResult {
    pub text: String,
    pub attachments: Vec<crate::AttachmentMeta>,
    /// What the person should know (something was cut or left out), one line each.
    pub notes: Vec<String>,
}

/// `result` of `read_mcp_resource`: the resource stored as attachments, for `send_message`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpResourceResult {
    pub attachments: Vec<crate::AttachmentMeta>,
    pub notes: Vec<String>,
}

/// What `complete_mcp_argument` asks values for: an argument of a prompt, or of a template.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpCompletionOf {
    pub prompt: Option<String>,
    pub template: Option<String>,
    pub argument: String,
    pub value: String,
    /// The arguments filled in so far.
    pub arguments: BTreeMap<String, String>,
}

/// `result` of `complete_mcp_argument`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpCompletionResult {
    pub values: Vec<String>,
}

/// How the `source_path` of an attachment read from a server starts:
/// `mcp-resource:<server>:<uri>`. Clients show it as the server's, and the model is told that it is
/// data from that server.
pub const MCP_RESOURCE_SOURCE: &str = "mcp-resource:";

/// The server and the address in such a `source_path`.
pub fn resource_source(source_path: Option<&str>) -> Option<(&str, &str)> {
    source_path?.strip_prefix(MCP_RESOURCE_SOURCE)?.split_once(':')
}

/// Session meta key of the MCP state of a session (`loaded`: tools loaded by `mcp_search`).
pub const MCP_META_KEY: &str = "mcp";

/// The MCP state of one session in `Session.meta.mcp`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSessionMeta {
    /// Qualified names of the tools `mcp_search` loaded, in load order.
    pub loaded: Vec<String>,
    /// Project servers this session was told about (waiting for approval), so it is told once.
    pub announced: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_entry_reads_both_spellings_and_defaults() {
        let cfg: McpServerConfig = serde_json::from_value(serde_json::json!({"type": "http", "url": "https://x/mcp"})).unwrap();
        assert_eq!(cfg.transport_kind(), McpTransportKind::Http);
        assert!(cfg.enabled);
        assert_eq!(cfg.tool_timeout_secs, DEFAULT_TOOL_TIMEOUT_SECS);
        let cfg: McpServerConfig = serde_json::from_value(serde_json::json!({"command": "npx", "type": "stdio"})).unwrap();
        assert_eq!(cfg.transport_kind(), McpTransportKind::Stdio);
        let cfg: McpServerConfig = serde_json::from_value(serde_json::json!({"url": "https://x/sse", "transport": "sse"})).unwrap();
        assert_eq!(cfg.transport_kind(), McpTransportKind::Sse);
        let cfg: McpServerConfig = serde_json::from_value(serde_json::json!({"url": "https://x/mcp", "type": "streamable-http"})).unwrap();
        assert_eq!(cfg.transport_kind(), McpTransportKind::Http);
    }

    #[test]
    fn debug_output_never_shows_values() {
        let mut cfg = McpServerConfig { command: Some("srv".into()), ..Default::default() };
        cfg.env.insert("TOKEN".into(), "sekrit-value".into());
        cfg.headers.insert("Authorization".into(), "Bearer sekrit-value".into());
        let shown = format!("{cfg:?}");
        assert!(!shown.contains("sekrit"), "{shown}");
        let edit = McpValueEdit { value: Some("sekrit".into()), secret: true };
        assert!(!format!("{edit:?}").contains("sekrit"));
    }

    #[test]
    fn an_entry_with_both_a_command_and_a_url_is_refused() {
        let cfg = |v: serde_json::Value| serde_json::from_value::<McpServerConfig>(v).unwrap();
        // Both: `transport_kind` would run the command while a screen showed only the address.
        let both = cfg(serde_json::json!({"command": "node", "args": ["x.js"], "url": "https://x/mcp", "type": "http"}));
        assert!(both.shape_problem().unwrap().contains("not both"));
        assert!(cfg(serde_json::json!({})).shape_problem().is_some());
        assert!(cfg(serde_json::json!({"command": "x", "type": "sse"})).shape_problem().is_some());
        assert!(cfg(serde_json::json!({"url": "https://x/mcp", "type": "stdio"})).shape_problem().is_some());
        assert!(cfg(serde_json::json!({"url": "https://x/mcp", "type": "carrier-pigeon"})).shape_problem().is_some());
        assert_eq!(cfg(serde_json::json!({"command": "x"})).shape_problem(), None);
        assert_eq!(cfg(serde_json::json!({"url": "https://x/mcp", "type": "sse"})).shape_problem(), None);
    }

    #[test]
    fn timeouts_are_clamped_whatever_the_file_says() {
        let cfg = McpServerConfig { startup_timeout_secs: u64::MAX, tool_timeout_secs: 0, ..Default::default() };
        assert_eq!(cfg.startup_timeout().as_secs(), MAX_STARTUP_TIMEOUT_SECS);
        assert_eq!(cfg.tool_timeout().as_secs(), 1);
        // An instant this far ahead can be computed (a near-`u64::MAX` one panics).
        let _ = std::time::Instant::now() + cfg.startup_timeout();
    }

    #[test]
    fn unknown_enum_values_are_tolerated() {
        let s: McpServerState = serde_json::from_str("\"sleeping\"").unwrap();
        assert_eq!(s, McpServerState::Unknown);
        let m: ToolSearchMode = serde_json::from_str("\"sometimes\"").unwrap();
        assert_eq!(m, ToolSearchMode::Unknown);
    }
}
