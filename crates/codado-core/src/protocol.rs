//! Client <-> daemon wire protocol (JSON text frames over WebSocket).

use crate::ids::*;
use crate::model::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u32 = 1;

/// Written by the daemon to `<data_dir>/daemon.json`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub version: String,
    pub protocol_version: u32,
    pub started_at: i64,
}

// The token controls the daemon: it must never reach a log line through `{:?}`.
impl std::fmt::Debug for DaemonInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonInfo")
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .field("version", &self.version)
            .field("protocol_version", &self.protocol_version)
            .field("started_at", &self.started_at)
            .finish()
    }
}

/// The daemon token as it travels in a frame (`Hello.token`). Serializes as a plain string; its
/// `Debug` output is redacted so a logged `Command` never contains the credential.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AuthToken(String);

impl AuthToken {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthToken(<redacted>)")
    }
}

/// A provider API key as it travels in `set_api_key`. Serializes as a plain string; its `Debug`
/// output is redacted so a logged `Command` never contains the key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientFrame {
    pub id: u64,
    pub cmd: Command,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownMode {
    /// Finish running turns, then exit.
    #[default]
    Graceful,
    /// Stop at the next step boundary (grace period), persist, exit; a new daemon resumes.
    Handoff,
    /// Cancel everything immediately (state is still persisted).
    Now,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Hello {
        protocol_version: u32,
        client: String,
        /// The daemon token, for clients that cannot put it in a header or the URL (a browser
        /// WebSocket). Required in the first frame when the upgrade request carried no
        /// credential; otherwise ignored. Never logged (see [`AuthToken`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<AuthToken>,
    },
    ListSessions,
    CreateSession {
        cwd: String,
        #[serde(default)]
        model: Option<ModelRef>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        effort: Option<Effort>,
        #[serde(default)]
        permission_mode: Option<PermissionMode>,
        #[serde(default)]
        parent_id: Option<SessionId>,
        #[serde(default)]
        group_id: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
    },
    GetSession {
        session_id: SessionId,
    },
    DeleteSession {
        session_id: SessionId,
    },
    RenameSession {
        session_id: SessionId,
        title: String,
    },
    Subscribe {
        session_id: SessionId,
    },
    Unsubscribe {
        session_id: SessionId,
    },
    SendMessage {
        session_id: SessionId,
        text: String,
        #[serde(default)]
        attachments: Vec<AttachmentId>,
        #[serde(default)]
        delivery: Delivery,
        #[serde(default)]
        origin: Option<MessageOrigin>,
        /// The client's own id for this send (1 to 128 printable characters). A send whose
        /// `client_msg_id` the session already has (still queued, or a user message of the
        /// history) is not added again: the answer names the existing message
        /// (`SendResult.duplicate`). Lets a client re-send after a lost answer without running
        /// a prompt twice. Optional; omitted, every send is new.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_msg_id: Option<String>,
    },
    Abort {
        session_id: SessionId,
        /// Stop only this session's turn: its running agents keep working, and their reports wait
        /// in the session until the user writes again (they start no turn). Omitted or false: the
        /// agents stop too (one kill switch). A daemon whose `HelloResult.features` lacks
        /// `abort_keep_agents` ignores it and stops everything.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keep_agents: bool,
    },
    RespondPermission {
        request_id: RequestId,
        decision: PermissionDecision,
        #[serde(default)]
        note: Option<String>,
    },
    SetModel {
        session_id: SessionId,
        model: ModelRef,
        #[serde(default)]
        effort: Option<Effort>,
    },
    SetPermissionMode {
        session_id: SessionId,
        mode: PermissionMode,
    },
    ListModels,
    /// Re-fetch live model lists from every provider; returns the merged list.
    RefreshModels,
    /// The second step of a "delete and scrub" (after `delete_session`): truncates the write-ahead
    /// log and rewrites the database without the free pages, so nothing deleted earlier is left in
    /// the files (`secure_delete` already zeroes what is deleted now; this matters for data
    /// deleted by builds that did not have it). Blocks every write while it runs, so it is an
    /// explicit action and never automatic. Answers `{}` when done.
    ScrubStore,
    Shutdown {
        #[serde(default)]
        mode: ShutdownMode,
    },

    // ---- desktop additions (docs/desktop/PROTOCOL_ADDITIONS.md); all optional for clients ----
    /// Files under a session's directory (or `cwd`) ranked for an `@` mention → [`ListFilesResult`].
    ListFiles {
        /// The session whose directory is listed; without it `cwd` is required.
        #[serde(default)]
        session_id: Option<SessionId>,
        #[serde(default)]
        cwd: Option<String>,
        /// Fuzzy query; empty = the most recently modified files.
        #[serde(default)]
        query: String,
        /// Default 50, at most 1000.
        #[serde(default)]
        limit: Option<u32>,
    },
    /// → [`ConfigResult`].
    GetConfig,
    /// A JSON merge-patch on config.toml, limited to an allowlist of fields (others are refused
    /// with `forbidden_field`) → [`ConfigResult`].
    UpdateConfig {
        patch: Value,
    },
    /// Stores (or with `key: null` removes) a provider's API key in `<config_dir>/.env` →
    /// [`SetApiKeyResult`]. The key is never sent back.
    SetApiKey {
        provider: String,
        #[serde(default)]
        key: Option<ApiKey>,
    },
    /// Contacts the provider's configured endpoint (its model list) → [`TestProviderResult`].
    TestProvider {
        provider: String,
    },
    /// Every `web_search` engine and how it stands now → [`ListSearchEnginesResult`].
    ListSearchEngines,
    /// Stores (or with `key: null` removes) a search engine's API key in `<config_dir>/.env` →
    /// [`SetSearchKeyResult`]. The key is never sent back. DeepSeek is not set here: it uses the
    /// DeepSeek provider's key.
    SetSearchKey {
        engine: String,
        #[serde(default)]
        key: Option<ApiKey>,
    },
    /// One real search on one engine (it spends a search where searches cost money) →
    /// [`TestSearchEngineResult`].
    TestSearchEngine {
        engine: String,
    },
    /// Full-text search over session titles and message text → [`SearchSessionsResult`].
    SearchSessions {
        query: String,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Spend since `since` (ms since the epoch) → [`UsageSummary`].
    UsageSummary {
        #[serde(default)]
        since: i64,
    },
    /// → [`ListProvidersResult`].
    ListProviders,
    /// The OpenAI-compatible services codado knows how to talk to → [`ListProviderPresetsResult`].
    ListProviderPresets,
    /// Adds a provider (a new id only: an existing entry is never changed, so no key can be sent
    /// somewhere else) from a preset and/or a base URL, with an optional key → [`AddProviderResult`].
    /// The connection is tested first and nothing is saved when the test fails, unless `force`.
    AddProvider {
        id: String,
        #[serde(default)]
        preset: Option<String>,
        /// Required without a preset; for a preset it replaces the preset's address (local servers).
        #[serde(default)]
        base_url: Option<String>,
        #[serde(default)]
        api_key: Option<ApiKey>,
        #[serde(default)]
        force: bool,
    },
    /// Removes a provider from config.toml, and the key codado stored for it from `.env` → `{}`.
    /// The provider of the default model cannot be removed.
    RemoveProvider {
        id: String,
    },
    /// Changes a provider's address, extra headers or model-list settings (see [`ProviderEdit`])
    /// → [`UpdateProviderResult`]. A changed connection is tested first and nothing is saved when
    /// the test fails, unless `force`. The key and header values the provider has never go to a
    /// different origin: there it gets only `api_key` and the header values sent in this command.
    UpdateProvider {
        id: String,
        #[serde(flatten)]
        edit: ProviderEdit,
        /// The key to use from now on (written to `.env`, never sent back).
        #[serde(default)]
        api_key: Option<ApiKey>,
        #[serde(default)]
        force: bool,
    },
    /// Git branch, uncommitted changes and upstream of a directory → [`WorkspaceInfo`].
    GetWorkspaceInfo {
        cwd: String,
    },
    /// The session's remembered "allow always" rules → [`ListAllowRulesResult`].
    ListAllowRules {
        session_id: SessionId,
    },
    /// → `{}`.
    RemoveAllowRule {
        session_id: SessionId,
        rule_id: String,
    },
    /// Background jobs of one session, or of every session when `session_id` is null →
    /// [`ListJobsResult`].
    ListJobs {
        #[serde(default)]
        session_id: Option<SessionId>,
    },
    /// Replaces the text of a queued message → `{}`.
    UpdateQueued {
        session_id: SessionId,
        message_id: MessageId,
        text: String,
    },
    /// Takes a message out of the queue → `{}`.
    RemoveQueued {
        session_id: SessionId,
        message_id: MessageId,
    },
    /// Turns a queued message into a steering message (delivered at the next step boundary) →
    /// `{}`.
    PromoteQueued {
        session_id: SessionId,
        message_id: MessageId,
    },
    /// Runs the last user turn again after it failed or was stopped, without repeating the user's
    /// message → `{}`. The trailing failed or aborted answers are marked
    /// [`Message::discarded`] (kept and shown, never sent to the model again; announced with
    /// `messages_discarded`) and a new turn continues from the last answer that did not fail.
    /// `invalid` while a turn runs or when there is nothing to retry (the last turn completed).
    RetryTurn {
        session_id: SessionId,
    },
    /// Stops a background job (its whole process tree) for the user, without a permission prompt
    /// → [`KillJobResult`]; `job_exited` follows. `not_found` for an unknown job.
    KillJob {
        job_id: JobId,
    },

    // ---- watchguard (docs/desktop/PROTOCOL_ADDITIONS.md) ---------------------------------------
    /// Starts (or changes) the watchguard of a session: a cheap model checks the session against
    /// `objective` and nudges it when it stalls or drifts → [`WatchResult`] (the stored watch).
    /// Changing the objective restarts the counters; changing only the settings keeps them.
    SetWatch {
        session_id: SessionId,
        objective: String,
        #[serde(default)]
        settings: WatchSettings,
    },
    /// Stops watching a session and forgets its watch → `{}`.
    ClearWatch {
        session_id: SessionId,
    },
    /// → [`WatchResult`] (`watch: null` when the session is not watched).
    GetWatch {
        session_id: SessionId,
    },

    // ---- compaction ----------------------------------------------------------------------------
    /// Summarizes older turns of a session into a structured checkpoint (`Session.meta.compaction`)
    /// while keeping recent turns verbatim, freeing context window space and unlocking sessions
    /// stuck on context overflow → [`CompactSessionResult`].
    CompactSession {
        session_id: SessionId,
        /// Optional instructions for what the checkpoint summary should emphasize.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus: Option<String>,
    },

    // ---- forks, rewind, removing messages (docs/FORKS_PLAN.md) ---------------------------------
    /// A new session holding the context up to a message; the source is not touched ->
    /// [`ForkSessionResult`]. Works on any stored session, and while the source runs as long as
    /// the point is finished. `invalid` for a message still being written, `not_found` for an
    /// unknown session or message.
    ForkSession {
        session_id: SessionId,
        message_id: MessageId,
        #[serde(default)]
        position: ForkPosition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
    },
    /// Takes messages out of the context; they stay stored and shown, and `restore_messages`
    /// brings them back -> [`DiscardMessagesResult`]; `messages_discarded` follows. `invalid` while
    /// a turn or compaction runs, when a user message is queued, or when the messages are part of
    /// the compaction summary and `allow_summary_reset` is not set.
    DiscardMessages {
        session_id: SessionId,
        message_id: MessageId,
        scope: DiscardScope,
        #[serde(default)]
        allow_summary_reset: bool,
    },
    /// Puts removed messages back into the context -> [`RestoreMessagesResult`];
    /// `messages_restored` follows. Same refusals as `discard_messages`.
    RestoreMessages {
        session_id: SessionId,
        message_ids: Vec<MessageId>,
        #[serde(default)]
        allow_summary_reset: bool,
    },
    /// Erases removed messages for good: text, tool output, attachments and search entries go, the
    /// spend stays -> [`EraseMessagesResult`]; `messages_erased` follows. `invalid` for a message
    /// that was not removed first.
    EraseMessages {
        session_id: SessionId,
        message_ids: Vec<MessageId>,
    },

    // ---- optimize prompt (docs/PROMPT_HELPER_PLAN.md) ------------------------------------------
    /// Starts a hidden, short-lived session of a quick model that turns `draft` into a better
    /// prompt, with a digest of `session_id` (a new chat has none and names `cwd`) ->
    /// [`PromptHelperResult`]. Follow-ups are `send_message` and `abort` on `helper_id`.
    StartPromptHelper {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        draft: String,
        /// The names of the files attached to the draft.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelRef>,
    },
    /// Ends a prompt helper: its spend moves to its parent session and it is deleted -> `{}`.
    ClosePromptHelper {
        helper_id: SessionId,
    },
    /// Archives a session (out of the default lists, kept and searchable) or brings it back, with
    /// all its agents -> `{}`. Refused while the session or one of its agents runs. Optional.
    ArchiveSession {
        session_id: SessionId,
        archived: bool,
    },
}

impl Command {
    /// The wire name of the command (its `type`).
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::ListSessions => "list_sessions",
            Self::CreateSession { .. } => "create_session",
            Self::GetSession { .. } => "get_session",
            Self::DeleteSession { .. } => "delete_session",
            Self::RenameSession { .. } => "rename_session",
            Self::Subscribe { .. } => "subscribe",
            Self::Unsubscribe { .. } => "unsubscribe",
            Self::SendMessage { .. } => "send_message",
            Self::Abort { .. } => "abort",
            Self::RespondPermission { .. } => "respond_permission",
            Self::SetModel { .. } => "set_model",
            Self::SetPermissionMode { .. } => "set_permission_mode",
            Self::ListModels => "list_models",
            Self::RefreshModels => "refresh_models",
            Self::ScrubStore => "scrub_store",
            Self::Shutdown { .. } => "shutdown",
            Self::ListFiles { .. } => "list_files",
            Self::GetConfig => "get_config",
            Self::UpdateConfig { .. } => "update_config",
            Self::SetApiKey { .. } => "set_api_key",
            Self::TestProvider { .. } => "test_provider",
            Self::ListSearchEngines => "list_search_engines",
            Self::SetSearchKey { .. } => "set_search_key",
            Self::TestSearchEngine { .. } => "test_search_engine",
            Self::SearchSessions { .. } => "search_sessions",
            Self::UsageSummary { .. } => "usage_summary",
            Self::ListProviders => "list_providers",
            Self::ListProviderPresets => "list_provider_presets",
            Self::AddProvider { .. } => "add_provider",
            Self::RemoveProvider { .. } => "remove_provider",
            Self::UpdateProvider { .. } => "update_provider",
            Self::GetWorkspaceInfo { .. } => "get_workspace_info",
            Self::ListAllowRules { .. } => "list_allow_rules",
            Self::RemoveAllowRule { .. } => "remove_allow_rule",
            Self::ListJobs { .. } => "list_jobs",
            Self::UpdateQueued { .. } => "update_queued",
            Self::RemoveQueued { .. } => "remove_queued",
            Self::PromoteQueued { .. } => "promote_queued",
            Self::RetryTurn { .. } => "retry_turn",
            Self::KillJob { .. } => "kill_job",
            Self::SetWatch { .. } => "set_watch",
            Self::ClearWatch { .. } => "clear_watch",
            Self::GetWatch { .. } => "get_watch",
            Self::CompactSession { .. } => "compact_session",
            Self::ForkSession { .. } => "fork_session",
            Self::DiscardMessages { .. } => "discard_messages",
            Self::RestoreMessages { .. } => "restore_messages",
            Self::EraseMessages { .. } => "erase_messages",
            Self::StartPromptHelper { .. } => "start_prompt_helper",
            Self::ClosePromptHelper { .. } => "close_prompt_helper",
            Self::ArchiveSession { .. } => "archive_session",
        }
    }
}

/// The error code a daemon answers a command it does not know with. Clients hide the UI that
/// depends on such a command instead of reporting an error.
pub const UNKNOWN_COMMAND: &str = "unknown_command";

/// When a frame failed to parse as a [`ClientFrame`]: the `type` of its command if that type is
/// one this build does not know (so the answer is [`UNKNOWN_COMMAND`], not a malformed frame).
pub fn unknown_command_type(frame: &Value) -> Option<String> {
    let ty = frame.get("cmd")?.get("type")?.as_str()?;
    let probe = serde_json::json!({ "type": ty });
    match serde_json::from_value::<Command>(probe) {
        Err(e) if e.to_string().starts_with("unknown variant") => Some(ty.to_owned()),
        _ => None,
    }
}

// ---- results of the desktop additions ------------------------------------------------------

/// One entry of [`ListFilesResult`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative to the listed directory, `/`-separated.
    pub path: String,
    #[serde(default)]
    pub is_dir: bool,
    /// Bytes (0 for directories).
    #[serde(default)]
    pub size: u64,
}

/// `result` of `list_files`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilesResult {
    #[serde(default)]
    pub files: Vec<FileEntry>,
    /// More entries matched than `limit`, or the directory has more entries than the index holds
    /// (50 000), so a match may be missing.
    #[serde(default)]
    pub truncated: bool,
}

/// `result` of `get_config` and `update_config`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigResult {
    pub config: crate::config::ConfigView,
}

/// `result` of `set_api_key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetApiKeyResult {
    pub provider: String,
    #[serde(default)]
    pub has_api_key: bool,
    #[serde(default)]
    pub api_key_hint: Option<String>,
}

/// `result` of `test_provider`. A failed test is a result with `ok: false`, not an error frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestProviderResult {
    pub ok: bool,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    /// Models the provider listed.
    #[serde(default)]
    pub models: Option<u32>,
    /// What went wrong, without URLs, credentials or header values.
    #[serde(default)]
    pub error: Option<String>,
}

/// One hit of `search_sessions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: SessionId,
    #[serde(default)]
    pub title: String,
    /// Plain text (never HTML).
    #[serde(default)]
    pub snippet: String,
    /// `[start, end)` character offsets of the matches in `snippet`.
    #[serde(default)]
    pub highlights: Vec<[u32; 2]>,
    /// The message the snippet comes from (`None` for a title match).
    #[serde(default)]
    pub message_id: Option<MessageId>,
    #[serde(default)]
    pub updated_at: i64,
}

/// `result` of `search_sessions`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSessionsResult {
    #[serde(default)]
    pub results: Vec<SearchHit>,
}

/// Spend of one provider in a [`UsageSummary`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderUsage {
    pub provider: String,
    pub usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
}

/// Spend of one day in a [`UsageSummary`]: the local calendar day of the daemon's machine (not
/// UTC), so "today" in a client on the same machine matches.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DayUsage {
    /// `YYYY-MM-DD`, local time of the daemon's machine.
    pub day: String,
    pub usd: f64,
}

/// `result` of `usage_summary`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageSummary {
    /// Includes `estimated_usd`.
    pub total_usd: f64,
    pub by_provider: Vec<ProviderUsage>,
    pub by_day: Vec<DayUsage>,
    pub sessions_finished: u64,
    pub sessions_failed: u64,
    /// The part of `total_usd` that comes from estimated usage (`Usage.estimated`: requests that
    /// were stopped, cut off or failed before the provider reported their usage). 0 from older
    /// daemons.
    pub estimated_usd: f64,
}

/// One `web_search` engine as Settings shows it. A key appears only as its hint.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchEngineStatus {
    /// `serper`, `deepseek`, `brave`, `tavily`, `exa`, `searxng`, `github`, `bing`, `duckduckgo`.
    pub id: String,
    pub label: String,
    /// The host queries go to (empty: a SearXNG server not set yet).
    pub host: String,
    /// `api` (searched whenever ready), `named_only` (only when the model names it) or `last_resort`
    /// (only when no API could answer).
    pub role: String,
    /// The user's switch (Settings, `[search] disabled`).
    pub enabled: bool,
    /// `ready`, `off`, `needs_key`, `needs_url`, `resting`, `bad_key` or `out_of_credit`.
    pub state: String,
    /// What went wrong, for `resting`, `bad_key` and `out_of_credit`.
    pub detail: Option<String>,
    /// Ms since the epoch, for `resting`.
    pub resting_until: Option<i64>,
    /// It cannot run without a key.
    pub needs_key: bool,
    /// It can use a key (GitHub's is optional; SearXNG, Bing and DuckDuckGo have none).
    pub takes_key: bool,
    pub has_api_key: bool,
    pub api_key_hint: Option<String>,
    /// The variable its key is stored in.
    pub key_var: Option<String>,
    /// Where to get a key.
    pub key_url: Option<String>,
    /// Dollars per 1,000 searches at the entry price; 0 for free.
    pub price_per_1000: f64,
    /// One line on what it is and its free allowance.
    pub note: String,
}

/// `result` of `list_search_engines`, in priority order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListSearchEnginesResult {
    pub engines: Vec<SearchEngineStatus>,
}

/// `result` of `set_search_key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetSearchKeyResult {
    pub engine: String,
    #[serde(default)]
    pub has_api_key: bool,
    #[serde(default)]
    pub api_key_hint: Option<String>,
}

/// `result` of `test_search_engine`. A failed test is a result with `ok: false`, not an error frame.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TestSearchEngineResult {
    pub ok: bool,
    pub latency_ms: Option<u64>,
    /// Results the test search found.
    pub results: Option<u32>,
    pub error: Option<String>,
}

/// The last failure seen talking to a provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderErrorInfo {
    /// The HTTP status (`"401"`, `"429"`...) or a class: `network`, `timeout`, `config`,
    /// `decode`, `stream`.
    pub code: String,
    /// Without URLs, credentials or header values.
    pub message: String,
    pub at: i64,
}

/// Health of one provider (`list_providers`, `provider_status`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub id: String,
    /// The profile (`deepseek`, `glm`, `openrouter`, `openai_compat`), `custom` for providers
    /// that are not in the configuration.
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub has_api_key: bool,
    /// `None` until a request or `test_provider` has gone through (or failed).
    #[serde(default)]
    pub connected: Option<bool>,
    /// Time to the first response byte of the last successful request.
    #[serde(default)]
    pub latency_ms: Option<u64>,
    /// Until when (ms since the epoch) the provider asked to be left alone (429, `Retry-After`).
    #[serde(default)]
    pub rate_limited_until: Option<i64>,
    #[serde(default)]
    pub last_error: Option<ProviderErrorInfo>,
    /// Models the provider currently lists.
    #[serde(default)]
    pub models: u32,
}

/// `result` of `list_providers`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ListProvidersResult {
    #[serde(default)]
    pub providers: Vec<ProviderStatus>,
}

/// An OpenAI-compatible service codado knows (its address, key variable and request quirks), as
/// `list_provider_presets` describes it to clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderPreset {
    /// Also the suggested provider id.
    pub id: String,
    pub name: String,
    pub base_url: String,
    /// The variable the key conventionally lives in (`OPENAI_API_KEY`); a key already set there
    /// is picked up without pasting it.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Where the user creates a key.
    #[serde(default)]
    pub key_url: Option<String>,
    #[serde(default)]
    pub requires_key: bool,
    /// Runs on the user's own machine or network: no key needed, plain `http://` accepted.
    #[serde(default)]
    pub local: bool,
    /// One line for the picker ("Llama and Qwen models on Groq's fast inference").
    #[serde(default)]
    pub note: String,
}

/// `result` of `list_provider_presets`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ListProviderPresetsResult {
    #[serde(default)]
    pub presets: Vec<ProviderPreset>,
}

/// `result` of `add_provider`: whether it was saved, and the connection test (a failed test with
/// `force: false` saves nothing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddProviderResult {
    pub provider: String,
    pub added: bool,
    pub test: TestProviderResult,
}

/// What `update_provider` changes in a provider entry; a field left out (or null) stays as it is.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEdit {
    /// The new address, with the same rules as `add_provider`'s `base_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Extra request headers as a merge-patch: a value sets the header, null removes it, a header
    /// left out keeps its value (which clients never see). On a different origin only the values
    /// given here are kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, Option<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_filter: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curate_models: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discover_models: Option<bool>,
}

// Header values often are credentials: a logged command shows their names only.
impl std::fmt::Debug for ProviderEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let header_names: Option<Vec<&str>> = self.headers.as_ref().map(|h| h.keys().map(String::as_str).collect());
        f.debug_struct("ProviderEdit")
            .field("base_url", &self.base_url)
            .field("header_names", &header_names)
            .field("model_filter", &self.model_filter)
            .field("curate_models", &self.curate_models)
            .field("discover_models", &self.discover_models)
            .finish()
    }
}

/// `result` of `update_provider`: whether it was saved, and the connection test (null when the
/// edit changes nothing the connection depends on; a failed test with `force: false` saves
/// nothing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateProviderResult {
    pub provider: String,
    pub updated: bool,
    #[serde(default)]
    pub test: Option<TestProviderResult>,
    /// The provider moved to a different origin without a new key, so the key it had stayed
    /// behind: it reads a new variable from now on.
    #[serde(default)]
    pub key_cleared: bool,
}

/// `result` of `get_workspace_info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub cwd: String,
    #[serde(default)]
    pub is_git: bool,
    #[serde(default)]
    pub branch: Option<String>,
    /// Files with uncommitted changes; 0 when not inspected (see `dirty_known`).
    #[serde(default)]
    pub dirty_count: u32,
    /// Commits on the branch that its upstream does not have (0 without an upstream).
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    /// Host name of the upstream's remote (or `origin`), never a user name or token.
    #[serde(default)]
    pub remote_host: Option<String>,
    /// Whether `dirty_count` was counted: `git status` runs programs a repository can name (content
    /// filters), so it only runs in folders listed under `[git] trusted_dirs`.
    #[serde(default)]
    pub dirty_known: bool,
    /// The upstream branch (`origin/main`), when there is one.
    #[serde(default)]
    pub upstream: Option<String>,
}

/// One remembered "allow always" rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowRule {
    /// Stable for the rule's content (`rule_…`).
    pub id: String,
    pub tool: String,
    pub pattern: String,
    /// When it was remembered (0 for rules stored by older daemons).
    #[serde(default)]
    pub created_at: i64,
}

/// `result` of `list_allow_rules`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListAllowRulesResult {
    #[serde(default)]
    pub rules: Vec<AllowRule>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    #[default]
    Running,
    Exited,
    #[serde(other)]
    Unknown,
}

/// A background shell job (`list_jobs`, `job_started`, `job_exited`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub job_id: JobId,
    pub session_id: SessionId,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default)]
    pub status: JobStatus,
    /// `None` while running, and when the job was killed or ended by a signal.
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub ended_at: Option<i64>,
}

/// `result` of `list_jobs`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListJobsResult {
    #[serde(default)]
    pub jobs: Vec<Job>,
}

/// `result` of `kill_job`: the job after the kill. `status` is `exited` once the process tree
/// was reaped (within 5 s; a job that had already ended is returned as it is), else still
/// `running`, and its `job_exited` follows when it does exit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillJobResult {
    pub job: Job,
}

/// `result` of `abort`: the queued messages it took out of the session (they are not run).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AbortResult {
    #[serde(default)]
    pub returned_queue: Vec<QueuedMessage>,
}

// ---- watchguard -----------------------------------------------------------------------------

/// When the watchguard checks a watched session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchTrigger {
    /// After every turn of the session ends (a turn the user stopped is left alone).
    #[default]
    TurnEnd,
    /// Every `interval_minutes` while the session is idle.
    Interval,
    #[serde(other)]
    Unknown,
}

/// The settings of one watch. Every field has a default, so a client may send only what it sets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchSettings {
    /// False keeps the objective and the counters but checks nothing (state `off`).
    pub enabled: bool,
    pub trigger: WatchTrigger,
    /// Minutes between checks of an idle session (`trigger: interval`), 1 to 1440.
    pub interval_minutes: u32,
    /// Nudges the watchguard may send before it stops and asks for the user (0 to 100; 0 only
    /// reports).
    pub max_nudges: u32,
    /// The model that judges. `None`: `deepseek/deepseek-flash` when a `deepseek` provider is
    /// configured, else the session's own model.
    pub model: Option<ModelRef>,
    /// The most this watch's checks may cost, in USD (0 to 100). Checks stop when it is spent.
    pub budget_usd: f64,
}

pub const DEFAULT_WATCH_INTERVAL_MINUTES: u32 = 10;
pub const DEFAULT_WATCH_MAX_NUDGES: u32 = 5;
pub const DEFAULT_WATCH_BUDGET_USD: f64 = 0.25;

impl Default for WatchSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: WatchTrigger::TurnEnd,
            interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
            max_nudges: DEFAULT_WATCH_MAX_NUDGES,
            model: None,
            budget_usd: DEFAULT_WATCH_BUDGET_USD,
        }
    }
}

/// Where a watch stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchState {
    /// Active; the last check found the session on track (or none ran yet).
    #[default]
    Watching,
    /// Active; the last check sent a nudge.
    Nudged,
    /// The objective is met. No more checks or nudges.
    Done,
    /// The session needs the user (a question, a decision, an error the agent cannot fix). No
    /// more checks or nudges until the watch is set again.
    NeedsUser,
    /// A limit stopped the watch (`stop_reason`: `nudge_cap` or `budget`).
    Stopped,
    /// `settings.enabled` is false.
    Off,
    #[serde(other)]
    Unknown,
}

impl WatchState {
    /// Checks still run in this state.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Watching | Self::Nudged)
    }
}

/// What one check decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchVerdict {
    OnTrack,
    /// Stopped or idle before the objective is met.
    Stuck,
    /// Working on something other than the objective.
    Drifting,
    Done,
    NeedsUser,
    #[serde(other)]
    Unknown,
}

/// The last check of a watch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WatchCheck {
    pub verdict: WatchVerdict,
    /// One sentence from the judging model (plain text, at most 300 characters).
    #[serde(default)]
    pub reason: String,
    /// When the check finished (ms since the epoch).
    #[serde(default)]
    pub at: i64,
    /// The check sent a nudge.
    #[serde(default)]
    pub nudged: bool,
}

/// A session's watch, as stored in `Session.meta.watchguard` and sent in `watch_status`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchStatus {
    /// Changes when the objective changes (a new watch).
    pub id: String,
    pub objective: String,
    pub settings: WatchSettings,
    pub state: WatchState,
    /// Why a limit stopped the watch: `nudge_cap` or `budget`.
    pub stop_reason: Option<String>,
    pub last_verdict: Option<WatchCheck>,
    pub nudges_used: u32,
    /// What this watch's checks cost so far (USD; not part of the session's own usage).
    pub cost_usd: f64,
    pub checks: u32,
    /// The last check that could not be made (provider error, unreadable answer).
    pub last_error: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
}

/// The key of `Session.meta` that holds a session's watch.
pub const WATCH_META_KEY: &str = "watchguard";

impl WatchStatus {
    /// The watch stored in a session's meta, if any (a value this build cannot read is none).
    pub fn from_meta(meta: &Value) -> Option<Self> {
        meta.get(WATCH_META_KEY).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Writes `watch` into a session's meta (`None` removes it), as the daemon stores it.
    pub fn store_in(meta: &mut Value, watch: Option<&WatchStatus>) {
        if !meta.is_object() {
            *meta = Value::Object(serde_json::Map::new());
        }
        if let Value::Object(map) = meta {
            match watch.and_then(|w| serde_json::to_value(w).ok()) {
                Some(v) => {
                    map.insert(WATCH_META_KEY.to_owned(), v);
                }
                None => {
                    map.remove(WATCH_META_KEY);
                }
            }
        }
    }
}

/// `result` of `set_watch` and `get_watch`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WatchResult {
    #[serde(default)]
    pub watch: Option<WatchStatus>,
}

// ---- compaction -----------------------------------------------------------------------------

/// The key of `Session.meta` that holds a session's compaction checkpoint.
pub const COMPACTION_META_KEY: &str = "compaction";

/// A session's compaction checkpoint, stored in `Session.meta.compaction`.
///
/// Full message history stays intact in the store so clients keep complete scrollback in the
/// transcript, while requests to the model replace messages with `seq < first_kept_seq` by
/// `checkpoint` followed by the verbatim kept tail (`seq >= first_kept_seq`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionState {
    /// `Message.seq` of the first message kept verbatim after the checkpoint.
    /// Every message with `seq < first_kept_seq` is summarized by `checkpoint`.
    pub first_kept_seq: u64,
    /// Structured handoff summary of all turns before `first_kept_seq`. Empty in what the daemon
    /// stores and sends since `checkpoint_blob` exists: the text lives in that blob, so it is not
    /// broadcast with every `session_upserted` (and older clients read an empty string).
    pub checkpoint: String,
    /// sha256 of the blob holding the checkpoint text (removed with the session).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_blob: Option<String>,
    /// Number of times this session has been compacted.
    pub count: u32,
    /// When the latest compaction finished (ms since the epoch).
    pub compacted_at: i64,
    /// Estimated context tokens before the latest compaction.
    pub tokens_before: u64,
    /// Estimated context tokens right after the latest compaction.
    pub tokens_after: u64,
    /// Optional user focus instruction used for the latest compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
}

impl CompactionState {
    /// The compaction state stored in a session's meta, if any.
    pub fn from_meta(meta: &Value) -> Option<Self> {
        meta.get(COMPACTION_META_KEY)
            .and_then(|v| serde_json::from_value::<Self>(v.clone()).ok())
            .filter(|c| (!c.checkpoint.trim().is_empty() || c.checkpoint_blob.is_some()) && c.first_kept_seq > 0)
    }

    /// Writes `compaction` into a session's meta (`None` removes it).
    pub fn store_in(meta: &mut Value, compaction: Option<&CompactionState>) {
        if !meta.is_object() {
            *meta = Value::Object(serde_json::Map::new());
        }
        if let Value::Object(map) = meta {
            match compaction.and_then(|c| serde_json::to_value(c).ok()) {
                Some(v) => {
                    map.insert(COMPACTION_META_KEY.to_owned(), v);
                }
                None => {
                    map.remove(COMPACTION_META_KEY);
                }
            }
        }
    }
}

// ---- agents ---------------------------------------------------------------------------------

/// The key of `Session.meta` that makes a session an agent of its `parent_id` (daemon-owned: only
/// the daemon writes it, `set_meta` keeps it). A session with a `parent_id` but no `meta.agent`
/// is a fork a client made, not an agent.
pub const AGENT_META_KEY: &str = "agent";

/// What an agent may do: `explore` has read-only tools only, `general` every tool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Explore,
    #[default]
    General,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Explore => "explore",
            Self::General => "general",
        }
    }
}

/// Who started an agent: a session's model (the `task` tool) or a client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSpawner {
    #[default]
    Model,
    User,
}

/// An agent session's `Session.meta.agent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentMeta {
    pub kind: AgentKind,
    pub description: String,
    pub spawned_by: AgentSpawner,
    /// The parent's `task` call that started it (`None` when a client did).
    pub parent_call_id: Option<String>,
    /// 1 for an agent of a top-level session, one more per level below.
    pub depth: u32,
    /// The last message seq whose outcome reached the parent (`None`: nothing reported yet). The
    /// agent's report is due when its turn has ended and its last message is newer than this.
    pub reported_seq: Option<u64>,
}

impl AgentMeta {
    /// The agent state stored in a session's meta, if it is an agent.
    pub fn from_meta(meta: &Value) -> Option<Self> {
        meta.get(AGENT_META_KEY).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Writes `agent` into a session's meta.
    pub fn store_in(&self, meta: &mut Value) {
        if !meta.is_object() {
            *meta = Value::Object(serde_json::Map::new());
        }
        if let (Value::Object(map), Ok(v)) = (meta, serde_json::to_value(self)) {
            map.insert(AGENT_META_KEY.to_owned(), v);
        }
    }
}

/// The key of `Session.meta` holding a fork's [`ForkMeta`].
pub const FORK_META_KEY: &str = "fork";
/// The key of `Session.meta` marking a prompt helper ([`PromptHelperMeta`]).
pub const PROMPT_HELPER_META_KEY: &str = "prompt_helper";

/// Where a fork starts, relative to the chosen message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkPosition {
    /// The context before the message; the message itself comes back as the fork's draft.
    #[default]
    Before,
    /// The context up to and including the message.
    After,
}

/// What `discard_messages` removes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardScope {
    /// The whole turn the message belongs to; a steering message goes alone.
    #[default]
    Turn,
    /// The message and everything after it (a rewind).
    FromHere,
    /// The model's part of the message's turn: its text, tool calls and their results. The user's
    /// messages of that turn stay.
    Answer,
}

/// A fork's `Session.meta.fork`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkMeta {
    pub from_session: SessionId,
    pub from_message: MessageId,
    /// The chosen message's `seq` in the source.
    pub from_seq: u64,
    #[serde(default)]
    pub position: ForkPosition,
    pub forked_at: i64,
    /// Files the source changed after the fork point (capped); they stay as they are on disk.
    #[serde(default)]
    pub changed_files: Vec<String>,
}

impl ForkMeta {
    /// The fork state stored in a session's meta, if it is a fork.
    pub fn from_meta(meta: &Value) -> Option<Self> {
        meta.get(FORK_META_KEY).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Writes `fork` into a session's meta.
    pub fn store_in(&self, meta: &mut Value) {
        if !meta.is_object() {
            *meta = Value::Object(serde_json::Map::new());
        }
        if let (Value::Object(map), Ok(v)) = (meta, serde_json::to_value(self)) {
            map.insert(FORK_META_KEY.to_owned(), v);
        }
    }
}

/// A prompt helper's `Session.meta.prompt_helper`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptHelperMeta {
    /// The session whose composer started it (`None`: a new chat).
    pub of: Option<SessionId>,
}

impl PromptHelperMeta {
    pub fn from_meta(meta: &Value) -> Option<Self> {
        meta.get(PROMPT_HELPER_META_KEY).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn store_in(&self, meta: &mut Value) {
        if !meta.is_object() {
            *meta = Value::Object(serde_json::Map::new());
        }
        if let (Value::Object(map), Ok(v)) = (meta, serde_json::to_value(self)) {
            map.insert(PROMPT_HELPER_META_KEY.to_owned(), v);
        }
    }
}

/// A message handed back to the user's composer: what they sent at that point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MessageDraft {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentMeta>,
}

/// `result` of `fork_session`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForkSessionResult {
    pub session: Session,
    /// With `position: before` on a user message: that message, for the fork's composer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<MessageDraft>,
    /// Files the source changed after the fork point.
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub copied_messages: u64,
}

/// `result` of `discard_messages`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiscardMessagesResult {
    pub message_ids: Vec<MessageId>,
    pub removed_at: i64,
    /// Files the removed messages changed; they stay as they are on disk.
    #[serde(default)]
    pub changed_files: Vec<String>,
    /// The compaction summary was dropped; the next send summarizes again from the raw messages.
    #[serde(default)]
    pub summary_reset: bool,
    /// The first removed user message, for the composer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<MessageDraft>,
    /// Estimated context after the removal.
    #[serde(default)]
    pub context_tokens: u64,
}

/// `result` of `restore_messages`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RestoreMessagesResult {
    pub message_ids: Vec<MessageId>,
    #[serde(default)]
    pub summary_reset: bool,
    #[serde(default)]
    pub context_tokens: u64,
}

/// `result` of `erase_messages`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EraseMessagesResult {
    pub message_ids: Vec<MessageId>,
}

/// `result` of `start_prompt_helper`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptHelperResult {
    pub helper_id: SessionId,
    pub model: ModelRef,
    /// The helper's session, so a client can load it at once: `session_upserted` may arrive after
    /// this answer.
    pub session: Session,
}

/// `result` of `compact_session`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompactSessionResult {
    pub session: Session,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextBreakdown>,
    #[serde(default)]
    pub tokens_before: u64,
    #[serde(default)]
    pub tokens_after: u64,
    #[serde(default)]
    pub messages_compacted: usize,
}

/// What a running session is doing (`session_activity`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// Reasoning is streaming.
    Thinking,
    /// Answer text is streaming.
    Text,
    /// A tool runs (or the model is writing a tool call's arguments).
    Tool,
    /// Waiting for the model's first token, or for an answer to a permission request.
    #[default]
    Waiting,
    /// The turn ended.
    Idle,
    #[serde(other)]
    Unknown,
}

/// Estimated split of the live context (`usage_updated.context`); the parts add up to
/// `UsageTotals.last_context_tokens`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextBreakdown {
    /// The system prompt.
    pub system: u64,
    /// Tool definitions.
    pub tools: u64,
    /// Messages, tool calls and results.
    pub conversation: u64,
    /// Reasoning sent back to the provider.
    pub reasoning: u64,
}

impl ContextBreakdown {
    /// Total estimated context tokens across all components.
    pub fn total(&self) -> u64 {
        self.system
            .saturating_add(self.tools)
            .saturating_add(self.conversation)
            .saturating_add(self.reasoning)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
}

impl ErrorInfo {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ServerFrame {
    Response {
        id: u64,
        ok: bool,
        #[serde(default)]
        result: Value,
        #[serde(default)]
        error: Option<ErrorInfo>,
    },
    Event {
        event: Event,
    },
}

/// `result` of `hello`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol_version: u32,
    pub daemon_version: String,
    pub pid: u32,
    /// Optional behaviours this daemon has that a client cannot probe with a command (see
    /// [`FEATURES`]); empty from older daemons.
    #[serde(default)]
    pub features: Vec<String>,
    /// Which build of codado this daemon runs (absent from older daemons, and from in-process
    /// daemons that were not given one). The desktop app compares it with the CLI it ships to
    /// upgrade an older daemon it finds running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildInfo>,
    /// The executable this daemon runs from (on Windows its private copy under `<data_dir>/bin`),
    /// so a client can restart it on the same build with `<exe> upgrade`. Absent from older
    /// daemons and from in-process daemons that were not given one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
}

/// The source a codado binary was built from (`codado version --json`, `HelloResult.build`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    /// Git commit (short hash), or "unknown" for a build outside a git checkout.
    pub commit: String,
    /// Commit time in Unix seconds (0 when unknown): orders builds of different commits.
    pub commit_time: i64,
    /// Built with uncommitted changes.
    #[serde(default)]
    pub dirty: bool,
}

/// `HelloResult.features` of this daemon: `client_msg_id` = `send_message` deduplicates by
/// `client_msg_id`, and queued and user messages carry it; `abort_keep_agents` = `abort` honours
/// `keep_agents`.
pub const FEATURES: &[&str] = &["client_msg_id", "abort_keep_agents"];

/// `result` of `get_session`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub session: Session,
    pub messages: Vec<Message>,
    /// Permission requests still waiting for an answer.
    #[serde(default)]
    pub pending_permissions: Vec<PermissionRequest>,
    /// The last `usage_updated.context` of this session, so a client that opens it sees the
    /// breakdown before the next request. Kept in memory only: `None` until the session's
    /// first request since the daemon started (and from older daemons). Omitted when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextBreakdown>,
}

/// `result` of `send_message`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SendResult {
    pub message_id: MessageId,
    /// True when the message waits in the session queue instead of starting now.
    pub queued: bool,
    /// True when the session already had this send's `client_msg_id`: nothing was added, and
    /// `message_id` / `queued` describe the earlier message. Serialized only when true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub duplicate: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "text", rename_all = "snake_case")]
pub enum Delta {
    Text(String),
    Reasoning(String),
    ToolInput(String),
    ToolOutput(String),
    #[serde(other)]
    Unknown,
}

impl Delta {
    pub fn len(&self) -> usize {
        match self {
            Self::Text(s) | Self::Reasoning(s) | Self::ToolInput(s) | Self::ToolOutput(s) => s.len(),
            Self::Unknown => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends `other` when both are the same kind. Returns false (and leaves self as-is) otherwise.
    pub fn try_merge(&mut self, other: &Delta) -> bool {
        match (self, other) {
            (Self::Text(a), Self::Text(b))
            | (Self::Reasoning(a), Self::Reasoning(b))
            | (Self::ToolInput(a), Self::ToolInput(b))
            | (Self::ToolOutput(a), Self::ToolOutput(b)) => {
                a.push_str(b);
                true
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    SessionUpserted {
        session: Session,
    },
    SessionDeleted {
        session_id: SessionId,
    },
    SessionStatus {
        session_id: SessionId,
        status: SessionStatus,
    },
    MessageStarted {
        session_id: SessionId,
        message: Message,
    },
    PartStarted {
        session_id: SessionId,
        message_id: MessageId,
        index: u32,
        part: Part,
    },
    PartDelta {
        session_id: SessionId,
        message_id: MessageId,
        index: u32,
        delta: Delta,
    },
    PartUpdated {
        session_id: SessionId,
        message_id: MessageId,
        index: u32,
        part: Part,
    },
    MessageFinished {
        session_id: SessionId,
        message_id: MessageId,
        #[serde(default)]
        usage: Option<Usage>,
        #[serde(default)]
        finish: Option<FinishReason>,
        #[serde(default)]
        error: Option<String>,
        /// When the response ended (ms since the epoch) = the message's `finished_at`. `None`
        /// from older daemons.
        #[serde(default)]
        finished_at: Option<i64>,
    },
    /// These messages became [`Message::discarded`]: kept for display, never sent to the model
    /// again. `retry_turn`'s failed or aborted answers have no `removed_at`; what the user removed
    /// with `discard_messages` does. Part of the snapshot.
    MessagesDiscarded {
        session_id: SessionId,
        message_ids: Vec<MessageId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        removed_at: Option<i64>,
    },
    /// `restore_messages` put these messages back into the context. Part of the snapshot.
    MessagesRestored {
        session_id: SessionId,
        message_ids: Vec<MessageId>,
    },
    /// `erase_messages` erased these messages: they have no parts any more. Part of the snapshot.
    MessagesErased {
        session_id: SessionId,
        message_ids: Vec<MessageId>,
    },
    PermissionRequested {
        session_id: SessionId,
        request: PermissionRequest,
    },
    PermissionResolved {
        session_id: SessionId,
        request_id: RequestId,
        decision: PermissionDecision,
    },
    UsageUpdated {
        session_id: SessionId,
        totals: UsageTotals,
        /// Estimated split of the live context (`None` when the daemon did not estimate it).
        #[serde(default)]
        context: Option<ContextBreakdown>,
    },
    Notice {
        #[serde(default)]
        session_id: Option<SessionId>,
        level: NoticeLevel,
        message: String,
    },
    /// The model catalog changed (discovery finished); clients re-run `list_models`.
    ModelsUpdated {
        count: u32,
    },

    // ---- desktop additions (docs/desktop/PROTOCOL_ADDITIONS.md) ------------------------------
    /// What a running session is doing: at most once per second per running session, plus one
    /// `idle` when its turn ends. Sent for every session (session-level), so a client can show
    /// live activity and detect stalls without subscribing.
    SessionActivity {
        session_id: SessionId,
        kind: ActivityKind,
        /// The tool running (or awaiting permission, or whose call is being written).
        #[serde(default)]
        tool: Option<String>,
        /// The tool call's title (a path, a command) or the permission request's title.
        #[serde(default)]
        title: Option<String>,
        /// Streamed tokens per second over the last second (estimated from characters), while
        /// reasoning or text streams.
        #[serde(default)]
        tokens_per_sec: Option<f64>,
        /// Model requests in the current turn.
        #[serde(default)]
        step: u32,
        #[serde(default)]
        turn_started_at: Option<i64>,
        /// When the last token arrived (ms since the epoch).
        #[serde(default)]
        last_token_at: Option<i64>,
    },
    /// A provider's health changed (connectivity, latency, rate limit, last error, key, models).
    ProviderStatus {
        status: ProviderStatus,
    },
    JobStarted {
        job: Job,
    },
    JobExited {
        job: Job,
    },
    /// The configuration changed (`update_config`, `set_api_key`).
    ConfigUpdated {
        config: Box<crate::config::ConfigView>,
    },
    /// A session's watch changed (`watch: null`: it was cleared). Sent to every client. `notify`
    /// is true once, when a check ended the watch (done, needs the user, or a limit): the moment
    /// a client raises a notification.
    WatchStatus {
        session_id: SessionId,
        #[serde(default)]
        watch: Option<WatchStatus>,
        #[serde(default)]
        notify: bool,
    },
    #[serde(other)]
    Unknown,
}

impl Event {
    pub fn session_id(&self) -> Option<&SessionId> {
        match self {
            Self::SessionUpserted { session } => Some(&session.id),
            Self::SessionDeleted { session_id }
            | Self::SessionStatus { session_id, .. }
            | Self::MessageStarted { session_id, .. }
            | Self::PartStarted { session_id, .. }
            | Self::PartDelta { session_id, .. }
            | Self::PartUpdated { session_id, .. }
            | Self::MessageFinished { session_id, .. }
            | Self::MessagesDiscarded { session_id, .. }
            | Self::MessagesRestored { session_id, .. }
            | Self::MessagesErased { session_id, .. }
            | Self::PermissionRequested { session_id, .. }
            | Self::PermissionResolved { session_id, .. }
            | Self::UsageUpdated { session_id, .. }
            | Self::SessionActivity { session_id, .. }
            | Self::WatchStatus { session_id, .. } => Some(session_id),
            Self::JobStarted { job } | Self::JobExited { job } => Some(&job.session_id),
            Self::Notice { session_id, .. } => session_id.as_ref(),
            Self::ModelsUpdated { .. } | Self::ProviderStatus { .. } | Self::ConfigUpdated { .. } | Self::Unknown => None,
        }
    }

    /// Session-level events go to every client; the rest only to subscribers.
    pub fn is_session_level(&self) -> bool {
        matches!(
            self,
            Self::SessionUpserted { .. }
                | Self::SessionDeleted { .. }
                | Self::SessionStatus { .. }
                | Self::UsageUpdated { .. }
                | Self::PermissionRequested { .. }
                | Self::PermissionResolved { .. }
                | Self::ModelsUpdated { .. }
                | Self::SessionActivity { .. }
                | Self::ProviderStatus { .. }
                | Self::JobStarted { .. }
                | Self::JobExited { .. }
                | Self::ConfigUpdated { .. }
                | Self::WatchStatus { .. }
        ) || matches!(self, Self::Notice { session_id: None, .. })
    }

    /// Whether a [`SessionSnapshot`] taken after this event reflects it. Live activity, provider
    /// health, background jobs, configuration and watch status (emitted by the watchguard, not in
    /// step with the session's own events) are not part of a snapshot: a client must never drop
    /// one of them as "already in the snapshot".
    pub fn in_snapshot(&self) -> bool {
        !matches!(
            self,
            Self::SessionActivity { .. }
                | Self::WatchStatus { .. }
                | Self::ProviderStatus { .. }
                | Self::JobStarted { .. }
                | Self::JobExited { .. }
                | Self::ConfigUpdated { .. }
                | Self::ModelsUpdated { .. }
                | Self::Unknown
        )
    }

    /// The wire name of the event (its `type`).
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::SessionUpserted { .. } => "session_upserted",
            Self::SessionDeleted { .. } => "session_deleted",
            Self::SessionStatus { .. } => "session_status",
            Self::MessageStarted { .. } => "message_started",
            Self::PartStarted { .. } => "part_started",
            Self::PartDelta { .. } => "part_delta",
            Self::PartUpdated { .. } => "part_updated",
            Self::MessageFinished { .. } => "message_finished",
            Self::MessagesDiscarded { .. } => "messages_discarded",
            Self::MessagesRestored { .. } => "messages_restored",
            Self::MessagesErased { .. } => "messages_erased",
            Self::PermissionRequested { .. } => "permission_requested",
            Self::PermissionResolved { .. } => "permission_resolved",
            Self::UsageUpdated { .. } => "usage_updated",
            Self::Notice { .. } => "notice",
            Self::ModelsUpdated { .. } => "models_updated",
            Self::SessionActivity { .. } => "session_activity",
            Self::ProviderStatus { .. } => "provider_status",
            Self::JobStarted { .. } => "job_started",
            Self::JobExited { .. } => "job_exited",
            Self::ConfigUpdated { .. } => "config_updated",
            Self::WatchStatus { .. } => "watch_status",
            Self::Unknown => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_meta_has_the_documented_shape() {
        // docs/SUBAGENTS_PLAN.md: clients parse exactly this.
        let wire = serde_json::json!({
            "kind": "explore",
            "description": "Find where retries are configured",
            "spawned_by": "model",
            "parent_call_id": "call_1",
            "depth": 1,
            "reported_seq": null,
        });
        let meta = serde_json::json!({ "agent": wire.clone(), "other": 1 });
        let a = AgentMeta::from_meta(&meta).expect("an agent");
        assert_eq!((a.kind, a.spawned_by, a.depth, a.reported_seq), (AgentKind::Explore, AgentSpawner::Model, 1, None));
        assert_eq!(serde_json::to_value(&a).unwrap(), wire, "round trip is exact");
        let mut stored = serde_json::json!({ "other": 1 });
        AgentMeta { reported_seq: Some(7), ..a }.store_in(&mut stored);
        assert_eq!(stored["agent"]["reported_seq"], 7);
        assert_eq!(stored["other"], 1);
        assert!(AgentMeta::from_meta(&serde_json::json!({})).is_none(), "not an agent");
    }

    #[test]
    fn command_wire_shape() {
        let f: ClientFrame = serde_json::from_str(
            r#"{"id":7,"cmd":{"type":"send_message","session_id":"ses_1","text":"hi"}}"#,
        )
        .unwrap();
        match f.cmd {
            Command::SendMessage { delivery, attachments, origin, .. } => {
                assert_eq!(delivery, Delivery::Queue);
                assert!(attachments.is_empty());
                assert!(origin.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn hello_token_is_optional_on_the_wire_and_never_printed() {
        // Older clients send no token; the field defaults to None.
        let f: ClientFrame =
            serde_json::from_str(r#"{"id":1,"cmd":{"type":"hello","protocol_version":1,"client":"c"}}"#).unwrap();
        assert!(matches!(f.cmd, Command::Hello { token: None, .. }));
        // None is not serialized, so an old daemon sees the frame it always saw.
        let plain = serde_json::to_value(&f).unwrap();
        assert!(plain["cmd"].get("token").is_none(), "{plain}");
        // With a token it is a plain string on the wire ...
        let with: ClientFrame = serde_json::from_str(
            r#"{"id":2,"cmd":{"type":"hello","protocol_version":1,"client":"c","token":"s3cr3t-token"}}"#,
        )
        .unwrap();
        assert_eq!(serde_json::to_value(&with).unwrap()["cmd"]["token"], "s3cr3t-token");
        let Command::Hello { token: Some(token), .. } = &with.cmd else { panic!("{with:?}") };
        assert_eq!(token.as_str(), "s3cr3t-token");
        // ... but a logged frame never contains it.
        let printed = format!("{with:?} {token:?}");
        assert!(!printed.contains("s3cr3t-token"), "{printed}");
    }

    #[test]
    fn daemon_info_debug_redacts_the_token() {
        let info = DaemonInfo {
            pid: 7,
            port: 9,
            token: "very-secret-token".into(),
            version: "0.1.0".into(),
            protocol_version: PROTOCOL_VERSION,
            started_at: 5,
        };
        let printed = format!("{info:?}");
        assert!(!printed.contains("very-secret-token"), "{printed}");
        assert!(printed.contains("pid: 7") && printed.contains("port: 9"), "{printed}");
        // Redaction affects Debug only: daemon.json still carries the token.
        assert!(serde_json::to_string(&info).unwrap().contains("very-secret-token"));
    }

    #[test]
    fn delta_wire_shape_and_merge() {
        let mut d = Delta::Reasoning("ab".into());
        assert_eq!(serde_json::to_string(&d).unwrap(), r#"{"kind":"reasoning","text":"ab"}"#);
        assert!(d.try_merge(&Delta::Reasoning("c".into())));
        assert!(!d.try_merge(&Delta::Text("x".into())));
        assert_eq!(d, Delta::Reasoning("abc".into()));
    }

    #[test]
    fn unknown_event_is_tolerated() {
        let f: ServerFrame =
            serde_json::from_str(r#"{"type":"event","event":{"type":"from_the_future","x":1}}"#).unwrap();
        assert_eq!(f, ServerFrame::Event { event: Event::Unknown });
    }

    fn cmd(v: Value) -> Command {
        serde_json::from_value::<ClientFrame>(serde_json::json!({ "id": 1, "cmd": v })).unwrap().cmd
    }

    #[test]
    fn addition_commands_parse_exactly_as_documented() {
        use serde_json::json;
        // The JSON of docs/desktop/PROTOCOL_ADDITIONS.md, verbatim.
        let c = cmd(json!({ "type": "list_files", "session_id": "ses_1", "query": "src/ma", "limit": 50 }));
        assert_eq!(
            c,
            Command::ListFiles { session_id: Some("ses_1".into()), cwd: None, query: "src/ma".into(), limit: Some(50) }
        );
        let c = cmd(json!({ "type": "list_files", "cwd": "C:\\path", "query": "" }));
        assert!(matches!(c, Command::ListFiles { session_id: None, cwd: Some(ref p), limit: None, .. } if p == "C:\\path"));
        assert_eq!(cmd(json!({ "type": "get_config" })), Command::GetConfig);
        let c = cmd(json!({ "type": "update_config", "patch": { "default_model": "openrouter/z-ai/glm-5.3", "ui": { "theme": "dark" } } }));
        assert!(matches!(c, Command::UpdateConfig { ref patch } if patch["ui"]["theme"] == "dark"));
        let c = cmd(json!({ "type": "set_api_key", "provider": "openrouter", "key": "sk-or-abcdefgh" }));
        let Command::SetApiKey { provider, key: Some(key) } = &c else { panic!("{c:?}") };
        assert_eq!((provider.as_str(), key.as_str()), ("openrouter", "sk-or-abcdefgh"));
        assert!(!format!("{c:?}").contains("sk-or-abcdefgh"), "a logged command never shows the key");
        assert_eq!(
            cmd(json!({ "type": "set_api_key", "provider": "openrouter", "key": null })),
            Command::SetApiKey { provider: "openrouter".into(), key: None }
        );
        assert_eq!(cmd(json!({ "type": "test_provider", "provider": "deepseek" })), Command::TestProvider { provider: "deepseek".into() });
        assert_eq!(
            cmd(json!({ "type": "search_sessions", "query": "parser bug", "limit": 30 })),
            Command::SearchSessions { query: "parser bug".into(), limit: Some(30) }
        );
        assert_eq!(cmd(json!({ "type": "usage_summary", "since": 1792300000000_i64 })), Command::UsageSummary { since: 1_792_300_000_000 });
        assert_eq!(cmd(json!({ "type": "list_providers" })), Command::ListProviders);
        assert_eq!(cmd(json!({ "type": "list_provider_presets" })), Command::ListProviderPresets);
        let add = cmd(json!({ "type": "add_provider", "id": "groq", "preset": "groq", "api_key": "gsk-not-a-real-key" }));
        let Command::AddProvider { id, preset, base_url, api_key: Some(key), force } = &add else { panic!("{add:?}") };
        assert_eq!((id.as_str(), preset.as_deref(), base_url.as_deref(), key.as_str(), *force), ("groq", Some("groq"), None, "gsk-not-a-real-key", false));
        assert!(!format!("{add:?}").contains("gsk-not-a-real-key"), "a logged command never shows the key");
        assert_eq!(cmd(json!({ "type": "remove_provider", "id": "groq" })), Command::RemoveProvider { id: "groq".into() });
        let edit = cmd(json!({ "type": "update_provider", "id": "box", "base_url": "https://llm.example/v1",
            "headers": { "X-Api-Token": "hdr-not-a-real-value", "X-Old": null }, "api_key": "sk-not-a-real-key-41d0" }));
        let Command::UpdateProvider { id, edit: e, api_key: Some(key), force: false } = &edit else { panic!("{edit:?}") };
        assert_eq!((id.as_str(), e.base_url.as_deref(), key.as_str()), ("box", Some("https://llm.example/v1"), "sk-not-a-real-key-41d0"));
        assert_eq!(e.headers.as_ref().map(|h| h.get("X-Old").cloned()), Some(Some(None)), "null removes a header");
        assert_eq!((&e.model_filter, e.curate_models, e.discover_models), (&None, None, None), "left out: unchanged");
        let logged = format!("{edit:?}");
        assert!(!logged.contains("sk-not-a-real-key") && !logged.contains("hdr-not-a-real-value") && logged.contains("X-Api-Token"), "{logged}");
        // Fields left out are not sent either.
        let wire = serde_json::to_value(Command::UpdateProvider { id: "box".into(), edit: ProviderEdit { curate_models: Some(false), ..ProviderEdit::default() }, api_key: None, force: false }).unwrap();
        assert_eq!(wire, json!({ "type": "update_provider", "id": "box", "curate_models": false, "api_key": null, "force": false }));
        assert_eq!(cmd(json!({ "type": "get_workspace_info", "cwd": "C:\\x" })), Command::GetWorkspaceInfo { cwd: "C:\\x".into() });
        assert_eq!(cmd(json!({ "type": "list_allow_rules", "session_id": "ses_1" })), Command::ListAllowRules { session_id: "ses_1".into() });
        assert_eq!(
            cmd(json!({ "type": "remove_allow_rule", "session_id": "ses_1", "rule_id": "rule_1" })),
            Command::RemoveAllowRule { session_id: "ses_1".into(), rule_id: "rule_1".into() }
        );
        assert_eq!(cmd(json!({ "type": "list_jobs", "session_id": null })), Command::ListJobs { session_id: None });
        assert_eq!(cmd(json!({ "type": "list_jobs", "session_id": "ses_1" })), Command::ListJobs { session_id: Some("ses_1".into()) });
        assert_eq!(
            cmd(json!({ "type": "update_queued", "session_id": "ses_1", "message_id": "msg_1", "text": "t" })),
            Command::UpdateQueued { session_id: "ses_1".into(), message_id: "msg_1".into(), text: "t".into() }
        );
        assert_eq!(
            cmd(json!({ "type": "remove_queued", "session_id": "ses_1", "message_id": "msg_1" })),
            Command::RemoveQueued { session_id: "ses_1".into(), message_id: "msg_1".into() }
        );
        assert_eq!(
            cmd(json!({ "type": "promote_queued", "session_id": "ses_1", "message_id": "msg_1" })),
            Command::PromoteQueued { session_id: "ses_1".into(), message_id: "msg_1".into() }
        );
        // Every command names itself as on the wire.
        for c in [Command::GetConfig, Command::ListProviders, Command::ListJobs { session_id: None }] {
            assert_eq!(serde_json::to_value(&c).unwrap()["type"], c.type_name());
        }
    }

    #[test]
    fn follow_up_commands_and_events_wire_shape() {
        use serde_json::json;
        assert_eq!(cmd(json!({ "type": "retry_turn", "session_id": "ses_1" })), Command::RetryTurn { session_id: "ses_1".into() });
        assert_eq!(cmd(json!({ "type": "kill_job", "job_id": "job_1" })), Command::KillJob { job_id: "job_1".into() });
        for c in [Command::RetryTurn { session_id: "ses_1".into() }, Command::KillJob { job_id: "job_1".into() }] {
            assert_eq!(serde_json::to_value(&c).unwrap()["type"], c.type_name());
        }
        // A daemon without them answers `unknown_command`, which this build tells apart.
        assert_eq!(unknown_command_type(&json!({"id": 1, "cmd": {"type": "retry_turn"}})), None);

        let job = json!({ "job_id": "job_1", "session_id": "ses_1", "command": "pnpm dev", "pid": 1234, "started_at": 0,
            "status": "exited", "exit_code": null, "ended_at": 9 });
        let r: KillJobResult = serde_json::from_value(json!({ "job": job })).unwrap();
        assert_eq!(serde_json::to_value(&r).unwrap(), json!({ "job": job }));

        // message_finished: finished_at is optional (older daemons) and always written.
        let old: Event = serde_json::from_value(json!({ "type": "message_finished", "session_id": "ses_1", "message_id": "msg_1" })).unwrap();
        assert!(matches!(old, Event::MessageFinished { finished_at: None, .. }));
        let new: Event = serde_json::from_value(json!({ "type": "message_finished", "session_id": "ses_1", "message_id": "msg_1",
            "usage": null, "finish": "stop", "error": null, "finished_at": 1792350000000_i64 }))
        .unwrap();
        assert!(matches!(new, Event::MessageFinished { finished_at: Some(1_792_350_000_000), .. }));

        let ev: Event =
            serde_json::from_value(json!({ "type": "messages_discarded", "session_id": "ses_1", "message_ids": ["msg_1", "msg_2"] })).unwrap();
        assert_eq!(ev.type_name(), "messages_discarded");
        assert_eq!(ev.session_id().map(SessionId::as_str), Some("ses_1"));
        assert!(!ev.is_session_level() && ev.in_snapshot(), "subscribers only, reflected by get_session");
        let Event::MessagesDiscarded { message_ids, .. } = &ev else { panic!("{ev:?}") };
        assert_eq!(message_ids.len(), 2);
    }

    #[test]
    fn watch_commands_and_events_wire_shape() {
        use serde_json::json;
        // Settings are optional field by field: what a client leaves out takes the default.
        let c = cmd(json!({ "type": "set_watch", "session_id": "ses_1", "objective": "Make the tests pass",
            "settings": { "trigger": "interval", "interval_minutes": 5 } }));
        let Command::SetWatch { session_id, objective, settings } = &c else { panic!("{c:?}") };
        assert_eq!((session_id.as_str(), objective.as_str()), ("ses_1", "Make the tests pass"));
        assert_eq!(
            *settings,
            WatchSettings { trigger: WatchTrigger::Interval, interval_minutes: 5, ..WatchSettings::default() }
        );
        let c = cmd(json!({ "type": "set_watch", "session_id": "ses_1", "objective": "x" }));
        assert!(matches!(c, Command::SetWatch { ref settings, .. } if *settings == WatchSettings::default()));
        let d = WatchSettings::default();
        assert!(d.enabled && d.trigger == WatchTrigger::TurnEnd && d.model.is_none());
        assert_eq!((d.interval_minutes, d.max_nudges, d.budget_usd), (10, 5, 0.25));
        let c = cmd(json!({ "type": "set_watch", "session_id": "ses_1", "objective": "x", "settings": { "model": "deepseek/deepseek-flash" } }));
        assert!(matches!(c, Command::SetWatch { ref settings, .. } if settings.model == Some(ModelRef::new("deepseek", "deepseek-flash"))));
        assert_eq!(cmd(json!({ "type": "clear_watch", "session_id": "ses_1" })), Command::ClearWatch { session_id: "ses_1".into() });
        assert_eq!(cmd(json!({ "type": "get_watch", "session_id": "ses_1" })), Command::GetWatch { session_id: "ses_1".into() });
        for c in [Command::ClearWatch { session_id: "s".into() }, Command::GetWatch { session_id: "s".into() }] {
            assert_eq!(serde_json::to_value(&c).unwrap()["type"], c.type_name());
        }
        assert_eq!(unknown_command_type(&json!({"id": 1, "cmd": {"type": "set_watch"}})), None);

        let watch = json!({ "id": "w1", "objective": "Make the tests pass",
            "settings": { "enabled": true, "trigger": "turn_end", "interval_minutes": 10, "max_nudges": 5, "model": null, "budget_usd": 0.25 },
            "state": "nudged", "stop_reason": null,
            "last_verdict": { "verdict": "stuck", "reason": "It stopped after the first failure.", "at": 1792350000000_i64, "nudged": true },
            "nudges_used": 1, "cost_usd": 0.0012, "checks": 2, "last_error": null, "started_at": 1792349000000_i64, "updated_at": 1792350000000_i64 });
        let ev: Event = serde_json::from_value(json!({ "type": "watch_status", "session_id": "ses_1", "watch": watch, "notify": false })).unwrap();
        assert_eq!(ev.type_name(), "watch_status");
        assert!(ev.is_session_level() && !ev.in_snapshot(), "every client, never dropped as part of a snapshot");
        assert_eq!(ev.session_id().map(SessionId::as_str), Some("ses_1"));
        let Event::WatchStatus { watch: Some(w), notify: false, .. } = &ev else { panic!("{ev:?}") };
        assert_eq!((w.state, w.nudges_used, w.state.is_active()), (WatchState::Nudged, 1, true));
        assert_eq!(w.last_verdict.as_ref().map(|v| v.verdict), Some(WatchVerdict::Stuck));
        assert_eq!(serde_json::to_value(&ev).unwrap()["watch"], watch, "round trip is exact");
        // Cleared, and values from a newer daemon.
        let ev: Event = serde_json::from_value(json!({ "type": "watch_status", "session_id": "ses_1", "watch": null })).unwrap();
        assert!(matches!(ev, Event::WatchStatus { watch: None, notify: false, .. }));
        let w: WatchStatus = serde_json::from_value(json!({ "state": "hibernating", "settings": { "trigger": "lunar" } })).unwrap();
        assert_eq!((w.state, w.settings.trigger), (WatchState::Unknown, WatchTrigger::Unknown));
        assert!(!WatchState::Done.is_active() && !WatchState::Stopped.is_active() && !WatchState::Off.is_active());
        let r: WatchResult = serde_json::from_value(json!({ "watch": null })).unwrap();
        assert!(r.watch.is_none());
    }

    #[test]
    fn unknown_commands_are_told_apart_from_malformed_ones() {
        use serde_json::json;
        assert_eq!(unknown_command_type(&json!({"id": 1, "cmd": {"type": "teleport", "to": "mars"}})).as_deref(), Some("teleport"));
        // A known command with bad fields is malformed, not unknown.
        assert_eq!(unknown_command_type(&json!({"id": 1, "cmd": {"type": "get_session"}})), None);
        assert_eq!(unknown_command_type(&json!({"id": 1, "cmd": {"type": "get_config"}})), None);
        assert_eq!(unknown_command_type(&json!({"id": 1, "cmd": {}})), None);
        assert_eq!(unknown_command_type(&json!({"id": 1})), None);
    }

    #[test]
    fn addition_events_match_the_documented_wire_shape() {
        use serde_json::json;
        let ev: Event = serde_json::from_value(json!({ "type": "session_activity", "session_id": "ses_1", "kind": "tool",
            "tool": "shell", "title": "cargo test -p codado-daemon", "tokens_per_sec": null,
            "step": 37, "turn_started_at": 1792350000000_i64, "last_token_at": 1792350123000_i64 }))
        .unwrap();
        assert!(ev.is_session_level() && !ev.in_snapshot());
        assert_eq!(ev.session_id().map(SessionId::as_str), Some("ses_1"));
        let Event::SessionActivity { kind, step, .. } = &ev else { panic!("{ev:?}") };
        assert_eq!((*kind, *step), (ActivityKind::Tool, 37));
        let back = serde_json::to_value(&ev).unwrap();
        assert_eq!(back["type"], "session_activity");
        assert_eq!(back["tokens_per_sec"], Value::Null);

        let status = json!({ "id": "openrouter", "profile": "openrouter", "has_api_key": true, "connected": true,
            "latency_ms": 182, "rate_limited_until": null,
            "last_error": { "code": "401", "message": "key rejected", "at": 1792350000000_i64 }, "models": 8 });
        let ev: Event = serde_json::from_value(json!({ "type": "provider_status", "status": status })).unwrap();
        assert!(ev.is_session_level() && ev.session_id().is_none());
        assert_eq!(serde_json::to_value(&ev).unwrap()["status"], status);

        let job = json!({ "job_id": "job_1", "session_id": "ses_1", "command": "pnpm dev", "pid": 1234, "started_at": 0,
            "status": "running", "exit_code": null, "ended_at": null });
        for ty in ["job_started", "job_exited"] {
            let ev: Event = serde_json::from_value(json!({ "type": ty, "job": job })).unwrap();
            assert_eq!(ev.type_name(), ty);
            assert!(ev.is_session_level() && !ev.in_snapshot());
            assert_eq!(ev.session_id().map(SessionId::as_str), Some("ses_1"));
            assert_eq!(serde_json::to_value(&ev).unwrap()["job"], job);
        }

        let ev: Event = serde_json::from_value(json!({ "type": "config_updated", "config": {} })).unwrap();
        assert!(ev.is_session_level());
        let Event::ConfigUpdated { config } = &ev else { panic!("{ev:?}") };
        assert_eq!(**config, crate::config::ConfigView::default());

        // usage_updated: the context breakdown is optional both ways.
        let old: Event = serde_json::from_value(json!({ "type": "usage_updated", "session_id": "ses_1", "totals": {} })).unwrap();
        assert!(matches!(old, Event::UsageUpdated { context: None, .. }));
        let new: Event = serde_json::from_value(json!({ "type": "usage_updated", "session_id": "ses_1", "totals": {},
            "context": { "system": 18900, "tools": 0, "conversation": 331700, "reasoning": 61700 } }))
        .unwrap();
        let Event::UsageUpdated { context: Some(c), .. } = new else { panic!() };
        assert_eq!(c, ContextBreakdown { system: 18_900, tools: 0, conversation: 331_700, reasoning: 61_700 });
    }

    #[test]
    fn addition_results_match_the_documented_wire_shape() {
        use serde_json::json;
        let r: ListFilesResult =
            serde_json::from_value(json!({ "files": [ { "path": "src/main.rs", "is_dir": false, "size": 1834 } ], "truncated": false })).unwrap();
        assert_eq!(r.files[0], FileEntry { path: "src/main.rs".into(), is_dir: false, size: 1834 });
        let r: SearchSessionsResult = serde_json::from_value(json!({ "results": [ { "session_id": "ses_1", "title": "t",
            "snippet": "…the parser bug…", "highlights": [[8, 14]], "message_id": "msg_1", "updated_at": 1792350000000_i64 } ] }))
        .unwrap();
        assert_eq!(r.results[0].highlights, vec![[8, 14]]);
        let u: UsageSummary = serde_json::from_value(json!({ "total_usd": 11.86,
            "by_provider": [ { "provider": "deepseek", "usd": 4.2, "input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0 } ],
            "by_day": [ { "day": "2026-10-18", "usd": 11.86 } ], "sessions_finished": 4, "sessions_failed": 1 }))
        .unwrap();
        assert_eq!((u.by_provider[0].provider.as_str(), u.by_day[0].day.as_str(), u.sessions_failed), ("deepseek", "2026-10-18", 1));
        let w: WorkspaceInfo = serde_json::from_value(json!({ "cwd": "…", "is_git": true, "branch": "perf/mention-index",
            "dirty_count": 3, "ahead": 1, "behind": 0, "remote_host": "github.com" }))
        .unwrap();
        assert_eq!((w.dirty_count, w.ahead, w.remote_host.as_deref()), (3, 1, Some("github.com")));
        let t: TestProviderResult = serde_json::from_value(json!({ "ok": true, "latency_ms": 412, "models": 2, "error": null })).unwrap();
        assert_eq!(t, TestProviderResult { ok: true, latency_ms: Some(412), models: Some(2), error: None });
        let a: AbortResult = serde_json::from_value(json!({ "returned_queue": [] })).unwrap();
        assert!(a.returned_queue.is_empty());
        assert_eq!(serde_json::to_value(AbortResult::default()).unwrap(), json!({ "returned_queue": [] }));
        let rules: ListAllowRulesResult =
            serde_json::from_value(json!({ "rules": [ { "id": "rule_1", "tool": "shell", "pattern": "cargo test", "created_at": 0 } ] })).unwrap();
        assert_eq!(rules.rules[0].pattern, "cargo test");
        let job: Job = serde_json::from_value(json!({ "job_id": "job_1", "session_id": "ses_1", "status": "zombie" })).unwrap();
        assert_eq!(job.status, JobStatus::Unknown);
    }
}
