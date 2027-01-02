//! Model providers. One OpenAI-compatible streaming client parameterized by a profile
//! (DeepSeek, GLM, OpenRouter, generic) plus a registry the daemon queries by `ModelRef`.
//!
//! PUBLIC API CONTRACT — other crates compile against these signatures. Implementers may add
//! items and private modules but must not change existing signatures without updating callers.

pub mod catalog;
pub mod discovery;
pub mod error;
pub mod openai;
pub mod presets;
pub mod profile;
mod redact;
pub mod registry;
mod request;
mod retry;
pub mod sse;
pub mod translate;

pub use error::{GARBLED_OUTPUT_MESSAGE, GARBLED_REPETITION_MESSAGE, ProviderError};
pub use openai::OpenAiCompatProvider;
pub use redact::redact_url;
pub use registry::ProviderRegistry;
pub use retry::Backoff;

use async_trait::async_trait;
use codado_core::ModelInfo;
use codado_core::chat::{ChatRequest, StreamEvent};
use futures::stream::BoxStream;
use tokio_util::sync::CancellationToken;

pub type EventStream = BoxStream<'static, Result<StreamEvent, ProviderError>>;

#[async_trait]
pub trait Provider: Send + Sync {
    /// Registry key, e.g. "deepseek".
    fn id(&self) -> &str;

    /// Models this provider serves: last discovered list (or built-in catalog before discovery)
    /// merged with config overrides.
    fn models(&self) -> Vec<ModelInfo>;

    /// Fetches the live model list (`GET /models`), applies `model_filter`, merges built-in
    /// knowledge and config overrides, stores it so `models()` returns it, and returns it.
    async fn refresh_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(self.models())
    }

    /// Asks the provider's own endpoint whether it accepts the configured key, for providers
    /// whose model list does not prove it (OpenRouter serves `/models` and `/models/user` to
    /// anyone, so a wrong key would look fine until the first chat request). `Ok(())` when there
    /// is nothing more to check: no key, or a provider whose model list already needs the key.
    async fn verify_key(&self) -> Result<(), ProviderError> {
        Ok(())
    }

    /// Replaces the pre-discovery list with entries from a cached catalog (this provider's
    /// entries only). Ignored once a live refresh succeeded.
    fn seed_models(&self, models: Vec<ModelInfo>) {
        let _ = models;
    }

    /// Metadata the last live discovery reported for `id`, including models that
    /// `model_filter` or curation keep out of [`models`](Self::models) (a model typed by hand,
    /// a pinned older version). `None` when the provider never described it.
    fn discovered_model(&self, id: &str) -> Option<ModelInfo> {
        let _ = id;
        None
    }

    /// Which earlier `reasoning` texts the requests send back to the model (the profile's
    /// rule). The daemon's estimate of the live context (`usage_updated.context`) counts only
    /// those.
    fn reasoning_roundtrip(&self) -> profile::ReasoningRoundtrip {
        profile::ReasoningRoundtrip::Always
    }

    /// Whether a request may say `tool_choice: "none"` (`ChatRequest::extra`) beside its tools: the
    /// model then answers in text. False where it is undocumented or refused.
    fn accepts_tool_choice_none(&self) -> bool {
        false
    }

    /// Starts a streaming completion. Retries (429/5xx/network) happen inside, before the first
    /// byte, and are reported as `StreamEvent::Retrying`. The stream ends after `Finish` (or an
    /// error). Dropping the stream or cancelling the token aborts the HTTP request promptly.
    async fn stream(&self, req: ChatRequest, cancel: CancellationToken) -> Result<EventStream, ProviderError>;
}
