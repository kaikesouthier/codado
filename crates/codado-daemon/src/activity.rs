//! Live activity of a running session (`session_activity`): what it does now (thinking, writing
//! text, running a tool, waiting), how fast tokens arrive, which step of the turn it is on. Kept
//! in the session's state and sent at most once per second per running session (only when it
//! changed), plus one `idle` when the turn ends.

use codado_core::protocol::{ActivityKind, Event};
use codado_core::{SessionId, now_ms};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Shortest time between two activity events of one session.
pub(crate) const MIN_INTERVAL: Duration = Duration::from_secs(1);
/// How much earlier than [`MIN_INTERVAL`] a tick may come and still send. The ticker fires every
/// MIN_INTERVAL on schedule, but the previous event was stamped when its tick actually ran, a little
/// after its schedule: on a precise clock (Linux) the next tick then reads a few microseconds short
/// of a second and was skipped, so activity went out every two seconds and short states (Thinking
/// before the first text) were never sent.
const TICK_SLACK: Duration = Duration::from_millis(100);
/// The window `tokens_per_sec` is measured over.
const RATE_WINDOW: Duration = Duration::from_secs(1);
/// Characters per token, for the rate estimate (the TUI uses the same).
const CHARS_PER_TOKEN: f64 = 4.0;

/// The title of a `waiting` activity while an agent waits for a place among the running ones.
pub(crate) const FOR_A_PLACE: &str = "for a free place";

/// The title of a `waiting` activity while a request waits because its provider takes no more for
/// now (`crate::gate`), or is unavailable.
pub(crate) const FOR_THE_PROVIDER: &str = "for the provider";

#[derive(Clone, Debug, PartialEq)]
struct Payload {
    kind: ActivityKind,
    tool: Option<String>,
    title: Option<String>,
    tokens_per_sec: Option<f64>,
    step: u32,
    turn_started_at: Option<i64>,
    last_token_at: Option<i64>,
}

impl Payload {
    fn event(self, session_id: &SessionId) -> Event {
        Event::SessionActivity {
            session_id: session_id.clone(),
            kind: self.kind,
            tool: self.tool,
            title: self.title,
            tokens_per_sec: self.tokens_per_sec,
            step: self.step,
            turn_started_at: self.turn_started_at,
            last_token_at: self.last_token_at,
        }
    }
}

#[derive(Default)]
pub(crate) struct Activity {
    turn_started_at: Option<i64>,
    step: u32,
    kind: ActivityKind,
    tool: Option<String>,
    title: Option<String>,
    /// The model is writing a tool call's arguments (tokens stream, kind `tool`).
    writing_call: bool,
    last_token_at: Option<i64>,
    /// Characters streamed, by arrival, within the last [`RATE_WINDOW`].
    window: VecDeque<(Instant, usize)>,
    last_sent: Option<Payload>,
    last_sent_at: Option<Instant>,
}

impl Activity {
    pub fn turn_running(&self) -> bool {
        self.turn_started_at.is_some()
    }

    /// What the running turn does now (kind, tool, title); `None` when no turn runs. Read by the
    /// parent of an agent (`agent_read`).
    pub fn current(&self) -> Option<(ActivityKind, Option<String>, Option<String>)> {
        self.turn_running().then(|| (self.kind, self.tool.clone(), self.title.clone()))
    }

    pub fn start_turn(&mut self) {
        self.turn_started_at = Some(now_ms());
        self.step = 0;
        self.set(ActivityKind::Waiting, None, None);
        self.last_token_at = None;
        self.window.clear();
        self.last_sent = None;
    }

    /// A model request goes out.
    pub fn step_started(&mut self) {
        self.step += 1;
        self.set(ActivityKind::Waiting, None, None);
    }

    /// An agent's turn has not started: as many agents as may run are running.
    pub fn waiting_for_place(&mut self) {
        self.set(ActivityKind::Waiting, None, Some(FOR_A_PLACE.to_owned()));
    }

    /// The turn's request waits for the provider (`true`), or goes out.
    pub fn waiting_for_provider(&mut self, waits: bool) {
        self.set(ActivityKind::Waiting, None, waits.then(|| FOR_THE_PROVIDER.to_owned()));
    }

    fn set(&mut self, kind: ActivityKind, tool: Option<String>, title: Option<String>) {
        self.kind = kind;
        self.tool = tool;
        self.title = title;
        self.writing_call = false;
    }

    /// Reasoning or text streamed.
    pub fn streamed(&mut self, reasoning: bool, chars: usize) {
        let kind = if reasoning { ActivityKind::Thinking } else { ActivityKind::Text };
        if self.kind != kind || self.writing_call {
            self.set(kind, None, None);
        }
        self.token(chars);
    }

    /// Tool-call arguments streamed (the model is writing a call to `tool`).
    pub fn writing_call(&mut self, tool: &str, chars: usize) {
        if !self.writing_call || self.tool.as_deref() != Some(tool) {
            self.set(ActivityKind::Tool, (!tool.is_empty()).then(|| tool.to_owned()), None);
            self.writing_call = true;
        }
        self.token(chars);
    }

    fn token(&mut self, chars: usize) {
        self.last_token_at = Some(now_ms());
        self.window.push_back((Instant::now(), chars));
    }

    pub fn tool_running(&mut self, tool: &str, title: Option<String>) {
        self.set(ActivityKind::Tool, Some(tool.to_owned()), title);
    }

    pub fn waiting_for_permission(&mut self, tool: &str, title: &str) {
        self.set(ActivityKind::Waiting, Some(tool.to_owned()), Some(title.to_owned()));
    }

    fn rate(&mut self, now: Instant) -> Option<f64> {
        while self.window.front().is_some_and(|(t, _)| now.duration_since(*t) > RATE_WINDOW) {
            self.window.pop_front();
        }
        let streaming = matches!(self.kind, ActivityKind::Thinking | ActivityKind::Text) || self.writing_call;
        if !streaming {
            return None;
        }
        let chars: usize = self.window.iter().map(|(_, c)| c).sum();
        let tps = chars as f64 / CHARS_PER_TOKEN / RATE_WINDOW.as_secs_f64();
        Some((tps * 10.0).round() / 10.0)
    }

    fn payload(&mut self, now: Instant) -> Payload {
        Payload {
            kind: self.kind,
            tool: self.tool.clone(),
            title: self.title.clone(),
            tokens_per_sec: self.rate(now),
            step: self.step,
            turn_started_at: self.turn_started_at,
            last_token_at: self.last_token_at,
        }
    }

    /// The event to send now, if the turn runs, something changed since the last one and the last
    /// one is at least [`MIN_INTERVAL`] old.
    pub fn tick(&mut self, session_id: &SessionId, now: Instant) -> Option<Event> {
        if !self.turn_running() {
            return None;
        }
        if self.last_sent_at.is_some_and(|t| now.duration_since(t) + TICK_SLACK < MIN_INTERVAL) {
            return None;
        }
        let p = self.payload(now);
        if self.last_sent.as_ref() == Some(&p) {
            return None;
        }
        self.last_sent = Some(p.clone());
        self.last_sent_at = Some(now);
        Some(p.event(session_id))
    }

    /// The turn ended: the `idle` event (only when a turn was running), and a clean state.
    pub fn end_turn(&mut self, session_id: &SessionId) -> Option<Event> {
        self.turn_started_at.take()?;
        let p = Payload {
            kind: ActivityKind::Idle,
            tool: None,
            title: None,
            tokens_per_sec: None,
            step: self.step,
            turn_started_at: None,
            last_token_at: self.last_token_at,
        };
        self.set(ActivityKind::Idle, None, None);
        self.window.clear();
        self.last_sent = Some(p.clone());
        self.last_sent_at = Some(Instant::now());
        Some(p.event(session_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(ev: &Event) -> (ActivityKind, Option<String>, Option<f64>, u32) {
        match ev {
            Event::SessionActivity { kind, tool, tokens_per_sec, step, .. } => (*kind, tool.clone(), *tokens_per_sec, *step),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn activity_is_rate_limited_and_sent_only_on_change() {
        let sid = SessionId::from("ses_1");
        let mut a = Activity::default();
        let t0 = Instant::now();
        assert!(a.tick(&sid, t0).is_none(), "no turn, no activity");
        assert!(a.end_turn(&sid).is_none(), "no idle without a turn");
        a.start_turn();
        a.step_started();
        let ev = a.tick(&sid, t0).unwrap();
        assert_eq!(fields(&ev), (ActivityKind::Waiting, None, None, 1));
        let Event::SessionActivity { turn_started_at, .. } = &ev else { unreachable!() };
        assert!(turn_started_at.is_some());
        // Within a second nothing more is sent, whatever changes.
        a.streamed(true, 400);
        assert!(a.tick(&sid, t0 + Duration::from_millis(500)).is_none());
        let ev = a.tick(&sid, Instant::now().max(t0 + MIN_INTERVAL)).unwrap();
        let (kind, _, tps, _) = fields(&ev);
        assert_eq!(kind, ActivityKind::Thinking);
        assert!(tps.is_some(), "a rate while reasoning streams: {tps:?}");
        // Unchanged state is not sent again.
        a.tool_running("shell", Some("cargo test".into()));
        let t2 = Instant::now() + MIN_INTERVAL * 2;
        let ev = a.tick(&sid, t2).unwrap();
        assert_eq!(fields(&ev), (ActivityKind::Tool, Some("shell".into()), None, 1));
        assert!(a.tick(&sid, t2 + MIN_INTERVAL * 2).is_none());
        a.waiting_for_permission("write", "Write src/a.rs");
        let ev = a.tick(&sid, t2 + MIN_INTERVAL * 3).unwrap();
        assert_eq!(fields(&ev).0, ActivityKind::Waiting);
        // The end of the turn is always announced, and only once.
        let idle = a.end_turn(&sid).unwrap();
        assert_eq!(fields(&idle).0, ActivityKind::Idle);
        assert!(a.end_turn(&sid).is_none());
        assert!(a.tick(&sid, t2 + MIN_INTERVAL * 10).is_none());
    }

    #[test]
    fn a_tick_a_hair_short_of_a_second_still_sends() {
        let sid = SessionId::from("ses_1");
        let mut a = Activity::default();
        a.start_turn();
        a.step_started();
        let t0 = Instant::now();
        assert!(a.tick(&sid, t0).is_some());
        a.streamed(true, 400);
        // The next scheduled tick, measured against when the previous one actually ran.
        let ev = a.tick(&sid, t0 + MIN_INTERVAL - Duration::from_micros(40)).expect("sent on the next tick");
        assert_eq!(fields(&ev).0, ActivityKind::Thinking);
        // Well inside the second it still waits.
        a.tool_running("shell", None);
        assert!(a.tick(&sid, t0 + MIN_INTERVAL + Duration::from_millis(500)).is_none());
    }

    #[test]
    fn writing_a_tool_call_counts_tokens() {
        let sid = SessionId::from("ses_1");
        let mut a = Activity::default();
        a.start_turn();
        a.step_started();
        a.writing_call("edit", 40);
        let ev = a.tick(&sid, Instant::now()).unwrap();
        let (kind, tool, tps, _) = fields(&ev);
        assert_eq!((kind, tool.as_deref()), (ActivityKind::Tool, Some("edit")));
        assert_eq!(tps, Some(10.0));
    }
}
