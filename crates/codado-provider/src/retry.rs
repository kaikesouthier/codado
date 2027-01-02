//! Backoff computation and `Retry-After` parsing.

use crate::profile::RetryClass;
use rand::RngExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A server asking us to wait longer than this gets its error surfaced instead of a silent wait.
pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

/// Parsed `Retry-After` values saturate here (one year): far beyond [`MAX_RETRY_AFTER`], so the
/// error is still surfaced, but small enough that a caller adding it to an `Instant` or
/// `SystemTime` can never overflow. Absurd remote values (`1e300`, year 99999999999999) must not
/// panic the task that parses them.
pub(crate) const RETRY_AFTER_LIMIT: Duration = Duration::from_secs(366 * 86_400);

/// Exponential backoff with full jitter: `random(0, min(cap, base * 2^(attempt-1)))`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub base: Duration,
    pub cap: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { base: Duration::from_millis(500), cap: Duration::from_secs(30) }
    }
}

impl Backoff {
    /// Upper bound of the jitter window for `attempt` (1-based).
    pub fn ceiling(&self, attempt: u32, class: RetryClass) -> Duration {
        let base = match class {
            // glm.md §7.4: an overloaded platform needs a longer pause than a rate limit.
            RetryClass::Overloaded => self.base.saturating_mul(4),
            RetryClass::RateLimited | RetryClass::Transient => self.base,
        };
        let exp = attempt.saturating_sub(1).min(20);
        base.saturating_mul(1u32 << exp).min(self.cap.max(base))
    }

    pub fn delay(&self, attempt: u32, class: RetryClass) -> Duration {
        let ceiling = self.ceiling(attempt, class);
        let ms = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
        if ms == 0 {
            return Duration::ZERO;
        }
        Duration::from_millis(rand::rng().random_range(0..=ms))
    }
}

/// `after` plus up to half of it (5 s at most): agents that a provider turned away together do not
/// all come back at the same moment, to be turned away together again.
pub(crate) fn spread(after: Duration) -> Duration {
    let most = (after / 2).min(Duration::from_secs(5)).as_millis();
    after + Duration::from_millis(rand::rng().random_range(0..=u64::try_from(most).unwrap_or(0)))
}

/// Parses `retry-after-ms` (OpenAI style) or `Retry-After` (delta-seconds or an HTTP date).
pub(crate) fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    if let Some(ms) = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        return Some(saturating_secs(ms / 1000.0));
    }
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    parse_retry_after_value(value, SystemTime::now())
}

pub(crate) fn parse_retry_after_value(value: &str, now: SystemTime) -> Option<Duration> {
    if let Ok(secs) = value.parse::<f64>() {
        return (secs.is_finite() && secs >= 0.0).then(|| saturating_secs(secs));
    }
    let at = parse_http_date(value)?;
    let now = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(Duration::from_secs(at.saturating_sub(now)).min(RETRY_AFTER_LIMIT))
}

/// Finite, non-negative seconds as a `Duration` capped at [`RETRY_AFTER_LIMIT`]
/// (`Duration::from_secs_f64` panics above `u64::MAX` seconds).
fn saturating_secs(secs: f64) -> Duration {
    Duration::try_from_secs_f64(secs).map_or(RETRY_AFTER_LIMIT, |d| d.min(RETRY_AFTER_LIMIT))
}

/// IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`), the only format servers send today. Its year
/// has exactly four digits; anything else is rejected rather than overflowing.
fn parse_http_date(s: &str) -> Option<u64> {
    let rest = s.split_once(", ").map_or(s, |(_, r)| r);
    let mut parts = rest.split_ascii_whitespace();
    let day: u64 = parts.next()?.parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year = parts.next()?;
    if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = year.parse().ok()?;
    let mut hms = parts.next()?.split(':');
    let h: u64 = hms.next()?.parse().ok()?;
    let m: u64 = hms.next()?.parse().ok()?;
    let sec: u64 = hms.next()?.parse().ok()?;
    if !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day as u32)?;
    days.checked_mul(86_400)?.checked_add(h * 3600 + m * 60 + sec)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm). `None` before the epoch or when the year
/// is too large to count in days (model expiration dates come from remote JSON).
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> Option<u64> {
    let y = if m <= 2 { y.checked_sub(1)? } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era.checked_mul(146_097)?.checked_add(doe)?.checked_sub(719_468)?;
    u64::try_from(days).ok()
}

/// Today's UTC date as `YYYY-MM-DD` (for comparing model expiration dates).
pub(crate) fn today_utc() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    civil_from_days((secs / 86_400) as i64)
}

pub(crate) fn civil_from_days(z: i64) -> String {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceiling_grows_and_caps() {
        let b = Backoff::default();
        assert_eq!(b.ceiling(1, RetryClass::Transient), Duration::from_millis(500));
        assert_eq!(b.ceiling(2, RetryClass::Transient), Duration::from_secs(1));
        assert_eq!(b.ceiling(4, RetryClass::RateLimited), Duration::from_secs(4));
        assert_eq!(b.ceiling(10, RetryClass::Transient), Duration::from_secs(30));
        assert_eq!(b.ceiling(u32::MAX, RetryClass::Transient), Duration::from_secs(30));
        assert_eq!(b.ceiling(1, RetryClass::Overloaded), Duration::from_secs(2));
    }

    #[test]
    fn delay_is_within_window() {
        let b = Backoff::default();
        for attempt in 1..8 {
            for _ in 0..50 {
                assert!(b.delay(attempt, RetryClass::Transient) <= b.ceiling(attempt, RetryClass::Transient));
            }
        }
        let zero = Backoff { base: Duration::ZERO, cap: Duration::ZERO };
        assert_eq!(zero.delay(3, RetryClass::Transient), Duration::ZERO);
    }

    #[test]
    fn a_requested_wait_is_never_shortened_and_spread_a_little() {
        assert_eq!(spread(Duration::ZERO), Duration::ZERO);
        for after in [1, 4, 30, 120].map(Duration::from_secs) {
            let waits: Vec<Duration> = (0..50).map(|_| spread(after)).collect();
            assert!(waits.iter().all(|w| *w >= after && *w <= after + (after / 2).min(Duration::from_secs(5))), "{waits:?}");
            assert!(waits.iter().any(|w| w != &waits[0]), "{after:?}");
        }
    }

    #[test]
    fn retry_after_seconds_and_dates() {
        let now = UNIX_EPOCH + Duration::from_secs(784_111_777); // Sun, 06 Nov 1994 08:49:37 GMT
        assert_eq!(parse_retry_after_value("7", now), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after_value("1.5", now), Some(Duration::from_millis(1500)));
        assert_eq!(parse_retry_after_value("-1", now), None);
        assert_eq!(parse_retry_after_value("Sun, 06 Nov 1994 08:49:47 GMT", now), Some(Duration::from_secs(10)));
        assert_eq!(parse_retry_after_value("Sun, 06 Nov 1994 08:49:00 GMT", now), Some(Duration::ZERO));
        assert_eq!(parse_retry_after_value("garbage", now), None);
    }

    #[test]
    fn absurd_retry_after_values_saturate_instead_of_panicking() {
        let now = UNIX_EPOCH + Duration::from_secs(784_111_777);
        // RFC 9110 delta-seconds has no upper bound; 1e20 s is above Duration::MAX.
        for v in ["99999999999999999999", "1e300", "1.7976931348623157e308"] {
            assert_eq!(parse_retry_after_value(v, now), Some(RETRY_AFTER_LIMIT), "{v}");
        }
        assert_eq!(parse_retry_after_value("inf", now), None);
        assert_eq!(parse_retry_after_value("NaN", now), None);
        // Far-future dates: a non-4-digit year is not an IMF-fixdate; year 9999 saturates.
        assert_eq!(parse_retry_after_value("Sun, 06 Nov 99999999999999 08:49:37 GMT", now), None);
        assert_eq!(parse_retry_after_value("Sun, 06 Nov 9223372036854775807 08:49:37 GMT", now), None);
        assert_eq!(parse_retry_after_value("Fri, 31 Dec 9999 23:59:59 GMT", now), Some(RETRY_AFTER_LIMIT));
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("retry-after-ms", "99999999999999999999999999".parse().unwrap());
        assert_eq!(parse_retry_after(&h), Some(RETRY_AFTER_LIMIT));
        h.insert("retry-after-ms", "1e30".parse().unwrap());
        assert_eq!(parse_retry_after(&h), Some(RETRY_AFTER_LIMIT));
        assert!(RETRY_AFTER_LIMIT > MAX_RETRY_AFTER, "saturated values are still surfaced, never waited out");
    }

    #[test]
    fn civil_days_never_overflow() {
        for y in [i64::MAX, i64::MIN, 99_999_999_999_999_999, -99_999_999_999_999_999] {
            for m in [1, 2, 3, 12] {
                // Must not panic (debug builds check arithmetic overflow).
                let _ = days_from_civil(y, m, 31);
            }
        }
        assert_eq!(days_from_civil(1969, 12, 31), None, "before the epoch");
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
    }

    #[test]
    fn retry_after_headers() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("retry-after", "3".parse().unwrap());
        assert_eq!(parse_retry_after(&h), Some(Duration::from_secs(3)));
        h.insert("retry-after-ms", "250".parse().unwrap());
        assert_eq!(parse_retry_after(&h), Some(Duration::from_millis(250)));
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), "1970-01-01");
        assert_eq!(days_from_civil(2026, 10, 18), Some(20_744));
        assert_eq!(civil_from_days(20_744), "2026-10-18");
        assert_eq!(civil_from_days(days_from_civil(2000, 2, 29).unwrap() as i64), "2000-02-29");
        assert_eq!(today_utc().len(), 10);
    }
}
