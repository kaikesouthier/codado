//! Provider-neutral chat request/response types. The daemon converts session history into a
//! `ChatRequest`; providers translate it to their wire format and stream back `StreamEvent`s.

use crate::model::{Effort, FinishReason, Usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema object for the arguments.
    pub parameters: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    Image { mime: String, data_base64: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON string exactly as the model produced it.
    pub arguments: String,
    /// Opaque provider fields that travel with the call: a JSON object of extra wire fields
    /// (Gemini's `extra_content` thought signature), echoed only by profiles that need them.
    /// `Null` when the provider sent none.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub extra: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ChatMessage {
    User {
        content: Vec<ContentPart>,
    },
    Assistant {
        /// Sent back only when the provider profile requires it.
        #[serde(default)]
        reasoning: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        tool_calls: Vec<ChatToolCall>,
    },
    Tool {
        call_id: String,
        content: String,
    },
}

impl ChatMessage {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self::User { content: vec![ContentPart::Text { text: text.into() }] }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Provider-side model id (no `provider/` prefix).
    pub model: String,
    pub system: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub effort: Effort,
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Stable per-install id. Profiles map it to the provider's cache-namespace field
    /// (DeepSeek `user_id`, OpenRouter `user`). Never per session.
    #[serde(default)]
    pub user_id: Option<String>,
    /// Per-session key for sticky routing / cache affinity (OpenRouter `session_id`).
    #[serde(default)]
    pub session_key: Option<String>,
    /// Provider-specific JSON merged into the request body last (escape hatch).
    #[serde(default)]
    pub extra: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    ReasoningDelta { text: String },
    TextDelta { text: String },
    ToolCallStart { index: u32, id: String, name: String },
    ToolCallArgsDelta { index: u32, delta: String },
    /// Opaque provider fields of call `index` (see [`ChatToolCall::extra`]): everything received
    /// so far, replacing any earlier value. Always after the call's `ToolCallStart`.
    ToolCallExtra { index: u32, extra: Value },
    Usage { usage: Usage },
    Finish { reason: FinishReason },
    /// The provider is retrying before the first byte arrived (429/5xx/network).
    Retrying { attempt: u32, max_attempts: u32, delay_ms: u64, reason: String },
}
