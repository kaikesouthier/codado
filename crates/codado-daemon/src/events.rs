//! Event fan-out and per-part delta coalescing.

use axum::extract::ws::Utf8Bytes;
use codado_core::protocol::{Delta, Event};
use codado_core::{MessageId, SessionId};
use serde::Serialize;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

/// Room for bursts from many concurrently streaming sessions before a slow client lags.
pub(crate) const BUS_CAPACITY: usize = 65_536;

/// One emitted event, shared by every WebSocket client. The JSON frame is built at most once.
pub(crate) struct WireEvent {
    /// Global emission sequence number (per-session order is strictly increasing).
    pub seq: u64,
    pub event: Event,
    frame: OnceLock<Utf8Bytes>,
}

#[derive(Serialize)]
struct EventFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    event: &'a Event,
}

impl WireEvent {
    pub fn frame(&self) -> Utf8Bytes {
        self.frame
            .get_or_init(|| {
                let json = serde_json::to_string(&EventFrame { kind: "event", event: &self.event })
                    .unwrap_or_else(|e| {
                        tracing::error!("cannot serialize event: {e}");
                        r#"{"type":"event","event":{"type":"unknown"}}"#.to_owned()
                    });
                Utf8Bytes::from(json)
            })
            .clone()
    }
}

#[derive(Clone)]
pub(crate) struct EventBus {
    inner: Arc<BusInner>,
}

struct BusInner {
    wire: broadcast::Sender<Arc<WireEvent>>,
    public: broadcast::Sender<Event>,
    seq: AtomicU64,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (wire, _) = broadcast::channel(capacity);
        let (public, _) = broadcast::channel(capacity);
        Self { inner: Arc::new(BusInner { wire, public, seq: AtomicU64::new(0) }) }
    }

    /// Broadcasts an event. Callers emitting session events hold that session's state lock, which
    /// is what makes per-session order strict.
    pub fn emit(&self, event: Event) -> u64 {
        let seq = self.inner.seq.fetch_add(1, Ordering::SeqCst) + 1;
        if self.inner.public.receiver_count() > 0 {
            let _ = self.inner.public.send(event.clone());
        }
        let _ = self.inner.wire.send(Arc::new(WireEvent { seq, event, frame: OnceLock::new() }));
        seq
    }

    /// Sequence number of the most recently emitted event.
    pub fn current_seq(&self) -> u64 {
        self.inner.seq.load(Ordering::SeqCst)
    }

    pub fn subscribe_wire(&self) -> broadcast::Receiver<Arc<WireEvent>> {
        self.inner.wire.subscribe()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.public.subscribe()
    }
}

struct PendingDelta {
    session_id: SessionId,
    message_id: MessageId,
    index: u32,
    delta: Delta,
    deadline: Instant,
}

/// A leading- and trailing-edge throttle for the deltas of one session: the first delta of every
/// part goes out immediately, and so does any delta that comes at least `flush_every` after the
/// previous one went out (at normal model speeds, every token: no added latency). Deltas that
/// come faster are merged and go out one window after the previous emission (the deadline is
/// based on that emission, not on the delta's arrival), or earlier when anything else is emitted
/// for the session. So the event rate stays at about one per `flush_every`, and no delta waits
/// longer than one window, whether or not the timer wakes on time.
pub(crate) struct Coalescer {
    flush_every: Duration,
    pending: Option<PendingDelta>,
    started: HashSet<(MessageId, u32)>,
    /// When a delta last went out.
    last_emit: Option<Instant>,
}

impl Coalescer {
    pub fn new(flush_every: Duration) -> Self {
        Self { flush_every, pending: None, started: HashSet::new(), last_emit: None }
    }

    /// Adds a delta; returns the events to emit now, in order.
    pub fn push(
        &mut self,
        session_id: &SessionId,
        message_id: &MessageId,
        index: u32,
        delta: Delta,
        now: Instant,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        if delta.is_empty() {
            return out;
        }
        if let Some(p) = &mut self.pending
            && p.message_id == *message_id
            && p.index == index
            && p.delta.try_merge(&delta)
        {
            // Overdue (the timer has not fired yet): out with it now.
            let due = p.deadline <= now;
            if due {
                out.extend(self.flush_at(now));
            }
            return out;
        }
        out.extend(self.flush_at(now));
        let key = (message_id.clone(), index);
        let idle = self.last_emit.is_none_or(|t| now >= t + self.flush_every);
        if self.flush_every.is_zero() || !self.started.contains(&key) || idle {
            self.started.insert(key);
            self.last_emit = Some(now);
            out.push(Event::PartDelta { session_id: session_id.clone(), message_id: message_id.clone(), index, delta });
        } else {
            let last = self.last_emit.unwrap_or(now);
            self.pending = Some(PendingDelta {
                session_id: session_id.clone(),
                message_id: message_id.clone(),
                index,
                delta,
                deadline: last + self.flush_every,
            });
        }
        out
    }

    /// Sends the pending delta now (anything else is about to be emitted for the session).
    pub fn flush(&mut self) -> Option<Event> {
        self.flush_at(Instant::now())
    }

    fn flush_at(&mut self, now: Instant) -> Option<Event> {
        let p = self.pending.take()?;
        self.last_emit = Some(now);
        Some(Event::PartDelta { session_id: p.session_id, message_id: p.message_id, index: p.index, delta: p.delta })
    }

    pub fn flush_due(&mut self, now: Instant) -> Option<Event> {
        match &self.pending {
            Some(p) if p.deadline <= now => self.flush_at(now),
            _ => None,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|p| p.deadline)
    }

    /// Forgets the parts of a finished message (their first-delta bookkeeping).
    pub fn end_message(&mut self, message_id: &MessageId) {
        self.started.retain(|(m, _)| m != message_id);
    }

    /// Forgets one finished part (tool output can stream after its message finished).
    pub fn end_part(&mut self, message_id: &MessageId, index: u32) {
        self.started.remove(&(message_id.clone(), index));
    }

    #[cfg(test)]
    pub fn tracked_parts(&self) -> usize {
        self.started.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> (SessionId, MessageId) {
        (SessionId::from("ses_1"), MessageId::from("msg_1"))
    }

    fn text_of(ev: &Event) -> (u32, String) {
        match ev {
            Event::PartDelta { index, delta: Delta::Text(t) | Delta::Reasoning(t) | Delta::ToolOutput(t), .. } => {
                (*index, t.clone())
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn first_delta_immediate_then_batched_until_deadline() {
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(ms(16));
        let out = c.push(&s, &m, 0, Delta::Text("a".into()), t0);
        assert_eq!(out.iter().map(text_of).collect::<Vec<_>>(), vec![(0, "a".into())]);
        assert!(c.push(&s, &m, 0, Delta::Text("b".into()), t0).is_empty());
        assert!(c.push(&s, &m, 0, Delta::Text("c".into()), t0 + ms(5)).is_empty());
        assert_eq!(c.deadline(), Some(t0 + ms(16)));
        assert!(c.flush_due(t0 + ms(15)).is_none());
        let ev = c.flush_due(t0 + ms(16)).unwrap();
        assert_eq!(text_of(&ev), (0, "bc".into()));
        assert!(c.deadline().is_none());
        // A delta a whole window after the last emission goes out at once.
        let out = c.push(&s, &m, 0, Delta::Text("d".into()), t0 + ms(40));
        assert_eq!(out.iter().map(text_of).collect::<Vec<_>>(), vec![(0, "d".into())]);
        assert!(c.deadline().is_none());
    }

    #[test]
    fn slow_deltas_are_never_held() {
        // 30-60 tokens per second: more than one window apart, each token goes out on arrival.
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(ms(16));
        for (i, at) in [0u64, 20, 40, 61, 77, 100].into_iter().enumerate() {
            let out = c.push(&s, &m, 0, Delta::Text(format!("t{i}")), t0 + ms(at));
            assert_eq!(out.iter().map(text_of).collect::<Vec<_>>(), vec![(0, format!("t{i}"))], "token {i} at {at} ms");
            assert!(c.deadline().is_none());
        }
    }

    #[test]
    fn a_burst_after_an_emission_waits_one_window_from_that_emission() {
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(ms(16));
        assert_eq!(c.push(&s, &m, 0, Delta::Text("a".into()), t0).len(), 1);
        assert!(c.push(&s, &m, 0, Delta::Text("b".into()), t0 + ms(3)).is_empty());
        assert!(c.push(&s, &m, 0, Delta::Text("c".into()), t0 + ms(9)).is_empty());
        // The deadline counts from the emission of "a", not from the arrival of "b".
        assert_eq!(c.deadline(), Some(t0 + ms(16)));
        assert_eq!(text_of(&c.flush_due(t0 + ms(16)).unwrap()), (0, "bc".into()));
        // The flush counts as an emission: the next burst is held until one window after it.
        assert!(c.push(&s, &m, 0, Delta::Text("d".into()), t0 + ms(20)).is_empty());
        assert_eq!(c.deadline(), Some(t0 + ms(32)));
        // At high rates the event rate stays capped at one per window.
        let mut events = 2;
        for i in 0..300u64 {
            let now = t0 + ms(20) + Duration::from_micros(3_333 * i);
            events += c.push(&s, &m, 0, Delta::Text("x".into()), now).len();
            events += usize::from(c.flush_due(now).is_some());
        }
        assert!((60..=70).contains(&events), "about one event per 16 ms over 1 s: {events}");
    }

    #[test]
    fn a_merge_after_an_overdue_deadline_flushes_at_once() {
        // The timer woke late (Windows ticks are about 15.6 ms): the next delta takes the
        // merged batch out instead of waiting for it.
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(ms(16));
        c.push(&s, &m, 0, Delta::Reasoning("a".into()), t0);
        assert!(c.push(&s, &m, 0, Delta::Reasoning("b".into()), t0 + ms(3)).is_empty());
        let out = c.push(&s, &m, 0, Delta::Reasoning("c".into()), t0 + ms(20));
        assert_eq!(out.iter().map(text_of).collect::<Vec<_>>(), vec![(0, "bc".into())]);
        assert!(c.deadline().is_none());
        // ... and that counts as the last emission.
        assert!(c.push(&s, &m, 0, Delta::Reasoning("d".into()), t0 + ms(25)).is_empty());
        assert_eq!(c.deadline(), Some(t0 + ms(36)));
    }

    #[test]
    fn other_part_or_kind_flushes_pending_in_order() {
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(Duration::from_millis(16));
        c.push(&s, &m, 0, Delta::Reasoning("r1".into()), t0);
        assert!(c.push(&s, &m, 0, Delta::Reasoning("r2".into()), t0).is_empty());
        let out = c.push(&s, &m, 1, Delta::Text("t1".into()), t0);
        assert_eq!(out.iter().map(text_of).collect::<Vec<_>>(), vec![(0, "r2".into()), (1, "t1".into())]);
        // Same part, different kind: never merged.
        c.push(&s, &m, 1, Delta::Text("t2".into()), t0);
        let out = c.push(&s, &m, 1, Delta::ToolOutput("o".into()), t0);
        assert_eq!(out.iter().map(text_of).collect::<Vec<_>>(), vec![(1, "t2".into())]);
        assert_eq!(text_of(&c.flush().unwrap()), (1, "o".into()));
        assert!(c.flush().is_none());
    }

    #[test]
    fn zero_interval_disables_batching_and_empty_deltas_are_dropped() {
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(Duration::ZERO);
        for t in ["a", "b", "c"] {
            assert_eq!(c.push(&s, &m, 0, Delta::Text(t.into()), t0).len(), 1);
        }
        assert!(c.push(&s, &m, 0, Delta::Text(String::new()), t0).is_empty());
        assert!(c.deadline().is_none());
    }

    #[test]
    fn end_part_forgets_only_that_part() {
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(Duration::from_millis(16));
        c.push(&s, &m, 0, Delta::Text("a".into()), t0);
        c.push(&s, &m, 1, Delta::ToolOutput("b".into()), t0);
        assert_eq!(c.tracked_parts(), 2);
        c.end_part(&m, 1);
        assert_eq!(c.tracked_parts(), 1);
    }

    #[test]
    fn end_message_resets_first_delta_tracking() {
        let (s, m) = ids();
        let t0 = Instant::now();
        let mut c = Coalescer::new(Duration::from_millis(16));
        c.push(&s, &m, 0, Delta::Text("a".into()), t0);
        assert!(c.push(&s, &m, 0, Delta::Text("b".into()), t0).is_empty());
        c.flush();
        c.end_message(&m);
        assert_eq!(c.push(&s, &m, 0, Delta::Text("c".into()), t0).len(), 1);
    }

    #[test]
    fn wire_event_frame_is_serialized_once_and_matches_protocol() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe_wire();
        let seq = bus.emit(Event::ModelsUpdated { count: 3 });
        assert_eq!(seq, 1);
        assert_eq!(bus.current_seq(), 1);
        let ev = rx.try_recv().unwrap();
        let a = ev.frame();
        let b = ev.frame();
        assert_eq!(a.as_str(), r#"{"type":"event","event":{"type":"models_updated","count":3}}"#);
        assert!(std::ptr::eq(a.as_str().as_ptr(), b.as_str().as_ptr()));
        let parsed: codado_core::protocol::ServerFrame = serde_json::from_str(a.as_str()).unwrap();
        assert_eq!(parsed, codado_core::protocol::ServerFrame::Event { event: Event::ModelsUpdated { count: 3 } });
    }
}
