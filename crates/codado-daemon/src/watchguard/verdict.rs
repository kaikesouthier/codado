//! Reading the judging model's answer: one JSON object `{verdict, reason, nudge}`, found even
//! inside a code fence or after a preamble, with the usual spellings of each verdict accepted.
//! Everything that leaves this module is plain, bounded text.

use codado_core::protocol::WatchVerdict;
use serde_json::Value;

/// At most this many characters of the model's reason are kept (one line).
pub(crate) const REASON_MAX_CHARS: usize = 300;
/// At most this many characters of a nudge are sent to the agent.
pub(crate) const NUDGE_MAX_CHARS: usize = 600;

/// What the judging model decided.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Decision {
    pub verdict: WatchVerdict,
    pub reason: String,
    /// What to tell the agent (stuck or drifting); empty when the model gave none.
    pub nudge: String,
}

/// Parses the model's answer. `Err` says why nothing usable was found (no verdict at all).
pub(crate) fn parse_decision(text: &str) -> Result<Decision, String> {
    if let Some(obj) = json_object(text) {
        let field = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or("");
        let verdict = verdict_from(field("verdict"));
        if verdict != WatchVerdict::Unknown {
            return Ok(Decision { verdict, reason: one_line(field("reason"), REASON_MAX_CHARS), nudge: clean_nudge(field("nudge")) });
        }
        if !field("verdict").is_empty() {
            return Err(format!("unknown verdict `{}`", one_line(field("verdict"), 40)));
        }
    }
    // No JSON: a `verdict: stuck` line still counts.
    for line in text.lines() {
        let l = line.trim().trim_start_matches(['-', '*', '#', ' ']).to_ascii_lowercase();
        if let Some(rest) = l.strip_prefix("verdict") {
            let word = rest.trim_start_matches([':', '=', ' ', '"', '*']).split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == ' ')).next().unwrap_or("");
            let verdict = verdict_from(word);
            if verdict != WatchVerdict::Unknown {
                return Ok(Decision { verdict, reason: String::new(), nudge: String::new() });
            }
        }
    }
    Err("the answer has no verdict".to_owned())
}

/// The first JSON object in the text that parses (code fences and prose around it are ignored).
fn json_object(text: &str) -> Option<serde_json::Map<String, Value>> {
    let mut from = 0;
    while let Some(start) = text[from..].find('{').map(|i| from + i) {
        // The longest candidate first: the object may contain braces in its strings.
        let mut end = text.len();
        while let Some(close) = text[start..end].rfind('}').map(|i| start + i) {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text[start..=close]) {
                return Some(m);
            }
            end = close;
        }
        from = start + 1;
    }
    None
}

fn verdict_from(word: &str) -> WatchVerdict {
    let w: String = word
        .trim()
        .chars()
        .map(|c| if c == '-' || c == ' ' { '_' } else { c.to_ascii_lowercase() })
        .collect();
    match w.trim_matches('_') {
        "on_track" | "ontrack" | "ok" | "progressing" | "working" | "in_progress" => WatchVerdict::OnTrack,
        "stuck" | "idle" | "stalled" | "stopped" | "stuck_or_idle" => WatchVerdict::Stuck,
        "drifting" | "drift" | "off_track" | "offtrack" => WatchVerdict::Drifting,
        "done" | "complete" | "completed" | "finished" | "met" => WatchVerdict::Done,
        "needs_user" | "needs_you" | "need_user" | "blocked" | "needs_input" | "user" => WatchVerdict::NeedsUser,
        _ => WatchVerdict::Unknown,
    }
}

/// Whether a character may appear in text the watchguard stores or sends: no control characters
/// (but `\n` where allowed), no bidi overrides or zero-width characters.
fn plain(c: char, newline: bool) -> bool {
    if c == '\n' {
        return newline;
    }
    !(c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}' | '\u{FEFF}'))
}

/// One line of plain text, at most `max` characters (`…` where cut).
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|&c| plain(c, false)).collect();
    cut(&flat.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// A nudge: plain text with line breaks kept (at most one blank line in a row), at most
/// [`NUDGE_MAX_CHARS`] characters.
pub(crate) fn clean_nudge(text: &str) -> String {
    let kept: String = text.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|&c| plain(c, true)).collect();
    let mut lines: Vec<String> = Vec::new();
    for line in kept.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() && lines.last().is_none_or(String::is_empty) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    cut(&lines.join("\n"), NUDGE_MAX_CHARS)
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(text: &str) -> WatchVerdict {
        parse_decision(text).map(|d| d.verdict).unwrap_or(WatchVerdict::Unknown)
    }

    #[test]
    fn a_plain_json_answer() {
        let d = parse_decision(r#"{"verdict": "stuck", "reason": "It stopped after the first failure.", "nudge": "Run the tests again and fix the remaining failure."}"#).unwrap();
        assert_eq!(d.verdict, WatchVerdict::Stuck);
        assert_eq!(d.reason, "It stopped after the first failure.");
        assert_eq!(d.nudge, "Run the tests again and fix the remaining failure.");
    }

    #[test]
    fn json_inside_fences_or_prose() {
        let fenced = "```json\n{\"verdict\":\"done\",\"reason\":\"All green.\",\"nudge\":\"\"}\n```";
        assert_eq!(verdict(fenced), WatchVerdict::Done);
        let prose = "Looking at the digest, here is my answer:\n{\"verdict\": \"on_track\", \"reason\": \"Still editing {retry.rs}.\"}\nThat's it.";
        let d = parse_decision(prose).unwrap();
        assert_eq!((d.verdict, d.reason.as_str(), d.nudge.as_str()), (WatchVerdict::OnTrack, "Still editing {retry.rs}.", ""));
        // A brace in the preamble does not hide the object after it.
        assert_eq!(verdict("Note {this}: {\"verdict\": \"drifting\"}"), WatchVerdict::Drifting);
    }

    #[test]
    fn verdict_spellings() {
        for (word, v) in [
            ("on_track", WatchVerdict::OnTrack),
            ("On track", WatchVerdict::OnTrack),
            ("on-track", WatchVerdict::OnTrack),
            ("STUCK", WatchVerdict::Stuck),
            ("idle", WatchVerdict::Stuck),
            ("stuck_or_idle", WatchVerdict::Stuck),
            ("drifting", WatchVerdict::Drifting),
            ("off-track", WatchVerdict::Drifting),
            ("done", WatchVerdict::Done),
            ("completed", WatchVerdict::Done),
            ("needs_user", WatchVerdict::NeedsUser),
            ("needs you", WatchVerdict::NeedsUser),
            ("blocked", WatchVerdict::NeedsUser),
        ] {
            assert_eq!(verdict(&format!(r#"{{"verdict": "{word}"}}"#)), v, "{word}");
        }
    }

    #[test]
    fn a_verdict_line_without_json() {
        assert_eq!(verdict("Verdict: needs_user\nReason: it asked which database to use"), WatchVerdict::NeedsUser);
        assert_eq!(verdict("**verdict** = done"), WatchVerdict::Done);
        assert_eq!(verdict("- verdict: \"stuck\""), WatchVerdict::Stuck);
    }

    #[test]
    fn unusable_answers_are_errors() {
        assert!(parse_decision("").is_err());
        assert!(parse_decision("I think it is going fine overall.").is_err());
        assert!(parse_decision(r#"{"reason": "no verdict here"}"#).is_err());
        let e = parse_decision(r#"{"verdict": "excellent"}"#).unwrap_err();
        assert!(e.contains("unknown verdict `excellent`"), "{e}");
        assert!(parse_decision("{not json").is_err());
    }

    #[test]
    fn reason_and_nudge_are_plain_and_bounded() {
        let hostile = "Fix it\u{202e}now\u{200b}\x1b[31m red\r\n\r\n\r\n\tthen\u{0007} test";
        let d = parse_decision(&serde_json::json!({ "verdict": "stuck", "reason": hostile, "nudge": hostile }).to_string()).unwrap();
        assert_eq!(d.reason, "Fix itnow[31m red then test");
        assert_eq!(d.nudge, "Fix itnow[31m red\n\nthen test");
        let long = "word ".repeat(400);
        let d = parse_decision(&serde_json::json!({ "verdict": "drifting", "reason": long, "nudge": long }).to_string()).unwrap();
        assert_eq!(d.reason.chars().count(), REASON_MAX_CHARS);
        assert!(d.reason.ends_with('…'));
        assert_eq!(d.nudge.chars().count(), NUDGE_MAX_CHARS);
        // Non-string fields are ignored, not errors.
        let d = parse_decision(r#"{"verdict": "stuck", "reason": 42, "nudge": null}"#).unwrap();
        assert_eq!((d.reason.as_str(), d.nudge.as_str()), ("", ""));
    }
}
