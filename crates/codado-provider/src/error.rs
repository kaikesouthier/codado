use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("HTTP {status}: {message}")]
    Http { status: u16, code: Option<String>, message: String, retry_after: Option<Duration> },
    #[error("network error: {0}")]
    Network(String),
    #[error("stream idle for too long")]
    IdleTimeout,
    #[error("could not decode provider response: {0}")]
    Decode(String),
    #[error("provider reported an error mid-stream: {0}")]
    Stream(String),
    #[error("cancelled")]
    Cancelled,
    #[error("configuration error: {0}")]
    Config(String),
}

/// Message of the [`ProviderError::Stream`] raised when DeepSeek leaks its internal
/// `<ds_safety>` classifier tag into the answer (a known garbled-output quirk of thinking mode).
/// The answer is unusable; retrying once with thinking disabled (`Effort::Off`) fixes it.
pub const GARBLED_OUTPUT_MESSAGE: &str =
    "garbled output: the model leaked an internal <ds_safety> tag; retry with thinking disabled";

/// Message of the [`ProviderError::Stream`] raised when the model enters a degenerative
/// token/phrase repetition loop (e.g. `" the the the..."` or `"The **the **the..."`) in
/// reasoning or content. Discarding the partial answer and retrying with thinking disabled
/// recovers the turn.
pub const GARBLED_REPETITION_MESSAGE: &str =
    "garbled output: the model entered a degenerative repetition loop; retry with thinking disabled";

/// GLM business codes that are worth retrying: 1302 = account concurrency limit,
/// 1305 = platform overloaded, 1200/1230/1234 = internal or network errors.
pub(crate) const GLM_RETRYABLE_CODES: &[&str] = &["1200", "1230", "1234", "1302", "1305"];

/// GLM business codes that are terminal even though some arrive as HTTP 429 or 500
/// (quota exhausted, plan expired, balance, auth, invalid params, content safety...).
pub(crate) const GLM_TERMINAL_CODES: &[&str] = &[
    "1000", "1001", "1002", "1003", "1004", "1005", "1113", "1210", "1211", "1212", "1213", "1214", "1215", "1220",
    "1221", "1222", "1261", "1301", "1308", "1309", "1310", "1311", "1313", "1314", "1315", "1316", "1317", "1318",
    "1319", "1320", "1321",
];

/// HTTP statuses that are transient for any OpenAI-compatible server.
pub(crate) const DEFAULT_RETRY_STATUSES: &[u16] = &[408, 429, 500, 502, 503, 504];

impl ProviderError {
    /// Whether the provider (or the network) is unavailable for now, so the same request can work
    /// later: a lost connection, a stalled answer, an overloaded or failing server, a rate limit.
    /// Not a refusal of the request, a wrong key, or an exhausted quota or balance.
    pub fn is_outage(&self) -> bool {
        if self.is_context_overflow() {
            return false;
        }
        match self {
            Self::Network(_) | Self::IdleTimeout => true,
            Self::Http { status, code, message, .. } => {
                if let Some(retryable) = code.as_deref().and_then(business_code_retryable) {
                    return retryable;
                }
                let text = format!("{} {message}", code.as_deref().unwrap_or("")).to_ascii_lowercase();
                if ["insufficient_quota", "quota", "balance", "billing", "credit"].iter().any(|w| text.contains(w)) {
                    return false;
                }
                *status == 529 || DEFAULT_RETRY_STATUSES.contains(status)
            }
            // An error sent in the middle of an answer has no status, only its text.
            Self::Stream(message) => {
                let m = message.to_ascii_lowercase();
                ["interrupted the generation (finish_reason", "ended without any output", "provider returned error", "overloaded", "server error", "server_error", "temporarily", "unavailable", "try again", "timed out", "timeout", "rate limit", "rate_limit"]
                    .iter()
                    .any(|w| m.contains(w))
                    && !["quota", "balance", "billing", "credit"].iter().any(|w| m.contains(w))
            }
            _ => false,
        }
    }

    /// Whether retrying the same request could succeed (only used before the first byte).
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Http { status, code, .. } => match code.as_deref().and_then(business_code_retryable) {
                Some(decision) => decision,
                None => DEFAULT_RETRY_STATUSES.contains(status),
            },
            Self::Network(_) => true,
            Self::Stream(msg) => msg == GARBLED_OUTPUT_MESSAGE || msg == GARBLED_REPETITION_MESSAGE,
            Self::IdleTimeout | Self::Decode(_) | Self::Cancelled | Self::Config(_) => false,
        }
    }

    /// True for DeepSeek's garbled-output quirk or a degenerative repetition loop: discard the
    /// partial answer and retry the same request once with thinking disabled.
    pub fn should_retry_without_thinking(&self) -> bool {
        matches!(self, Self::Stream(msg) if msg == GARBLED_OUTPUT_MESSAGE || msg == GARBLED_REPETITION_MESSAGE)
    }

    /// True specifically when the model leaks an internal `<ds_safety>` tag.
    pub fn is_garbled_output(&self) -> bool {
        matches!(self, Self::Stream(msg) if msg == GARBLED_OUTPUT_MESSAGE)
    }

    /// True specifically when the model entered a degenerative repetition loop.
    pub fn is_garbled_repetition(&self) -> bool {
        matches!(self, Self::Stream(msg) if msg == GARBLED_REPETITION_MESSAGE)
    }

    /// Provider-specific error code, when the provider sent one (GLM business code, OpenRouter
    /// numeric code...).
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Http { code, .. } => code.as_deref(),
            _ => None,
        }
    }

    /// HTTP status, when the error came from a non-2xx response.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// The same error with its server-supplied text made safe to show, store and log: `secrets`
    /// are masked and control characters become visible escapes (see `redact::scrub_remote_text`).
    /// Messages this crate writes itself (`Network`, `Config`, ...) carry no server text and stay
    /// as they are.
    pub(crate) fn scrubbed(self, secrets: &[String]) -> Self {
        use crate::redact::scrub_remote_text as scrub;
        match self {
            Self::Http { status, code, message, retry_after } => Self::Http {
                status,
                code: code.map(|c| scrub(&c, secrets)),
                message: scrub(&message, secrets),
                retry_after,
            },
            Self::Decode(m) => Self::Decode(scrub(&m, secrets)),
            // Plain-ASCII markers such as `GARBLED_OUTPUT_MESSAGE` come out unchanged.
            Self::Stream(m) => Self::Stream(scrub(&m, secrets)),
            other => other,
        }
    }

    /// The server rejected the prompt as longer than the model's context window. The daemon
    /// compacts the history and retries, so this must not match anything else: a rate limit
    /// ("too many tokens per minute", any HTTP 429) or a `max_tokens` above the model's output
    /// limit is not an overflow. Structured codes count; otherwise the message must talk about
    /// the context or the prompt's length.
    pub fn is_context_overflow(&self) -> bool {
        let (status, code, msg) = match self {
            Self::Http { status, code, message, .. } => (Some(*status), code.as_deref(), message.as_str()),
            Self::Stream(message) => (None, None, message.as_str()),
            _ => return false,
        };
        if status == Some(429) {
            return false;
        }
        if matches!(
            code,
            Some(
                "1261"
                    | "context_length_exceeded"
                    | "model_context_window_exceeded"
                    | "string_above_max_length"
                    | "exceed_context_size_error"
            )
        ) {
            return true;
        }
        let m = msg.to_ascii_lowercase();
        if ["rate limit", "rate_limit", "per minute", "per day", "tokens per min", "tpm", "quota"].iter().any(|w| m.contains(w)) {
            return false;
        }
        m.contains("context length")
            || m.contains("context window")
            || m.contains("context_length_exceeded")
            || m.contains("context_window_exceeded")
            || m.contains("maximum context")
            || m.contains("prompt too long")
            || m.contains("prompt is too long")
            || m.contains("prompt exceeds")
            || m.contains("input is too long")
            || m.contains("reduce the length of the messages")
            || m.contains("exceeded model token limit")
            // llama.cpp: "the request exceeds the available context size"; xAI: "maximum prompt
            // length is N but the request contains M tokens".
            || m.contains("available context size")
            || m.contains("maximum prompt length")
            || (m.contains("input token") && m.contains("exceed"))
    }
}

/// `Some(retryable)` when `code` is a known GLM business code, `None` otherwise.
pub(crate) fn business_code_retryable(code: &str) -> Option<bool> {
    if GLM_RETRYABLE_CODES.contains(&code) {
        Some(true)
    } else if GLM_TERMINAL_CODES.contains(&code) {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_provider_that_is_down_for_now_is_an_outage() {
        let http = |status, code: Option<&str>, message: &str| ProviderError::Http { status, code: code.map(Into::into), message: message.into(), retry_after: None };
        for e in [
            ProviderError::Network("refused".into()),
            ProviderError::IdleTimeout,
            http(503, None, "try later"),
            http(529, None, "overloaded"),
            http(429, None, "slow down"),
            http(429, Some("1302"), "too many requests"),
            ProviderError::Stream("the provider interrupted the generation (finish_reason insufficient_system_resource)".into()),
            ProviderError::Stream("Provider returned error (code 502)".into()),
            ProviderError::Stream("The engine is currently overloaded".into()),
        ] {
            assert!(e.is_outage(), "{e}");
        }
        for e in [
            http(400, None, "bad request"),
            http(500, None, "the request exceeds the available context size"),
            http(401, None, "wrong key"),
            http(402, None, "Insufficient Balance"),
            http(429, Some("insufficient_quota"), "You exceeded your current quota"),
            http(429, Some(GLM_TERMINAL_CODES[0]), "account locked"),
            ProviderError::Config("no key".into()),
            ProviderError::Cancelled,
            ProviderError::Stream(GARBLED_OUTPUT_MESSAGE.into()),
            ProviderError::Stream(GARBLED_REPETITION_MESSAGE.into()),
            ProviderError::Stream("invalid tool schema".into()),
            ProviderError::Stream("the conversation no longer fits the model's context window (finish_reason model_context_window_exceeded)".into()),
        ] {
            assert!(!e.is_outage(), "{e}");
        }
    }

    fn http(status: u16, code: Option<&str>) -> ProviderError {
        ProviderError::Http { status, code: code.map(str::to_owned), message: "m".into(), retry_after: None }
    }

    #[test]
    fn retryable_statuses() {
        for s in [408, 429, 500, 502, 503, 504] {
            assert!(http(s, None).is_retryable(), "{s}");
        }
        for s in [400, 401, 402, 403, 404, 405, 413, 422] {
            assert!(!http(s, None).is_retryable(), "{s}");
        }
    }

    #[test]
    fn glm_business_code_beats_http_status() {
        assert!(http(429, Some("1302")).is_retryable());
        assert!(http(429, Some("1305")).is_retryable());
        assert!(!http(429, Some("1308")).is_retryable());
        assert!(!http(429, Some("1310")).is_retryable());
        assert!(!http(429, Some("1113")).is_retryable());
        assert!(http(500, Some("1234")).is_retryable());
        // Unknown codes fall back to the status.
        assert!(http(503, Some("invalid_request_error")).is_retryable());
        assert!(!http(400, Some("invalid_request_error")).is_retryable());
    }

    #[test]
    fn other_variants() {
        assert!(ProviderError::Network("x".into()).is_retryable());
        assert!(!ProviderError::IdleTimeout.is_retryable());
        assert!(!ProviderError::Cancelled.is_retryable());
        assert!(!ProviderError::Config("x".into()).is_retryable());
        assert!(!ProviderError::Decode("x".into()).is_retryable());
        assert!(!ProviderError::Stream("boom".into()).is_retryable());
        let g = ProviderError::Stream(GARBLED_OUTPUT_MESSAGE.into());
        assert!(g.is_retryable());
        assert!(g.should_retry_without_thinking());
        assert!(!ProviderError::Stream("boom".into()).should_retry_without_thinking());
    }

    #[test]
    fn context_overflow_detection() {
        assert!(http(400, Some("1261")).is_context_overflow());
        let e = ProviderError::Http {
            status: 400,
            code: None,
            message: "This model's maximum context length is 131072 tokens".into(),
            retry_after: None,
        };
        assert!(e.is_context_overflow());
        assert!(!http(400, None).is_context_overflow());

        let msg = |status: u16, m: &str| ProviderError::Http { status, code: None, message: m.into(), retry_after: None };
        let stream = |m: &str| ProviderError::Stream(m.into());
        for overflow in [
            msg(400, "This model's maximum context length is 131072 tokens. However, you requested 140000 tokens. Please reduce the length of the messages or completion."),
            msg(400, "prompt is too long: 210000 tokens > 200000 maximum"),
            msg(400, "Prompt exceeds max length"),
            msg(400, "The input token count (1200000) exceeds the maximum number of tokens allowed (1048576)."),
            msg(400, "Invalid request: Your request exceeded model token limit: 131072"),
            msg(400, "This endpoint's maximum context length is 65536 tokens"),
            stream("the conversation no longer fits the model's context window (finish_reason model_context_window_exceeded)"),
            ProviderError::Http { status: 400, code: Some("context_length_exceeded".into()), message: "m".into(), retry_after: None },
            msg(400, "the request exceeds the available context size, try increasing it"),
            msg(400, "This model's maximum prompt length is 131072 but the request contains 140000 tokens."),
            ProviderError::Http { status: 400, code: Some("exceed_context_size_error".into()), message: "m".into(), retry_after: None },
        ] {
            assert!(overflow.is_context_overflow(), "{overflow}");
        }
        for other in [
            // Rate limits talk about tokens too.
            msg(429, "Rate limit reached for deepseek-flash: too many tokens, limit exceeded"),
            msg(429, "Request too large: context length exceeded the TPM limit"),
            stream("Rate limit exceeded: too many tokens per minute"),
            msg(400, "You exceeded your current quota of tokens"),
            // An output limit is not the context.
            msg(400, "max_tokens must be less than or equal to 8192"),
            msg(400, "max_tokens (100000) exceeds the model's maximum output tokens (65536)"),
            msg(400, "too many tokens in max_completion_tokens"),
            msg(400, "Token limit for this API key exceeded"),
            stream("boom"),
        ] {
            assert!(!other.is_context_overflow(), "{other}");
        }
    }
}
