//! Re-syncing an open session from a `get_session` snapshot.
//!
//! codado-client hands a response and the session's events to the app on separate channels and
//! keeps forwarding events while the response travels, so by the time a snapshot is applied the
//! app may already have shown events the daemon sent after taking it. Resetting to the bare
//! snapshot would lose them (a lost delta leaves a gap, a lost `message_started` hides a whole
//! reply, a lost `permission_requested` leaves a turn waiting for an answer nobody can give).
//!
//! `Client::get_session_synced` says where the snapshot sits in the event stream: number every
//! `ClientEvent` the client delivers 1, 2, 3 … (every variant counts, and the count goes on across
//! reconnects); events `1..=stream_pos` are reflected in the snapshot, later ones are not. So from
//! the moment the app asks for a snapshot it keeps that session's events with their positions
//! ([`SyncLog`]), and the snapshot becomes the session plus the logged events after `stream_pos`,
//! replayed in order. An event up to `stream_pos` that arrives only after the snapshot was applied
//! is skipped. Nothing is guessed: if the bounded log no longer reaches back to `stream_pos`, the
//! app shows the bare snapshot and asks for another one, and a snapshot older than one already
//! applied is dropped.
//!
//! While a snapshot is in flight the session's events are held back from its transcript, not just
//! logged. The daemon does not send events a snapshot already reflects, so the events right after
//! a response skip whatever only that snapshot holds; until the app has the snapshot (it travels
//! separately and may wait while the runtime is busy) such an event would land on the old
//! transcript with a gap before it. If the request fails, the held events are shown then.

use codado_core::protocol::{Event, SessionSnapshot};
use codado_core::state::SessionView;
use codado_core::SessionStatus;
use std::collections::VecDeque;

/// Most events one session's log keeps. When more arrive while a snapshot is in flight the oldest
/// are dropped, and a snapshot that needed them is fetched again.
pub(super) const MAX_LOGGED: usize = 20_000;

/// What a synced snapshot means for the session.
pub(super) enum Synced {
    /// The session as it is now: the snapshot plus the logged events after it (`replayed`, in
    /// order).
    Current { snapshot: SessionSnapshot, replayed: Vec<Event> },
    /// The log no longer reaches back to the snapshot: show it as it is and fetch another.
    Gap(SessionSnapshot),
    /// Older than a snapshot already applied: nothing to do.
    Stale,
}

/// One session's events, with their stream positions, since its oldest unanswered snapshot
/// request; and the position of the last snapshot applied.
#[derive(Default)]
pub(super) struct SyncLog {
    /// Snapshot requests (open or refresh) still in flight.
    outstanding: u32,
    /// While `outstanding > 0`: the log holds every event of the session after this position.
    complete_after: u64,
    events: VecDeque<(u64, Event)>,
    /// Stream position of the newest snapshot applied (0: none). Events up to it are in the
    /// transcript already.
    synced_at: u64,
    /// While `outstanding > 0`: the transcript shows every event of the session up to this
    /// position; the logged ones after it are held back.
    shown_until: u64,
}

impl SyncLog {
    /// A snapshot of the session was requested; `received` is the stream position of the last
    /// event received. The snapshot will sit at that position or later, so the log starts there.
    pub(super) fn begin(&mut self, received: u64) {
        if self.outstanding == 0 {
            self.events = VecDeque::new();
            self.complete_after = received;
            self.shown_until = received;
        }
        self.outstanding += 1;
    }

    /// A snapshot is in flight: the session's events wait for it instead of reaching the
    /// transcript.
    pub(super) fn holding(&self) -> bool {
        self.outstanding > 0
    }

    /// Keeps the session's event at `position` while a snapshot is in flight.
    pub(super) fn record(&mut self, position: u64, event: &Event) {
        if self.outstanding == 0 {
            return;
        }
        if self.events.len() >= MAX_LOGGED
            && let Some((dropped, _)) = self.events.pop_front()
        {
            self.complete_after = dropped;
        }
        self.events.push_back((position, event.clone()));
    }

    /// The event at `position` is reflected in a snapshot already applied (it reached the app
    /// after that snapshot): applying it again would repeat it.
    pub(super) fn covers(&self, position: u64) -> bool {
        position <= self.synced_at
    }

    /// A requested snapshot arrived. `stream_pos` is its place in the event stream and
    /// `received` the position of the last event the app received.
    pub(super) fn finish(&mut self, snapshot: SessionSnapshot, stream_pos: u64, received: u64) -> Synced {
        let synced = if stream_pos < self.synced_at {
            Synced::Stale
        } else {
            // Nothing after the snapshot was received yet, or the log holds all of it.
            let reaches = stream_pos >= received || (self.outstanding > 0 && self.complete_after <= stream_pos);
            self.synced_at = stream_pos;
            // The transcript becomes this snapshot, plus every event received after it, or
            // (without a complete log) the bare snapshot: either way nothing up to now is held.
            self.shown_until = self.shown_until.max(received);
            if reaches {
                let replayed: Vec<Event> =
                    self.events.iter().filter(|(p, _)| *p > stream_pos).map(|(_, e)| e.clone()).collect();
                Synced::Current { snapshot: replay(snapshot, &replayed), replayed }
            } else {
                Synced::Gap(snapshot)
            }
        };
        // A request still in flight is answered at this position or later (an earlier answer is
        // stale), so the events up to here are no longer needed.
        while self.events.front().is_some_and(|(p, _)| *p <= self.synced_at) {
            self.events.pop_front();
        }
        self.complete_after = self.complete_after.max(self.synced_at);
        self.end();
        synced
    }

    /// A requested snapshot will not arrive (the request failed). Once none is in flight any
    /// more, returns the held events, in order, for the transcript.
    pub(super) fn abandon(&mut self) -> Vec<Event> {
        let shown = self.shown_until;
        let held = if self.outstanding <= 1 {
            self.events.iter().filter(|(p, _)| *p > shown).map(|(_, e)| e.clone()).collect()
        } else {
            Vec::new()
        };
        self.end();
        held
    }

    /// A requested snapshot came without a stream position and is shown as it is, as if it
    /// reflected every event received so far (`received`).
    pub(super) fn shown_as_is(&mut self, received: u64) {
        self.shown_until = self.shown_until.max(received);
        self.end();
    }

    #[cfg(test)]
    pub(super) fn in_flight(&self) -> bool {
        self.outstanding > 0
    }

    fn end(&mut self) {
        self.outstanding = self.outstanding.saturating_sub(1);
        if self.outstanding == 0 {
            self.events = VecDeque::new();
        }
    }
}

/// `snapshot` with this session's `events` applied on top in stream order, as live handling
/// applies them.
fn replay(snapshot: SessionSnapshot, events: &[Event]) -> SessionSnapshot {
    if events.is_empty() {
        return snapshot;
    }
    let context = snapshot.context;
    let mut view = SessionView::from_snapshot(snapshot);
    for event in events {
        view.apply(event);
        // As when applied live: a finished turn has nothing left to approve.
        if let Event::SessionStatus { session_id, status: SessionStatus::Idle | SessionStatus::Error } = event
            && *session_id == view.session.id
        {
            view.pending_permissions.clear();
        }
    }
    SessionSnapshot { session: view.session, messages: view.messages, pending_permissions: view.pending_permissions, context }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::protocol::Delta;
    use codado_core::{
        FinishReason, Message, MessageId, Part, PermissionDecision, PermissionRequest, RequestId, Session, SessionId,
        UsageTotals,
    };
    use serde_json::json;

    const SID: &str = "ses_r";

    fn sid() -> SessionId {
        SessionId::from(SID)
    }

    fn message(id: &str, seq: u64, role: &str, parts: serde_json::Value) -> Message {
        serde_json::from_value(json!({"id": id, "session_id": SID, "seq": seq, "role": role, "created_at": 0, "parts": parts}))
            .expect("message")
    }

    /// An idle session with one user message.
    fn base() -> SessionSnapshot {
        let session: Session = serde_json::from_value(json!({
            "id": SID, "title": "t", "cwd": ".", "model": "mock/model", "created_at": 1, "updated_at": 1
        }))
        .expect("session");
        let hi = message("msg_u", 0, "user", json!([{"type": "text", "text": "hi"}]));
        SessionSnapshot { session, messages: vec![hi], pending_permissions: vec![], context: None }
    }

    fn text(t: &str) -> Part {
        Part::Text { text: t.into() }
    }

    fn reasoning(t: &str, ms: Option<u64>) -> Part {
        Part::Reasoning { text: t.into(), duration_ms: ms }
    }

    fn tool(call: &str, name: &str, input: &str, state: &str, output: Option<&str>) -> Part {
        let output = output.map(|o| json!({"content": o}));
        serde_json::from_value(json!({"type": "tool_call", "call_id": call, "name": name, "input": input, "state": state, "output": output}))
            .expect("tool part")
    }

    fn request(id: &str) -> PermissionRequest {
        serde_json::from_value(json!({
            "id": id, "session_id": SID, "message_id": "msg_c", "call_id": "c2", "tool": "shell", "title": "ls", "created_at": 5
        }))
        .expect("request")
    }

    fn status(status: SessionStatus) -> Event {
        Event::SessionStatus { session_id: sid(), status }
    }

    fn started(id: &str, seq: u64, role: &str, parts: serde_json::Value) -> Event {
        Event::MessageStarted { session_id: sid(), message: message(id, seq, role, parts) }
    }

    fn part_started(m: &str, index: u32, part: Part) -> Event {
        Event::PartStarted { session_id: sid(), message_id: MessageId::from(m), index, part }
    }

    fn part_updated(m: &str, index: u32, part: Part) -> Event {
        Event::PartUpdated { session_id: sid(), message_id: MessageId::from(m), index, part }
    }

    fn delta(m: &str, index: u32, delta: Delta) -> Event {
        Event::PartDelta { session_id: sid(), message_id: MessageId::from(m), index, delta }
    }

    fn finished(m: &str, finish: FinishReason) -> Event {
        Event::MessageFinished { session_id: sid(), message_id: MessageId::from(m), usage: None, finish: Some(finish), error: None, finished_at: None }
    }

    /// A turn with reasoning, text, and a tool call that waits for permission and streams its
    /// output, a second reply, then a new turn whose reply is reset mid-stream (as the daemon does
    /// for garbled output) and stops at a permission request. Text repeats itself across delta
    /// boundaries ("ab", "ab", "ab"), which no suffix rule could place.
    fn script() -> Vec<Event> {
        let (a, b, c) = ("msg_a", "msg_b", "msg_c");
        let path = "{\"path\":\"a.txt\"}";
        vec![
            status(SessionStatus::Running),
            started(a, 1, "assistant", json!([])),
            part_started(a, 0, reasoning("", None)),
            delta(a, 0, Delta::Reasoning("Let me ".into())),
            delta(a, 0, Delta::Reasoning("think about ".into())),
            delta(a, 0, Delta::Reasoning("the request.".into())),
            part_updated(a, 0, reasoning("Let me think about the request.", Some(1200))),
            part_started(a, 1, text("")),
            delta(a, 1, Delta::Text("ab".into())),
            delta(a, 1, Delta::Text("ab".into())),
            delta(a, 1, Delta::Text("ab".into())),
            delta(a, 1, Delta::Text(" - I will write the file.".into())),
            part_started(a, 2, tool("c1", "write", "", "streaming", None)),
            delta(a, 2, Delta::ToolInput("{\"path\":".into())),
            delta(a, 2, Delta::ToolInput("\"a.txt\"}".into())),
            part_updated(a, 2, tool("c1", "write", path, "awaiting_permission", None)),
            status(SessionStatus::AwaitingPermission),
            Event::PermissionRequested { session_id: sid(), request: request("req_1") },
            Event::PermissionResolved { session_id: sid(), request_id: RequestId::from("req_1"), decision: PermissionDecision::AllowOnce },
            status(SessionStatus::Running),
            part_updated(a, 2, tool("c1", "write", path, "running", None)),
            delta(a, 2, Delta::ToolOutput("line\n".into())),
            delta(a, 2, Delta::ToolOutput("line\n".into())),
            part_updated(a, 2, tool("c1", "write", path, "completed", Some("line\nline\n"))),
            finished(a, FinishReason::ToolCalls),
            Event::UsageUpdated { session_id: sid(), totals: UsageTotals { output_tokens: 42, requests: 1, ..UsageTotals::default() }, context: None },
            started(b, 2, "assistant", json!([])),
            part_started(b, 0, text("")),
            delta(b, 0, Delta::Text("All ".into())),
            delta(b, 0, Delta::Text("done.".into())),
            finished(b, FinishReason::Stop),
            status(SessionStatus::Idle),
            status(SessionStatus::Running),
            started("msg_u2", 3, "user", json!([{"type": "text", "text": "again"}])),
            started(c, 4, "assistant", json!([])),
            part_started(c, 0, tool("c2", "shell", "", "streaming", None)),
            delta(c, 0, Delta::ToolInput("{\"comm".into())),
            started(c, 4, "assistant", json!([])),
            part_started(c, 0, tool("c2", "shell", "", "streaming", None)),
            delta(c, 0, Delta::ToolInput("{\"command\":".into())),
            delta(c, 0, Delta::ToolInput("\"ls\"}".into())),
            part_updated(c, 0, tool("c2", "shell", "{\"command\":\"ls\"}", "awaiting_permission", None)),
            status(SessionStatus::AwaitingPermission),
            Event::PermissionRequested { session_id: sid(), request: request("req_2") },
        ]
    }

    /// The session after applying `events` one by one as they arrive, the way the app does.
    fn applied(base: &SessionSnapshot, events: &[Event]) -> SessionSnapshot {
        let mut view = SessionView::from_snapshot(base.clone());
        for e in events {
            view.apply(e);
            if matches!(e, Event::SessionStatus { status: SessionStatus::Idle | SessionStatus::Error, .. }) {
                view.pending_permissions.clear();
            }
        }
        SessionSnapshot { session: view.session, messages: view.messages, pending_permissions: view.pending_permissions, context: base.context }
    }

    /// A log that began after `start` events and holds events `start+1..=end` (positions as in
    /// the stream: event `i` of the script sits at position `i + 1`).
    fn logged(events: &[Event], start: usize, end: usize) -> SyncLog {
        let mut log = SyncLog::default();
        log.begin(start as u64);
        for (i, e) in events.iter().enumerate().take(end).skip(start) {
            log.record(i as u64 + 1, e);
        }
        log
    }

    /// Wherever the daemon took the snapshot after the request, and whenever its response is
    /// handled, snapshot + log is exactly the live state.
    #[test]
    fn replay_equals_the_live_state_wherever_the_snapshot_falls() {
        let base = base();
        let events = script();
        for end in 0..=events.len() {
            let live = applied(&base, &events[..end]);
            for cut in 0..=end {
                let snapshot = applied(&base, &events[..cut]);
                for start in 0..=cut {
                    let mut log = logged(&events, start, end);
                    match log.finish(snapshot.clone(), cut as u64, end as u64) {
                        Synced::Current { snapshot: merged, .. } => {
                            assert_eq!(merged, live, "log from {start} to {end}, snapshot taken after {cut} events")
                        }
                        _ => panic!("log from {start} to {end}, snapshot at {cut}: the log reaches back to the snapshot"),
                    }
                }
            }
        }
    }

    /// A response may overtake events it already reflects: they are skipped when they arrive.
    #[test]
    fn events_the_applied_snapshot_reflects_are_covered() {
        let events = script();
        let mut log = logged(&events, 3, 3);
        let Synced::Current { snapshot: merged, .. } = log.finish(applied(&base(), &events[..6]), 6, 3) else { panic!("nothing to replay") };
        assert_eq!(merged, applied(&base(), &events[..6]));
        assert!((4..=6).all(|p| log.covers(p)) && !log.covers(7));
    }

    #[test]
    fn a_log_that_does_not_reach_back_is_a_gap() {
        let events = script();
        // Requested after 5 events, but the snapshot claims position 3 (it was not requested).
        let mut log = logged(&events, 5, 8);
        assert!(matches!(log.finish(base(), 3, 8), Synced::Gap(_)));
        // Nothing requested at all.
        let mut log = SyncLog::default();
        assert!(matches!(log.finish(base(), 3, 8), Synced::Gap(_)));
        assert!(matches!(log.finish(base(), 8, 8), Synced::Current { .. }), "nothing came after it");
    }

    #[test]
    fn the_log_drops_its_oldest_events_beyond_the_cap() {
        let mut log = SyncLog::default();
        log.begin(10);
        let ev = status(SessionStatus::Running);
        for p in 11..=(10 + MAX_LOGGED as u64 + 5) {
            log.record(p, &ev);
        }
        assert_eq!(log.events.len(), MAX_LOGGED);
        assert_eq!(log.complete_after, 15, "events 11..=15 were dropped");
        log.begin(10 + MAX_LOGGED as u64 + 5);
        assert!(matches!(log.finish(base(), 14, 10 + MAX_LOGGED as u64 + 5), Synced::Gap(_)));
        assert!(matches!(log.finish(base(), 15, 10 + MAX_LOGGED as u64 + 5), Synced::Current { .. }));
    }

    #[test]
    fn an_older_snapshot_arriving_late_is_stale() {
        let events = script();
        let mut log = logged(&events, 0, 0);
        log.begin(0);
        for (i, e) in events.iter().enumerate().take(10) {
            log.record(i as u64 + 1, e);
        }
        assert!(matches!(log.finish(applied(&base(), &events[..7]), 7, 10), Synced::Current { .. }));
        assert!(matches!(log.finish(applied(&base(), &events[..4]), 4, 10), Synced::Stale));
        assert!(!log.in_flight() && log.events.is_empty());
    }

    #[test]
    fn sync_log_keeps_events_until_the_last_snapshot_arrives() {
        let mut log = SyncLog::default();
        log.record(1, &status(SessionStatus::Running));
        assert!(log.events.is_empty(), "nothing is kept while no snapshot is in flight");
        log.begin(1);
        log.begin(1);
        log.record(2, &status(SessionStatus::Idle));
        log.record(3, &status(SessionStatus::Running));
        let Synced::Current { snapshot: first, replayed } = log.finish(base(), 2, 3) else { panic!("the log reaches back") };
        assert_eq!(first.session.status, SessionStatus::Running, "only the event after the snapshot is replayed");
        assert_eq!(replayed, vec![status(SessionStatus::Running)]);
        assert_eq!(log.events.len(), 1, "the second request still needs the events after the first snapshot");
        assert!(log.holding(), "the second request is still in flight");
        let Synced::Current { snapshot: second, .. } = log.finish(base(), 3, 3) else { panic!("the log reaches back") };
        assert_eq!(second, base(), "the snapshot reflects every event received");
        assert!(log.events.is_empty() && !log.in_flight() && !log.holding());
        log.begin(3);
        log.record(4, &status(SessionStatus::Running));
        log.abandon();
        assert!(log.events.is_empty() && !log.in_flight());
    }

    /// Events held while snapshots were in flight reach the transcript when the last request
    /// fails, except those an applied snapshot (and its replay) already showed.
    #[test]
    fn a_failed_request_releases_the_events_not_shown_yet() {
        let events = script();
        let mut log = SyncLog::default();
        log.begin(0);
        log.begin(0);
        for (i, e) in events.iter().enumerate().take(4) {
            log.record(i as u64 + 1, e);
        }
        assert!(log.abandon().is_empty(), "another request is still in flight");
        assert!(log.holding());
        for (i, e) in events.iter().enumerate().take(6).skip(4) {
            log.record(i as u64 + 1, e);
        }
        assert_eq!(log.abandon(), events[..6].to_vec());
        assert!(!log.holding() && log.events.is_empty());

        // A snapshot applied meanwhile showed events 1..=6 (snapshot at 3 + replay of 4..=6).
        log.begin(0);
        log.begin(0);
        for (i, e) in events.iter().enumerate().take(6) {
            log.record(i as u64 + 1, e);
        }
        assert!(matches!(log.finish(applied(&base(), &events[..3]), 3, 6), Synced::Current { .. }));
        for (i, e) in events.iter().enumerate().take(9).skip(6) {
            log.record(i as u64 + 1, e);
        }
        assert_eq!(log.abandon(), events[6..9].to_vec());
    }

    #[test]
    fn a_snapshot_shown_as_is_counts_as_showing_everything_received() {
        let events = script();
        let mut log = SyncLog::default();
        log.begin(0);
        log.begin(0);
        log.record(1, &events[0]);
        log.shown_as_is(1);
        log.record(2, &events[1]);
        assert_eq!(log.abandon(), vec![events[1].clone()]);
    }
}
