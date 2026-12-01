//! Provider health for `list_providers` and the `provider_status` event: connectivity and latency
//! from real requests and `test_provider`, rate limits from 429 answers (`Retry-After`), the last
//! error (redacted). The static half (profile, key, model count) comes from the configuration and
//! the registry when a status is built.

use crate::settings::redact_error;
use codado_core::now_ms;
use codado_core::protocol::{ProviderErrorInfo, ProviderStatus};
use codado_provider::ProviderError;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// How long a provider counts as rate limited after a 429 without a `Retry-After`.
const DEFAULT_RATE_LIMIT: Duration = Duration::from_secs(30);

/// The live half of a provider's status.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Live {
    pub connected: Option<bool>,
    pub latency_ms: Option<u64>,
    pub rate_limited_until: Option<i64>,
    pub last_error: Option<ProviderErrorInfo>,
}

#[derive(Default)]
struct Entry {
    live: Live,
    /// What the last `provider_status` event said.
    published: Option<ProviderStatus>,
}

#[derive(Default)]
pub(crate) struct Health {
    entries: Mutex<HashMap<String, Entry>>,
}

impl Health {
    fn with<T>(&self, id: &str, f: impl FnOnce(&mut Entry) -> T) -> T {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        f(map.entry(id.to_owned()).or_default())
    }

    pub fn live(&self, id: &str) -> Live {
        self.with(id, |e| e.live.clone())
    }

    /// A request went through (first byte after `latency_ms`, when known).
    pub fn success(&self, id: &str, latency_ms: Option<u64>) {
        self.with(id, |e| {
            e.live.connected = Some(true);
            if latency_ms.is_some() {
                e.live.latency_ms = latency_ms;
            }
            e.live.rate_limited_until = None;
        });
    }

    /// The provider's connection changed (`update_provider`): nothing learned about the old one
    /// (connectivity, latency, a rate limit, the last error) applies any more.
    pub fn reset(&self, id: &str) {
        self.with(id, |e| e.live = Live::default());
    }

    /// The provider asked to wait (429) until `until` (ms since the epoch).
    pub fn rate_limited(&self, id: &str, until: i64) {
        self.with(id, |e| {
            e.live.rate_limited_until = Some(until);
            e.live.connected = Some(true);
        });
    }

    /// A failure with a class of its own (`timeout`, `no_api_key`...).
    pub fn failure(&self, id: &str, code: &str, message: &str, connected: Option<bool>) {
        self.with(id, |e| {
            e.live.last_error = Some(ProviderErrorInfo { code: code.to_owned(), message: message.to_owned(), at: now_ms() });
            if connected.is_some() {
                e.live.connected = connected;
            }
        });
    }

    /// A failed request (cancellations are not failures). `key` is masked in the message.
    pub fn record_error(&self, id: &str, err: &ProviderError, key: Option<&str>) {
        let (code, connected) = match err {
            ProviderError::Cancelled => return,
            ProviderError::Http { status, retry_after, .. } => {
                if *status == 429 {
                    let wait = retry_after.unwrap_or(DEFAULT_RATE_LIMIT);
                    let until = now_ms().saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX));
                    self.rate_limited(id, until);
                }
                let connected = match status {
                    401 | 403 | 404 => Some(false),
                    s if *s >= 500 => Some(false),
                    _ => Some(true),
                };
                (status.to_string(), connected)
            }
            ProviderError::Network(_) => ("network".to_owned(), Some(false)),
            ProviderError::IdleTimeout => ("timeout".to_owned(), Some(false)),
            ProviderError::Decode(_) => ("decode".to_owned(), None),
            ProviderError::Stream(_) => ("stream".to_owned(), None),
            ProviderError::Config(_) => ("config".to_owned(), Some(false)),
        };
        self.failure(id, &code, &redact_error(err, key), connected);
    }

    /// Whether `status` differs from what was last announced for its provider enough to announce
    /// it (latency only when it moved by more than 100 ms and 25 %); remembers it when it does.
    pub fn should_publish(&self, status: &ProviderStatus) -> bool {
        self.with(&status.id, |e| {
            let changed = match &e.published {
                None => true,
                Some(old) => {
                    let mut a = old.clone();
                    let mut b = status.clone();
                    let latency_moved = match (a.latency_ms, b.latency_ms) {
                        (Some(x), Some(y)) => {
                            let d = x.abs_diff(y);
                            d > 100 && d * 4 > x.max(y)
                        }
                        (x, y) => x != y,
                    };
                    a.latency_ms = None;
                    b.latency_ms = None;
                    a != b || latency_moved
                }
            };
            if changed {
                e.published = Some(status.clone());
            }
            changed
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(id: &str, live: &Live, models: u32) -> ProviderStatus {
        ProviderStatus {
            id: id.into(),
            profile: "deepseek".into(),
            has_api_key: true,
            connected: live.connected,
            latency_ms: live.latency_ms,
            rate_limited_until: live.rate_limited_until,
            last_error: live.last_error.clone(),
            models,
        }
    }

    #[test]
    fn errors_are_classified_and_redacted() {
        let h = Health::default();
        assert_eq!(h.live("p"), Live::default());
        h.record_error("p", &ProviderError::Http { status: 401, code: None, message: "bad key sk-secret-1234".into(), retry_after: None }, Some("sk-secret-1234"));
        let l = h.live("p");
        assert_eq!(l.connected, Some(false));
        let e = l.last_error.unwrap();
        assert_eq!(e.code, "401");
        assert!(!e.message.contains("sk-secret-1234"), "{}", e.message);
        h.record_error("p", &ProviderError::Http { status: 429, code: None, message: "slow down".into(), retry_after: Some(Duration::from_secs(120)) }, None);
        let l = h.live("p");
        let until = l.rate_limited_until.unwrap();
        assert!(until > now_ms() + 100_000 && until <= now_ms() + 120_000, "{until}");
        assert_eq!(l.last_error.unwrap().code, "429");
        // Cancellation is not a failure; success clears the rate limit and keeps the last error.
        h.record_error("p", &ProviderError::Cancelled, None);
        h.success("p", Some(250));
        let l = h.live("p");
        assert_eq!((l.connected, l.latency_ms, l.rate_limited_until), (Some(true), Some(250), None));
        assert!(l.last_error.is_some());
        h.record_error("q", &ProviderError::Network("connection refused".into()), None);
        assert_eq!(h.live("q").last_error.unwrap().code, "network");
    }

    #[test]
    fn small_latency_changes_are_not_announced() {
        let h = Health::default();
        h.success("p", Some(400));
        assert!(h.should_publish(&status("p", &h.live("p"), 3)));
        assert!(!h.should_publish(&status("p", &h.live("p"), 3)), "nothing changed");
        h.success("p", Some(450));
        assert!(!h.should_publish(&status("p", &h.live("p"), 3)), "50 ms is noise");
        h.success("p", Some(1200));
        assert!(h.should_publish(&status("p", &h.live("p"), 3)));
        assert!(h.should_publish(&status("p", &h.live("p"), 4)), "model count changed");
    }
}
