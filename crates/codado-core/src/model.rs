use crate::ids::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::str::FromStr;

/// `provider/model`, e.g. `deepseek/deepseek-flash`. Serialized as that string.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl ModelRef {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self { provider: provider.into(), model: model.into() }
    }
}

impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)
    }
}

impl FromStr for ModelRef {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('/') {
            Some((p, m)) if !p.is_empty() && !m.is_empty() => Ok(Self::new(p, m)),
            _ => Err(format!("model must look like provider/model, got {s:?}")),
        }
    }
}

impl TryFrom<String> for ModelRef {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<ModelRef> for String {
    fn from(m: ModelRef) -> Self {
        m.to_string()
    }
}

/// Reasoning effort. `Off` disables thinking where the provider allows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Off,
    Low,
    #[default]
    High,
    Max,
}

impl FromStr for Effort {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "off" | "none" => Ok(Self::Off),
            "low" => Ok(Self::Low),
            "high" => Ok(Self::High),
            "max" => Ok(Self::Max),
            _ => Err(format!("unknown effort {s:?} (off|low|high|max)")),
        }
    }
}

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::High => "high",
            Self::Max => "max",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Everything runs without asking.
    Auto,
    /// File edits/writes inside the workspace run without asking; shell and the rest ask.
    AcceptEdits,
    /// Reads run freely; edits, writes and shell ask.
    #[default]
    AskWrites,
    /// Mutating tools are denied (plan / review mode).
    ReadOnly,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    #[default]
    Idle,
    Running,
    AwaitingPermission,
    Error,
    /// Was running when the daemon stopped; resumes on start if configured.
    Interrupted,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Run after the current turn (starts immediately when idle).
    #[default]
    Queue,
    /// Inject at the next step boundary of the running turn, keeping its context.
    Steer,
    /// Abort the current step, then deliver.
    Interrupt,
}

/// Who authored a message. Serialized as `user`, `orchestrator`, `watchguard`, `system`,
/// `session:<id>` or any other free string.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum MessageOrigin {
    #[default]
    User,
    Assistant,
    Orchestrator,
    Watchguard,
    System,
    Session(SessionId),
    Other(String),
}

impl From<String> for MessageOrigin {
    fn from(s: String) -> Self {
        match s.as_str() {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "orchestrator" => Self::Orchestrator,
            "watchguard" => Self::Watchguard,
            "system" => Self::System,
            _ => match s.strip_prefix("session:") {
                Some(id) => Self::Session(SessionId::from(id)),
                None => Self::Other(s),
            },
        }
    }
}

impl From<MessageOrigin> for String {
    fn from(o: MessageOrigin) -> Self {
        match o {
            MessageOrigin::User => "user".into(),
            MessageOrigin::Assistant => "assistant".into(),
            MessageOrigin::Orchestrator => "orchestrator".into(),
            MessageOrigin::Watchguard => "watchguard".into(),
            MessageOrigin::System => "system".into(),
            MessageOrigin::Session(id) => format!("session:{id}"),
            MessageOrigin::Other(s) => s,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub title: String,
    /// Workspace directory (local path in Phase 1; `ssh://host/path` later).
    pub cwd: String,
    pub model: ModelRef,
    #[serde(default)]
    pub effort: Effort,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    #[serde(default)]
    pub status: SessionStatus,
    pub created_at: i64,
    pub updated_at: i64,
    /// When the user last sent this session a message (ms). Unlike `updated_at`, which every model
    /// step bumps, it moves only for the user, so clients can keep a stable order. `None`: no
    /// message from the user yet. Serialized only when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_at: Option<i64>,
    /// When the session was archived: out of the default lists, kept, still searchable, brought back
    /// by unarchiving. `None` for a session in use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<i64>,
    #[serde(default)]
    pub parent_id: Option<SessionId>,
    /// Sessions cooperating on one plan (orchestrator, Phase 4).
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Free-form module state (watchguard objective, orchestrator role...).
    #[serde(default)]
    pub meta: Value,
    #[serde(default)]
    pub usage: UsageTotals,
    #[serde(default)]
    pub message_count: u64,
    #[serde(default)]
    pub queued: Vec<QueuedMessage>,
    #[serde(default)]
    pub todos: Vec<TodoItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: MessageId,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentId>,
    #[serde(default)]
    pub delivery: Delivery,
    #[serde(default)]
    pub origin: MessageOrigin,
    pub created_at: i64,
    /// The sending client's id for this message (`send_message.client_msg_id`), kept so a
    /// re-send of it is recognized. Serialized only when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_msg_id: Option<String>,
    /// With `steer`: a command that is running goes on, and the message waits for it. Without it a long
    /// command moves to the background so the message is read at once ("Steer now"). Serialized only when set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_tools: bool,
    /// The quick reply the user already got to it (`Part::QuickReply` once it is delivered).
    /// Serialized only when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_reply: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    #[serde(default)]
    pub status: TodoStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    Aborted,
    Error,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub session_id: SessionId,
    /// Position within the session, starting at 0, strictly increasing.
    pub seq: u64,
    pub role: Role,
    #[serde(default)]
    pub origin: MessageOrigin,
    pub created_at: i64,
    #[serde(default)]
    pub model: Option<ModelRef>,
    #[serde(default)]
    pub parts: Vec<Part>,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(default)]
    pub finish: Option<FinishReason>,
    #[serde(default)]
    pub error: Option<String>,
    /// When the message finished (ms since the epoch): for an assistant message, when its
    /// response ended (the time `message_finished` carries); for a user message, when it was
    /// added to the history (= `created_at`). `None` while an answer streams, for an answer a
    /// daemon crash or shutdown cut off (finished by the next daemon's recovery), and in messages
    /// stored by older daemons.
    #[serde(default)]
    pub finished_at: Option<i64>,
    /// A failed or aborted answer that `retry_turn` replaced: it stays in the history (and is
    /// shown) but is never sent to the model again. Serialized only when true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub discarded: bool,
    /// The user took this message out of the context (`discard_messages`): when, in ms since the
    /// epoch, shared by everything one action removed. `None` for `retry_turn`'s failed attempts.
    /// Always comes with `discarded`. Serialized only when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<i64>,
    /// A user message's `client_msg_id` from the send that queued it (see `QueuedMessage`).
    /// Serialized only when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_msg_id: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    ToolCall(ToolCallPart),
    Attachment {
        attachment: AttachmentMeta,
    },
    /// What codado tells the model beside the message (the time, how full its context is, what
    /// changed). Not part of what anyone said: clients do not show it.
    Note {
        text: String,
    },
    /// On a user message sent while a turn ran: the short answer the user got at once, beside the
    /// turn (docs/QUICK_REPLY.md). The model is told of it with the message.
    QuickReply {
        text: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCallPart {
    pub call_id: String,
    pub name: String,
    /// Raw JSON arguments; may be partial while `state == Streaming`.
    #[serde(default)]
    pub input: String,
    pub state: ToolState,
    /// Short human label for the UI (e.g. the path or command).
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub output: Option<ToolOutput>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub ended_at: Option<i64>,
    /// Opaque provider fields sent back with the call on later requests (Gemini thought
    /// signatures, see `ChatToolCall::extra`); not for display. Serialized only when set.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub extra: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Streaming,
    Pending,
    AwaitingPermission,
    Running,
    Completed,
    Error,
    Denied,
    Aborted,
    #[serde(other)]
    Unknown,
}

impl ToolState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Error | Self::Denied | Self::Aborted)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Exactly what the model sees.
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub truncated: bool,
    /// UI extras: diff, exit code, line counts, match counts...
    #[serde(default)]
    pub metadata: Value,
    /// Images (or files) produced by the tool, e.g. `read` on a PNG.
    #[serde(default)]
    pub attachments: Vec<AttachmentMeta>,
    /// sha256 of the blob holding the untruncated output, when truncated.
    #[serde(default)]
    pub full_output_blob: Option<String>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), ..Default::default() }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true, ..Default::default() }
    }

    pub fn with_metadata(mut self, metadata: Value) -> Self {
        self.metadata = metadata;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: AttachmentId,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
    pub kind: AttachmentKind,
    #[serde(default)]
    pub source_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AttachmentKind {
    Image { width: u32, height: u32 },
    Text,
    Binary,
    #[serde(other)]
    Unknown,
}

impl AttachmentKind {
    pub fn is_image(&self) -> bool {
        matches!(self, Self::Image { .. })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_miss_tokens: u64,
    /// Cost in USD. From a provider stream: the billed cost the provider reported (OpenRouter
    /// `usage.cost`), if any. On a stored message: always filled by the daemon for every request
    /// that reported usage (the provider's figure, else the catalog price, see
    /// [`Pricing::cost`]), so spend can be summed from the messages.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// The provider never reported this usage: the request was stopped, cut off by a daemon
    /// shutdown or crash, or failed after it had streamed output, so the daemon estimated it
    /// (about four characters per token, the earlier requests' measured context as a cache hit)
    /// and priced the estimate. Serialized only when true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub estimated: bool,
}

impl Usage {
    /// Adds another request's usage (several requests answered one message): token counts add
    /// up, and so do costs (a side without a cost counts as 0 once the other has one). The sum is
    /// an estimate when either side is.
    pub fn accumulate(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_miss_tokens += other.cache_miss_tokens;
        self.cost_usd = match (self.cost_usd, other.cost_usd) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        self.estimated |= other.estimated;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_miss_tokens: u64,
    /// Includes `estimated_cost_usd`.
    #[serde(default)]
    pub cost_usd: f64,
    /// Input tokens of the most recent measured request = the live context size (an estimated
    /// request, see [`Usage::estimated`], leaves it alone).
    #[serde(default)]
    pub last_context_tokens: u64,
    #[serde(default)]
    pub requests: u64,
    /// The part of `cost_usd` that comes from estimated requests ([`Usage::estimated`]).
    #[serde(default)]
    pub estimated_cost_usd: f64,
}

impl UsageTotals {
    /// Counts one request. An estimated one counts like any other (tokens, cost, `requests`) and
    /// adds its cost to `estimated_cost_usd`, but never replaces the measured
    /// `last_context_tokens`.
    pub fn add(&mut self, u: &Usage, cost_usd: f64) {
        self.input_tokens += u.input_tokens;
        self.output_tokens += u.output_tokens;
        self.reasoning_tokens += u.reasoning_tokens;
        self.cache_read_tokens += u.cache_read_tokens;
        self.cache_miss_tokens += u.cache_miss_tokens;
        self.cost_usd += cost_usd;
        if u.estimated {
            self.estimated_cost_usd += cost_usd;
        } else {
            self.last_context_tokens = u.input_tokens;
        }
        self.requests += 1;
    }

    /// Share of input tokens served from the provider's prefix cache, 0.0..=1.0.
    pub fn cache_hit_ratio(&self) -> f64 {
        let total = self.cache_read_tokens + self.cache_miss_tokens;
        if total == 0 { 0.0 } else { self.cache_read_tokens as f64 / total as f64 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub id: RequestId,
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub call_id: String,
    pub tool: String,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    /// What `allow_always` would remember (path, or command prefix).
    #[serde(default)]
    pub pattern: Option<String>,
    pub created_at: i64,
    /// Other things `allow_always` can remember for this call, besides `pattern` (an MCP tool:
    /// every tool of its server). The client sends the one the user picked as
    /// `respond_permission.pattern`. Empty for most calls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub always_options: Vec<AlwaysOption>,
}

/// A wider "allow always" a permission prompt can offer (see [`PermissionRequest::always_options`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlwaysOption {
    /// What to send back as `respond_permission.pattern`.
    pub pattern: String,
    /// The button's text, e.g. "Always allow every tool of github".
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pricing {
    /// USD per million input tokens that missed the cache.
    pub input_per_mtok: f64,
    /// USD per million input tokens served from cache.
    pub cache_hit_per_mtok: f64,
    pub output_per_mtok: f64,
}

impl Pricing {
    pub fn cost(&self, u: &Usage) -> f64 {
        let miss = if u.cache_read_tokens + u.cache_miss_tokens > 0 {
            u.cache_miss_tokens
        } else {
            u.input_tokens
        };
        (miss as f64 * self.input_per_mtok
            + u.cache_read_tokens as f64 * self.cache_hit_per_mtok
            + u.output_tokens as f64 * self.output_per_mtok)
            / 1_000_000.0
    }
}

/// Where a model's context size comes from when its provider does not tell it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSource {
    /// Nobody says how much it holds: codado assumes 131k.
    Assumed,
    /// The user corrected the assumed size (`providers.<id>.context_sizes`).
    User,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    pub display_name: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    #[serde(default)]
    pub supports_images: bool,
    #[serde(default)]
    pub supports_reasoning: bool,
    #[serde(default = "default_true")]
    pub supports_tools: bool,
    #[serde(default)]
    pub effort_levels: Vec<Effort>,
    #[serde(default)]
    pub pricing: Option<Pricing>,
    /// Where this entry came from: "builtin", "discovered", "config".
    #[serde(default)]
    pub source: String,
    /// Set when `context_window` is not the provider's word (see [`ContextSource`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_source: Option<ContextSource>,
}

fn default_true() -> bool {
    true
}

impl ModelInfo {
    pub fn model_ref(&self) -> ModelRef {
        ModelRef::new(&self.provider, &self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ref_roundtrip() {
        let m: ModelRef = "deepseek/deepseek-flash".parse().unwrap();
        assert_eq!(m.provider, "deepseek");
        assert_eq!(serde_json::to_string(&m).unwrap(), "\"deepseek/deepseek-flash\"");
        assert!("nope".parse::<ModelRef>().is_err());
    }

    #[test]
    fn origin_roundtrip() {
        for s in ["user", "watchguard", "session:ses_1", "plugin-x"] {
            let o: MessageOrigin = serde_json::from_str(&format!("\"{s}\"")).unwrap();
            assert_eq!(serde_json::to_string(&o).unwrap(), format!("\"{s}\""));
        }
    }

    #[test]
    fn unknown_part_does_not_fail() {
        let p: Part = serde_json::from_str(r#"{"type":"hologram","x":1}"#).unwrap();
        assert_eq!(p, Part::Unknown);
    }

    #[test]
    fn usage_accumulates_tokens_and_costs() {
        let a = Usage { input_tokens: 100, output_tokens: 10, cache_read_tokens: 60, cache_miss_tokens: 40, cost_usd: Some(0.25), ..Default::default() };
        let b = Usage { input_tokens: 120, output_tokens: 5, reasoning_tokens: 3, cache_read_tokens: 100, cache_miss_tokens: 20, cost_usd: Some(0.5), estimated: false };
        let mut sum = a;
        sum.accumulate(&b);
        assert_eq!((sum.input_tokens, sum.output_tokens, sum.reasoning_tokens), (220, 15, 3));
        assert_eq!((sum.cache_read_tokens, sum.cache_miss_tokens), (160, 60));
        assert_eq!(sum.cost_usd, Some(0.75));
        // One side without a cost counts as 0; neither side with one stays unknown.
        let mut half = a;
        half.accumulate(&Usage { cost_usd: None, ..b });
        assert_eq!(half.cost_usd, Some(0.25));
        let mut none = Usage::default();
        none.accumulate(&Usage::default());
        assert_eq!(none.cost_usd, None);
        assert!(!sum.estimated && !none.estimated);
        // A sum that contains an estimate is an estimate.
        let mut mixed = a;
        mixed.accumulate(&Usage { estimated: true, ..b });
        assert!(mixed.estimated);
    }

    #[test]
    fn estimated_usage_counts_but_keeps_the_measured_context() {
        let measured = Usage { input_tokens: 20_000, output_tokens: 100, ..Default::default() };
        let estimate = Usage { input_tokens: 21_000, output_tokens: 16_000, estimated: true, ..Default::default() };
        let mut t = UsageTotals::default();
        t.add(&measured, 0.01);
        t.add(&estimate, 0.02);
        assert_eq!(t.requests, 2);
        assert_eq!((t.input_tokens, t.output_tokens), (41_000, 16_100));
        assert!((t.cost_usd - 0.03).abs() < 1e-12 && (t.estimated_cost_usd - 0.02).abs() < 1e-12, "{t:?}");
        assert_eq!(t.last_context_tokens, 20_000, "an estimate never replaces the measured context");
        // Wire shape: `estimated` only when true; old totals without `estimated_cost_usd` load.
        let v = serde_json::to_value(measured).unwrap();
        assert!(v.get("estimated").is_none(), "{v}");
        assert_eq!(serde_json::to_value(estimate).unwrap()["estimated"], true);
        let old: UsageTotals = serde_json::from_str(r#"{"cost_usd":1.5,"requests":3}"#).unwrap();
        assert_eq!((old.estimated_cost_usd, old.requests), (0.0, 3));
    }

    #[test]
    fn message_finished_at_and_discarded_wire_shape() {
        // Older daemons wrote neither field: both default.
        let old: Message = serde_json::from_str(
            r#"{"id":"msg_1","session_id":"ses_1","seq":0,"role":"user","created_at":5}"#,
        )
        .unwrap();
        assert_eq!((old.finished_at, old.discarded), (None, false));
        let v = serde_json::to_value(&old).unwrap();
        assert!(v["finished_at"].is_null() && v.get("finished_at").is_some(), "finished_at is always on the wire: {v}");
        assert!(v.get("discarded").is_none(), "discarded is written only when true: {v}");
        let failed = Message { finished_at: Some(9), discarded: true, ..old };
        let v = serde_json::to_value(&failed).unwrap();
        assert_eq!((v["finished_at"].as_i64(), v["discarded"].as_bool()), (Some(9), Some(true)));
        assert_eq!(serde_json::from_value::<Message>(v).unwrap(), failed);
    }

    #[test]
    fn tool_call_extra_wire_shape() {
        // Stored parts from before `extra` existed load; a call without extras is written as before.
        let old: Part =
            serde_json::from_str(r#"{"type":"tool_call","call_id":"c1","name":"read","input":"{}","state":"completed"}"#)
                .unwrap();
        let Part::ToolCall(tc) = &old else { panic!("{old:?}") };
        assert!(tc.extra.is_null());
        let v = serde_json::to_value(&old).unwrap();
        assert!(v.get("extra").is_none(), "extra is written only when set: {v}");
        let mut signed = tc.clone();
        signed.extra = serde_json::json!({"extra_content": {"google": {"thought_signature": "c2ln"}}});
        let v = serde_json::to_value(Part::ToolCall(signed.clone())).unwrap();
        assert_eq!(v["extra"]["extra_content"]["google"]["thought_signature"], "c2ln");
        assert_eq!(serde_json::from_value::<Part>(v).unwrap(), Part::ToolCall(signed));
    }

    #[test]
    fn pricing_uses_cache_split() {
        let p = Pricing { input_per_mtok: 1.0, cache_hit_per_mtok: 0.1, output_per_mtok: 2.0 };
        let u = Usage { input_tokens: 1_000_000, output_tokens: 1_000_000, cache_read_tokens: 500_000, cache_miss_tokens: 500_000, ..Default::default() };
        assert!((p.cost(&u) - 2.55).abs() < 1e-9);
    }
}
