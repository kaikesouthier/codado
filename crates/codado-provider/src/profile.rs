//! Per-provider quirks: thinking/effort params, reasoning round-trip, usage fields, errors.
//! See docs/research/deepseek.md, docs/research/glm.md and docs/research/openrouter.md.

use crate::ProviderError;
use crate::error::{DEFAULT_RETRY_STATUSES, business_code_retryable};
use codado_core::config::ProfileKind;

/// Which past `reasoning` texts are sent back to the API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningRoundtrip {
    Never,
    /// Only for assistant messages after the last user message (the current tool loop).
    CurrentTurn,
    Always,
}

/// Where replayed reasoning goes on an assistant message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningCarrier {
    /// Its own key ([`ProviderProfile::reasoning_field`]) next to `content`.
    Field,
    /// Mistral: `content` becomes `[{"type":"thinking","thinking":[{"type":"text","text":R}]},
    /// {"type":"text","text":T}]` (the text chunk only when there is text), as the API returned
    /// it. Its assistant messages refuse unknown keys, so there is no `reasoning_content`.
    ThinkChunk,
}

/// How reasoning effort / thinking is expressed on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThinkingStyle {
    /// `thinking: {type: enabled|disabled}` always sent, plus `reasoning_effort` when enabled.
    Deepseek,
    /// `thinking: {type, clear_thinking: false}`; `reasoning_effort` per model generation;
    /// GLM-5.3+ cannot disable thinking (Off maps to low).
    Glm,
    /// `reasoning: {effort}` (or `{enabled}` for on/off-only models), levels clamped to what
    /// `GET /models` advertises; mandatory-reasoning models never get "none".
    Openrouter,
    /// Plain `reasoning_effort`, only for models whose catalog entry lists the level.
    OpenaiEffort,
}

/// How tool-call ids are written on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolCallIds {
    /// As the provider (or an earlier provider of the session) issued them.
    AsIs,
    /// Exactly nine ASCII letters and digits (Mistral rejects anything else): ids of that shape
    /// pass through, others are mapped deterministically, the same way in calls and results.
    Alnum9,
}

/// Backoff class of a retryable failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryClass {
    /// Network error, 5xx, timeout.
    Transient,
    /// 429 / concurrency limit.
    RateLimited,
    /// The provider says it is overloaded (GLM 1305, HTTP 529): back off longer.
    Overloaded,
}

#[derive(Clone, Debug)]
pub struct ProviderProfile {
    pub kind: ProfileKind,
    pub reasoning_roundtrip: ReasoningRoundtrip,
    pub reasoning_carrier: ReasoningCarrier,
    /// Assistant-message field that carries reasoning back to the API ([`ReasoningCarrier::Field`]).
    pub reasoning_field: &'static str,
    /// Send `""` for assistant messages without stored reasoning (DeepSeek and GLM require the
    /// key to be present in thinking-mode tool loops).
    pub blank_reasoning: bool,
    /// Assistant messages with only tool calls get `content: null` (else `""`).
    pub null_content_with_tool_calls: bool,
    pub thinking: ThinkingStyle,
    /// Send `tool_stream: true` when tools are present (GLM streams tool arguments only then).
    pub tool_stream: bool,
    /// Send `tool_choice: "auto"` with tools (OpenRouter filters endpoints by tool_choice support).
    pub tool_choice_auto: bool,
    /// Accepts `tool_choice: "none"` beside tools (`Provider::accepts_tool_choice_none`).
    pub tool_choice_none: bool,
    /// Send `stream_options.include_usage` (a deprecated no-op on OpenRouter).
    pub stream_options: bool,
    /// Send `session_id` for sticky routing (OpenRouter: 0% → 98% cache hits).
    pub session_affinity: bool,
    /// Body field that carries `ChatRequest.user_id` (DeepSeek `user_id` namespaces the prefix
    /// cache; OpenRouter `user`).
    pub user_id_field: Option<&'static str>,
    /// Send `provider.require_parameters: true` so tools/reasoning are never silently dropped.
    pub require_parameters: bool,
    /// `max_tokens` used when the request leaves it unset.
    pub default_max_tokens: Option<u32>,
    pub default_base_url: &'static str,
    pub default_api_key_env: Option<&'static str>,
    /// Requests fail with a config error when no key resolves.
    pub requires_api_key: bool,
    /// HTTP statuses retried before the first byte (when no business code decides).
    pub retry_statuses: &'static [u16],
    /// Classify errors by GLM-style business code before looking at the HTTP status.
    pub business_codes: bool,
    /// Upper bound accepted for `temperature`.
    pub max_temperature: f32,
    /// Hard ceiling for `max_tokens` regardless of the model entry.
    pub max_tokens_cap: Option<u32>,
    /// Watch thinking-mode answers for DeepSeek's leaked `<ds_safety>` classifier tag.
    pub detect_ds_safety: bool,
    /// Route a leading inline `<think>...</think>` block in `content` to reasoning.
    pub split_think_tags: bool,
    /// Headers every request carries (attribution, language). Config headers override them.
    pub default_headers: &'static [(&'static str, &'static str)],
    /// Body field of the output limit: `max_tokens`, or `max_completion_tokens` where
    /// `max_tokens` is deprecated or refused (OpenAI reasoning models, xAI, Kimi, vLLM, …).
    pub max_tokens_field: &'static str,
    pub tool_call_ids: ToolCallIds,
    /// Send each tool call's opaque extras (`ChatToolCall::extra`) back on the call: Gemini 3+
    /// answers 400 when a call of the current turn comes back without its `extra_content`
    /// thought signature. Off elsewhere, so those requests stay byte-identical.
    pub echo_tool_call_extra: bool,
}

impl ProviderProfile {
    /// The profile of a provider entry: its kind, with the quirks of its preset on top.
    pub fn for_config(config: &codado_core::config::ProviderConfig) -> Self {
        let mut p = Self::for_kind(config.profile);
        if config.profile == ProfileKind::OpenaiCompat
            && let Some(preset) = config.preset.as_deref()
        {
            crate::presets::apply(preset, &mut p);
        }
        p
    }

    pub fn for_kind(kind: ProfileKind) -> Self {
        match kind {
            ProfileKind::Deepseek => Self {
                kind,
                // deepseek.md §3/§9.3: with tools + thinking (always true for codado) old
                // reasoning is part of the context and of the cached prefix; the current turn
                // is mandatory. Echo everything verbatim, "" when absent.
                reasoning_roundtrip: ReasoningRoundtrip::Always,
                reasoning_carrier: ReasoningCarrier::Field,
                reasoning_field: "reasoning_content",
                blank_reasoning: true,
                null_content_with_tool_calls: true,
                thinking: ThinkingStyle::Deepseek,
                tool_stream: false,
                tool_choice_auto: false,
                tool_choice_none: true,
                stream_options: true,
                session_affinity: false,
                user_id_field: Some("user_id"),
                require_parameters: false,
                default_max_tokens: None,
                default_base_url: "https://api.deepseek.com",
                default_api_key_env: Some("DEEPSEEK_API_KEY"),
                requires_api_key: true,
                // deepseek.md §5.3: only 429/500/503 and network errors.
                retry_statuses: &[429, 500, 503],
                business_codes: false,
                max_temperature: 2.0,
                max_tokens_cap: Some(393_216),
                detect_ds_safety: true,
                split_think_tags: false,
                default_headers: &[],
                max_tokens_field: "max_tokens",
                tool_call_ids: ToolCallIds::AsIs,
                echo_tool_call_extra: false,
            },
            ProfileKind::Glm => Self {
                kind,
                // glm.md §3.4: preserved thinking; exact reasoning on every assistant message.
                reasoning_roundtrip: ReasoningRoundtrip::Always,
                reasoning_carrier: ReasoningCarrier::Field,
                reasoning_field: "reasoning_content",
                blank_reasoning: true,
                // glm.md §4.1: "" is what Z.ai's own examples send; null is unverified.
                null_content_with_tool_calls: false,
                thinking: ThinkingStyle::Glm,
                tool_stream: true,
                tool_choice_auto: false,
                tool_choice_none: false,
                stream_options: true,
                session_affinity: false,
                // glm.md §9.1: `user_id` (6..=128 chars, checked when building the body).
                user_id_field: Some("user_id"),
                require_parameters: false,
                default_max_tokens: None,
                default_base_url: "https://api.z.ai/api/coding/paas/v4",
                default_api_key_env: Some("ZAI_API_KEY"),
                requires_api_key: true,
                retry_statuses: &[429, 500, 502, 503, 504],
                business_codes: true,
                max_temperature: 1.0,
                max_tokens_cap: Some(131_072),
                detect_ds_safety: false,
                split_think_tags: false,
                default_headers: &[("Accept-Language", "en-US,en")],
                max_tokens_field: "max_tokens",
                tool_call_ids: ToolCallIds::AsIs,
                echo_tool_call_extra: false,
            },
            ProfileKind::Openrouter => Self {
                kind,
                // openrouter.md §4: never enforced, but replayed reasoning is rendered into the
                // upstream prompt and keeps the cache prefix stable. `reasoning` (string) gives
                // the same upstream prompt as `reasoning_details` for GLM/DeepSeek.
                reasoning_roundtrip: ReasoningRoundtrip::Always,
                reasoning_carrier: ReasoningCarrier::Field,
                reasoning_field: "reasoning",
                blank_reasoning: false,
                null_content_with_tool_calls: true,
                thinking: ThinkingStyle::Openrouter,
                tool_stream: false,
                tool_choice_auto: true,
                tool_choice_none: false,
                stream_options: false,
                session_affinity: true,
                user_id_field: Some("user"),
                require_parameters: true,
                // openrouter.md §7.3: the in-flight budget reserves input + max_tokens; the
                // advertised 943718 would trigger 402s.
                default_max_tokens: Some(32_768),
                default_base_url: "https://openrouter.ai/api/v1",
                default_api_key_env: Some("OPENROUTER_API_KEY"),
                requires_api_key: true,
                retry_statuses: &[408, 429, 500, 502, 503, 504, 524, 529],
                business_codes: false,
                max_temperature: 2.0,
                // The daemon always sends `max_tokens` (65 536, or 131 072 at Max effort), so
                // `default_max_tokens` alone never limits it; the same in-flight budget concern
                // applies, so cap what callers ask for too.
                max_tokens_cap: Some(65_536),
                detect_ds_safety: false,
                split_think_tags: false,
                default_headers: &[
                    ("HTTP-Referer", "http://localhost/codado"),
                    ("X-OpenRouter-Title", "codado"),
                    ("X-Title", "codado"),
                    ("X-OpenRouter-Categories", "cli-agent"),
                ],
                max_tokens_field: "max_tokens",
                tool_call_ids: ToolCallIds::AsIs,
                echo_tool_call_extra: false,
            },
            ProfileKind::OpenaiCompat => Self {
                kind,
                reasoning_roundtrip: ReasoningRoundtrip::CurrentTurn,
                reasoning_carrier: ReasoningCarrier::Field,
                reasoning_field: "reasoning_content",
                blank_reasoning: false,
                null_content_with_tool_calls: true,
                thinking: ThinkingStyle::OpenaiEffort,
                tool_stream: false,
                tool_choice_auto: false,
                tool_choice_none: false,
                stream_options: true,
                session_affinity: false,
                user_id_field: None,
                require_parameters: false,
                default_max_tokens: None,
                default_base_url: "",
                default_api_key_env: None,
                requires_api_key: false,
                retry_statuses: DEFAULT_RETRY_STATUSES,
                business_codes: false,
                max_temperature: 2.0,
                max_tokens_cap: None,
                detect_ds_safety: false,
                split_think_tags: true,
                default_headers: &[],
                max_tokens_field: "max_tokens",
                tool_call_ids: ToolCallIds::AsIs,
                echo_tool_call_extra: false,
            },
        }
    }

    /// Whether (and how) a failure that happened before any output reached the caller should be
    /// retried. `None` means give up and surface the error.
    pub fn retry_class(&self, err: &ProviderError) -> Option<RetryClass> {
        match err {
            ProviderError::Network(_) => Some(RetryClass::Transient),
            ProviderError::Http { status, code, .. } => {
                let code = code.as_deref();
                if self.business_codes
                    && let Some(code) = code
                {
                    match business_code_retryable(code) {
                        Some(true) if code == "1305" => return Some(RetryClass::Overloaded),
                        Some(true) if code == "1302" => return Some(RetryClass::RateLimited),
                        Some(true) => return Some(RetryClass::Transient),
                        Some(false) => return None,
                        None => {}
                    }
                }
                // openrouter.md §7.2: a 402 for the in-flight budget is transient.
                if self.kind == ProfileKind::Openrouter
                    && *status == 402
                    && matches!(code, Some("in_flight_budget_exhausted" | "openrouter_in_flight_budget"))
                {
                    return Some(RetryClass::RateLimited);
                }
                if !self.retry_statuses.contains(status) {
                    return None;
                }
                Some(match status {
                    429 => RetryClass::RateLimited,
                    529 => RetryClass::Overloaded,
                    503 if code == Some("provider_overloaded") => RetryClass::Overloaded,
                    _ => RetryClass::Transient,
                })
            }
            // The garbled-output quirk needs a different request (thinking off): the daemon's
            // call. Everything else is not worth repeating blindly.
            _ => None,
        }
    }

    /// Whether a generation the provider ended with an error-class finish reason (see
    /// [`StreamTranslator::interrupted_reason`](crate::translate::StreamTranslator::interrupted_reason))
    /// before any output reached the caller should be retried. Nothing was produced (and
    /// OpenRouter bills nothing for it), so it is as safe to repeat as a dropped connection.
    pub fn retry_class_for_finish(&self, reason: &str) -> Option<RetryClass> {
        match reason {
            // The same prompt overflows again: surface it (the message says "context window").
            "model_context_window_exceeded" => None,
            // deepseek.md §5.1: the server is out of capacity; give it longer.
            "insufficient_system_resource" => Some(RetryClass::Overloaded),
            // GLM `network_error` (glm.md §7.4: retry), DeepSeek `aborted`, OpenRouter `error`.
            _ => Some(RetryClass::Transient),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::GARBLED_OUTPUT_MESSAGE;

    fn http(status: u16, code: Option<&str>) -> ProviderError {
        ProviderError::Http { status, code: code.map(str::to_owned), message: String::new(), retry_after: None }
    }

    #[test]
    fn deepseek_retries_only_429_500_503_and_network() {
        let p = ProviderProfile::for_kind(ProfileKind::Deepseek);
        assert_eq!(p.retry_class(&http(429, None)), Some(RetryClass::RateLimited));
        assert_eq!(p.retry_class(&http(500, None)), Some(RetryClass::Transient));
        assert_eq!(p.retry_class(&http(503, None)), Some(RetryClass::Transient));
        assert_eq!(p.retry_class(&ProviderError::Network("x".into())), Some(RetryClass::Transient));
        for s in [400, 401, 402, 404, 422, 502, 504] {
            assert_eq!(p.retry_class(&http(s, None)), None, "{s}");
        }
        // DeepSeek's code is always "invalid_request_error": the status decides.
        assert_eq!(p.retry_class(&http(429, Some("invalid_request_error"))), Some(RetryClass::RateLimited));
        assert_eq!(p.retry_class(&ProviderError::Stream(GARBLED_OUTPUT_MESSAGE.into())), None);
        assert_eq!(p.retry_class(&ProviderError::IdleTimeout), None);
    }

    #[test]
    fn glm_retries_by_business_code() {
        let p = ProviderProfile::for_kind(ProfileKind::Glm);
        assert_eq!(p.retry_class(&http(429, Some("1302"))), Some(RetryClass::RateLimited));
        assert_eq!(p.retry_class(&http(429, Some("1305"))), Some(RetryClass::Overloaded));
        assert_eq!(p.retry_class(&http(500, Some("1234"))), Some(RetryClass::Transient));
        for code in ["1308", "1310", "1113", "1309", "1311", "1313", "1316", "1000", "1210", "1261"] {
            assert_eq!(p.retry_class(&http(429, Some(code))), None, "{code}");
        }
        // No business code: fall back to the status.
        assert_eq!(p.retry_class(&http(502, None)), Some(RetryClass::Transient));
        assert_eq!(p.retry_class(&http(400, None)), None);
    }

    #[test]
    fn openrouter_and_generic_statuses() {
        let p = ProviderProfile::for_kind(ProfileKind::Openrouter);
        assert_eq!(p.retry_class(&http(502, Some("provider_unavailable"))), Some(RetryClass::Transient));
        assert_eq!(p.retry_class(&http(529, None)), Some(RetryClass::Overloaded));
        assert_eq!(p.retry_class(&http(524, None)), Some(RetryClass::Transient));
        assert_eq!(p.retry_class(&http(503, Some("provider_overloaded"))), Some(RetryClass::Overloaded));
        assert_eq!(p.retry_class(&http(402, Some("payment_required"))), None);
        assert_eq!(p.retry_class(&http(402, Some("in_flight_budget_exhausted"))), Some(RetryClass::RateLimited));
        assert_eq!(p.retry_class(&http(404, None)), None);
        let g = ProviderProfile::for_kind(ProfileKind::OpenaiCompat);
        assert_eq!(g.retry_class(&http(504, None)), Some(RetryClass::Transient));
        assert_eq!(g.retry_class(&http(401, None)), None);
        assert_eq!(g.retry_class(&http(402, Some("in_flight_budget_exhausted"))), None);
        assert!(!g.requires_api_key);
    }

    #[test]
    fn interrupted_generations_are_retried_except_context_overflow() {
        for kind in [ProfileKind::Deepseek, ProfileKind::Glm, ProfileKind::Openrouter, ProfileKind::OpenaiCompat] {
            let p = ProviderProfile::for_kind(kind);
            assert_eq!(p.retry_class_for_finish("insufficient_system_resource"), Some(RetryClass::Overloaded));
            assert_eq!(p.retry_class_for_finish("network_error"), Some(RetryClass::Transient));
            assert_eq!(p.retry_class_for_finish("aborted"), Some(RetryClass::Transient));
            assert_eq!(p.retry_class_for_finish("error"), Some(RetryClass::Transient));
            assert_eq!(p.retry_class_for_finish("model_context_window_exceeded"), None);
        }
    }

    #[test]
    fn roundtrip_policies() {
        assert_eq!(ProviderProfile::for_kind(ProfileKind::Deepseek).reasoning_roundtrip, ReasoningRoundtrip::Always);
        assert_eq!(ProviderProfile::for_kind(ProfileKind::Glm).reasoning_roundtrip, ReasoningRoundtrip::Always);
        assert_eq!(ProviderProfile::for_kind(ProfileKind::Openrouter).reasoning_roundtrip, ReasoningRoundtrip::Always);
        assert_eq!(
            ProviderProfile::for_kind(ProfileKind::OpenaiCompat).reasoning_roundtrip,
            ReasoningRoundtrip::CurrentTurn
        );
    }
}
