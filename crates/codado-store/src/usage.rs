//! Spend totals for the desktop status bar ("today", "since you left"), computed from the message
//! headers. `messages.created_at` (a virtual column over the header JSON, schema v2) is indexed,
//! so a summary reads only the messages in its time range.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{Result, SqlCtx};

/// Spend and outcomes since a point in time (see [`crate::Store::usage_summary`]).
///
/// - Spend comes from `Message.usage` of every message created at or after `since`: `cost_usd`
///   when the provider reported one, else 0 (catalog prices are not applied here; the daemon puts
///   any cost it wants counted into `usage.cost_usd`). Negative values count as 0. Estimated usage
///   (`usage.estimated`, requests stopped or cut off before the provider reported their usage)
///   counts like any other and is also summed apart in `estimated_usd`.
/// - The provider is the part of `Message.model` before the first `/` (`"unknown"` when a
///   message with usage has no model).
/// - `by_day` uses the local time zone of the machine running the store.
/// - Outcomes look at each session's latest assistant message in the range that ended a turn
///   (has a `finish` other than `tool_calls`): `error` (or an `error` text) counts the session as
///   failed, `aborted` (stopped by the user) as neither, anything else as finished.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub total_usd: f64,
    /// Highest spend first, then by name.
    pub by_provider: Vec<ProviderUsage>,
    /// Oldest day first; only days with at least one message that has usage.
    pub by_day: Vec<DayUsage>,
    pub sessions_finished: u64,
    pub sessions_failed: u64,
    /// The part of `total_usd` from estimated usage (`usage.estimated`).
    #[serde(default)]
    pub estimated_usd: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub provider: String,
    pub usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DayUsage {
    /// `YYYY-MM-DD` in the local time zone of the machine running the store.
    pub day: String,
    pub usd: f64,
}

/// Spend per (provider, local day). `h` holds the headers in the range; an unreadable header
/// reads as NULL (skipped) instead of failing the summary with "malformed JSON". Messages of a
/// deleted session whose rows are still being purged (see `purge`) do not count, as before; the
/// unary `+` keeps the planner on `messages_by_created` (only the range is read).
pub(crate) const SPEND: &str = "WITH h AS (
    SELECT created_at, CASE WHEN json_valid(data) THEN data END AS data
    FROM messages WHERE created_at >= ?1 AND +session_id IN (SELECT id FROM sessions)
), u AS (
    SELECT created_at, json_extract(data, '$.model') AS model, json_extract(data, '$.usage') AS usage
    FROM h WHERE json_type(data, '$.usage') = 'object'
)
SELECT COALESCE(NULLIF(substr(model, 1, instr(model, '/') - 1), ''), 'unknown') AS provider,
       date(created_at / 1000, 'unixepoch', 'localtime') AS day,
       TOTAL(MAX(0, COALESCE(json_extract(usage, '$.cost_usd'), 0))),
       TOTAL(MAX(0, COALESCE(json_extract(usage, '$.input_tokens'), 0))),
       TOTAL(MAX(0, COALESCE(json_extract(usage, '$.output_tokens'), 0))),
       TOTAL(MAX(0, COALESCE(json_extract(usage, '$.cache_read_tokens'), 0))),
       TOTAL(CASE WHEN json_extract(usage, '$.estimated') = 1
                  THEN MAX(0, COALESCE(json_extract(usage, '$.cost_usd'), 0)) ELSE 0 END)
FROM u
GROUP BY provider, day";

/// Sessions finished and failed: the latest turn-ending assistant message of each session.
pub(crate) const OUTCOMES: &str = "WITH h AS (
    SELECT session_id, seq, created_at, CASE WHEN json_valid(data) THEN data END AS data
    FROM messages WHERE created_at >= ?1 AND +session_id IN (SELECT id FROM sessions)
), ends AS (
    SELECT json_extract(data, '$.finish') AS finish,
           IFNULL(json_type(data, '$.error') = 'text', 0) AS has_error,
           ROW_NUMBER() OVER (PARTITION BY session_id ORDER BY created_at DESC, seq DESC) AS rn
    FROM h
    WHERE json_extract(data, '$.role') = 'assistant'
      AND json_type(data, '$.finish') = 'text'
      AND json_extract(data, '$.finish') <> 'tool_calls'
)
SELECT COUNT(*) FILTER (WHERE finish NOT IN ('error', 'aborted') AND NOT has_error),
       COUNT(*) FILTER (WHERE finish = 'error' OR (finish <> 'aborted' AND has_error))
FROM ends WHERE rn = 1";

/// A float total of a count column as a count (NaN and negatives as 0).
fn count(v: f64) -> u64 {
    if v.is_finite() && v > 0.0 { v as u64 } else { 0 }
}

pub(crate) fn usage_summary(conn: &Connection, since_ms: i64) -> Result<UsageSummary> {
    // One snapshot for both queries.
    let tx = conn.unchecked_transaction().ctx("begin read")?;
    let mut providers: BTreeMap<String, ProviderUsage> = BTreeMap::new();
    let mut days: BTreeMap<String, f64> = BTreeMap::new();
    let mut estimated_usd = 0.0;
    {
        let mut stmt = tx.prepare_cached(SPEND).ctx("usage summary")?;
        let mut rows = stmt.query([since_ms]).ctx("usage summary")?;
        while let Some(row) = rows.next().ctx("usage summary")? {
            let provider: String = row.get(0).ctx("usage summary")?;
            let day: Option<String> = row.get(1).ctx("usage summary")?;
            let usd: f64 = row.get(2).ctx("usage summary")?;
            let usd = if usd.is_finite() { usd } else { 0.0 };
            let p = providers
                .entry(provider.clone())
                .or_insert_with(|| ProviderUsage { provider, ..ProviderUsage::default() });
            p.usd += usd;
            p.input_tokens += count(row.get(3).ctx("usage summary")?);
            p.output_tokens += count(row.get(4).ctx("usage summary")?);
            p.cache_read_tokens += count(row.get(5).ctx("usage summary")?);
            let estimated: f64 = row.get(6).ctx("usage summary")?;
            if estimated.is_finite() && estimated > 0.0 {
                estimated_usd += estimated;
            }
            if let Some(day) = day {
                *days.entry(day).or_default() += usd;
            }
        }
    }
    let (sessions_finished, sessions_failed) = {
        let mut stmt = tx.prepare_cached(OUTCOMES).ctx("usage outcomes")?;
        stmt.query_row([since_ms], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).ctx("usage outcomes")?
    };
    tx.commit().ctx("end read")?;
    let mut by_provider: Vec<ProviderUsage> = providers.into_values().collect();
    by_provider.sort_by(|a, b| b.usd.total_cmp(&a.usd).then_with(|| a.provider.cmp(&b.provider)));
    Ok(UsageSummary {
        total_usd: by_provider.iter().map(|p| p.usd).sum(),
        by_provider,
        by_day: days.into_iter().map(|(day, usd)| DayUsage { day, usd }).collect(),
        sessions_finished: u64::try_from(sessions_finished).unwrap_or(0),
        sessions_failed: u64::try_from(sessions_failed).unwrap_or(0),
        estimated_usd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(conn: &Connection, sql: &str) -> String {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([0i64], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap()
            .join(" | ")
    }

    #[test]
    fn summaries_read_only_the_messages_in_range() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::migrate(&mut conn).unwrap();
        for sql in [SPEND, OUTCOMES] {
            let plan = plan(&conn, sql);
            assert!(plan.contains("USING INDEX messages_by_created"), "{plan}");
            assert!(!plan.contains("SCAN messages"), "{plan}");
        }
    }

    #[test]
    fn counts_saturate_at_zero() {
        assert_eq!(count(f64::NAN), 0);
        assert_eq!(count(-3.0), 0);
        assert_eq!(count(42.0), 42);
    }
}
