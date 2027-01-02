//! The request gate: how many requests go to one provider at once, and whose goes first
//! (docs/TEAMS_PLAN.md, "Request gate").
//!
//! Every request to a provider goes through [`Gate::stream`], which waits for a [`Place`], sends the
//! request and keeps the place until its answer has ended. A place covers one request and nothing
//! else: not the tools a turn runs between two requests, and not the pause before a request is
//! tried again. So whoever holds a place never waits for another one, and the gate cannot lock up.
//!
//! - **Without a limit there is none.** A provider nobody configured a limit for, and that refused
//!   nothing, gets every request at once.
//! - **A 429 teaches one**, for that provider's model: half of what was under way. Requests sent
//!   before that refusal say the same again, so together they never halve it twice; what is left
//!   under way after the last of them is what the provider took. Then, after a round of answers, one
//!   request more may be tried; refused, the next try comes after twice as many.
//! - **Or for the provider as a whole**, where a key's limit counts every model together: when a model
//!   is refused that had little under way itself while others had more, or that took more before, the
//!   limit learned is what is under way in all. Two tries in a row that go through, and it is dropped
//!   again: it was the model's own after all.
//! - **Who goes first:** the person's own sessions, in the order they came; then agents, one group
//!   after the other. Where three or more fit, agents leave one place free, so that a person's
//!   message does not wait for an agent's long answer.
//! - `max_concurrent` and `requests_per_minute` (`[providers.<id>]`) are kept whatever is learned.

use crate::hub::HubInner;
use codado_core::SessionId;
use codado_core::chat::{ChatRequest, StreamEvent};
use codado_core::config::Config;
use codado_provider::{EventStream, Provider, ProviderError};
use futures::{Future, StreamExt};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MINUTE: Duration = Duration::from_secs(60);
/// A learned limit that held nobody back for this long is forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(600);
/// The most rounds of answers between two tries for one request more.
const MOST_ROUNDS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Person,
    Agent,
}

/// Who asks: decides the order, and is told when its request starts and stops waiting.
#[derive(Clone)]
pub(crate) struct Asker {
    rank: Rank,
    /// The session at the top of the asker's agent tree.
    group: SessionId,
    told: Option<Arc<dyn Fn(bool) + Send + Sync>>,
}

impl Asker {
    /// Session `id`: an agent waits behind people.
    pub fn of(hub: &HubInner, id: &SessionId) -> Self {
        let group = hub.agents.root_of(id);
        Self { rank: if &group == id { Rank::Person } else { Rank::Agent }, group, told: None }
    }

    /// A request a person waits for, whichever session it is about.
    pub fn person(id: &SessionId) -> Self {
        Self { rank: Rank::Person, group: id.clone(), told: None }
    }

    /// `told(true)` when the request has to wait (for a place, or to try again), `told(false)` when
    /// it goes out. Called with no lock held.
    pub fn telling(mut self, told: impl Fn(bool) + Send + Sync + 'static) -> Self {
        self.told = Some(Arc::new(told));
        self
    }

    fn tell(&self, waits: bool) {
        if let Some(told) = &self.told {
            told(waits);
        }
    }
}

/// A clock that stands still while a request waits at the gate: waiting for its turn is not a
/// provider that takes too long.
#[derive(Clone)]
pub(crate) struct Clock(Arc<tokio::sync::watch::Sender<bool>>);

impl Clock {
    /// `asker`, with a clock for its request.
    pub fn of(asker: Asker) -> (Self, Asker) {
        let clock = Self(Arc::new(tokio::sync::watch::channel(false).0));
        let hears = clock.0.clone();
        (clock, asker.telling(move |waits| {
            hears.send_replace(waits);
        }))
    }

    /// What `f` gives, or `None` once `limit` has passed without it on this clock.
    pub async fn timeout<F: Future>(&self, limit: Duration, f: F) -> Option<F::Output> {
        let mut waits = self.0.subscribe();
        let mut left = limit;
        tokio::pin!(f);
        loop {
            let stands = *waits.borrow_and_update();
            let since = Instant::now();
            tokio::select! {
                biased;
                r = &mut f => return Some(r),
                _ = waits.changed() => {}
                () = tokio::time::sleep(left), if !stands => return None,
            }
            if !stands {
                left = left.saturating_sub(since.elapsed());
            }
        }
    }
}

/// The places of one kind (a provider's, or a model's) `rank` may fill when there are `n`.
fn open_to(rank: Rank, n: usize) -> usize {
    if rank == Rank::Agent && n >= 3 { n - 1 } else { n }
}

struct Waiter {
    ticket: u64,
    rank: Rank,
    group: SessionId,
    model: String,
}

/// What one model of a provider takes (or the provider, all models together), as far as its refusals
/// showed.
#[derive(Clone)]
struct Model {
    now: usize,
    /// Those of `now` that are being answered, and the most there were since it refused one.
    taking: usize,
    took: usize,
    /// At once; `None`: it refused nothing.
    limit: Option<usize>,
    /// Places given out up to here (see `State::given`) were under way at the last halving.
    halved_at: u64,
    /// Answers since the limit last changed.
    answers: usize,
    /// Rounds of answers before one request more is tried.
    rounds: usize,
    /// Trying one more.
    trying: bool,
    /// Tries in a row that went through.
    grown: usize,
    /// It refused a request while it had no other: only time helps. Agents wait until then.
    quiet_until: Option<Instant>,
    /// The limit last mattered: it refused something, or somebody waited for it.
    felt: Instant,
}

impl Model {
    fn new(now: Instant) -> Self {
        Self { now: 0, taking: 0, took: 0, limit: None, halved_at: 0, answers: 0, rounds: 1, trying: false, grown: 0, quiet_until: None, felt: now }
    }

    /// Forgets its limit when that held nobody back for long.
    fn refresh(&mut self, now: Instant) {
        if self.limit.is_some() && now.duration_since(self.felt) > FORGET_AFTER {
            *self = Self { now: self.now, taking: self.taking, ..Self::new(now) };
        }
    }

    /// Whether it gets one request at a time.
    fn single(&self) -> bool {
        self.limit == Some(1) && !self.trying
    }

    fn takes(&self, rank: Rank) -> bool {
        match self.limit {
            None => true,
            Some(n) if self.trying => self.now <= n,
            Some(n) => self.now < open_to(rank, n),
        }
    }

    /// A request that was number `level` of `self.now` at the time was refused; it is no longer
    /// counted in `self.now`. `fits`: what is left is known to fit, so nothing is halved.
    fn refused(&mut self, seq: u64, level: usize, given: u64, fits: bool, wait: Duration, now: Instant) {
        let old = self.limit.unwrap_or(usize::MAX);
        let left = self.now.max(1);
        let new = if seq <= self.halved_at {
            left
        } else {
            self.halved_at = given;
            // One too many where the rest fits, or less room than there was?
            if level >= old && (self.trying || self.answers >= old) {
                self.rounds = (self.rounds * 2).min(MOST_ROUNDS);
                left
            } else if fits {
                left
            } else {
                self.now.div_ceil(2).max(1)
            }
        };
        self.took = self.took.min(self.now);
        self.grown = 0;
        self.limit = Some(new.min(old));
        self.trying = false;
        self.answers = 0;
        self.felt = now;
        if self.now == 0 {
            self.quiet_until = Some(now + wait);
        }
    }

    /// A request began to be answered.
    fn answered(&mut self, seq: u64, level: usize) {
        self.quiet_until = None;
        let Some(limit) = self.limit else { return };
        // One sent before the last halving was number `level` among requests that were refused: it
        // says nothing about how many fit.
        if seq <= self.halved_at {
            return;
        }
        if level > limit {
            self.limit = Some(level);
            self.trying = false;
            self.grown += 1;
            self.rounds = 1;
            self.answers = 0;
        } else {
            // Also while nobody waits: a person alone gets their second request back this way.
            self.answers += 1;
            if self.answers >= limit * self.rounds {
                self.trying = true;
                self.answers = 0;
            }
        }
    }
}

struct State {
    /// Configured: requests at once, and requests in a minute.
    at_once: Option<usize>,
    a_minute: Option<usize>,
    /// All models together.
    whole: Model,
    /// When the requests of the last minute went out (kept only with `a_minute`).
    sent: VecDeque<Instant>,
    models: HashMap<String, Model>,
    line: Vec<Waiter>,
    /// Per group that waits: when one of its agents last got a place (a value of `given`).
    turns: HashMap<SessionId, u64>,
    /// Places given out so far.
    given: u64,
}

enum Look {
    /// Number `level` of its model, number `total` of the provider.
    Go { seq: u64, level: usize, total: usize },
    /// Nothing for this one now; time alone may change that at the given moment.
    Wait(Option<Instant>),
}

impl Default for State {
    fn default() -> Self {
        Self {
            at_once: None,
            a_minute: None,
            whole: Model::new(Instant::now()),
            sent: VecDeque::new(),
            models: HashMap::new(),
            line: Vec::new(),
            turns: HashMap::new(),
            given: 0,
        }
    }
}

impl State {
    /// A request of `model` was refused (see `Model::refused`): decides whose limit that teaches.
    fn refused(&mut self, model: &str, seq: u64, (level, total): (usize, usize), wait: Duration, now: Instant) {
        let Some(m) = self.models.get_mut(model) else { return };
        let (own, others) = (m.now, self.whole.now.saturating_sub(m.now));
        // The provider's known limit had room for this one: that is not what it ran into.
        let had_room = self.whole.limit.is_some_and(|n| self.whole.now < n);
        let shared = others > 0 && (own <= 1 || own < m.took || (own <= others && !had_room));
        // The rest of a wave that taught the provider's limit shows what was left of it, whichever
        // model it was for.
        let same_wave = self.whole.limit.is_some() && seq <= self.whole.halved_at;
        if shared || same_wave {
            self.whole.refused(seq, total, self.given, true, wait, now);
        }
        if !shared {
            m.refused(seq, level, self.given, false, wait, now);
        }
    }

    /// Whether `w` may go now, else when time alone could change that.
    fn may_go(&self, w: &Waiter, now: Instant) -> Result<(), Option<Instant>> {
        if self.at_once.is_some_and(|n| self.whole.now >= open_to(w.rank, n)) {
            return Err(None);
        }
        if let Some(n) = self.a_minute {
            let n = open_to(w.rank, n);
            if self.sent.len() >= n {
                return Err(self.sent.get(self.sent.len() - n).map(|t| *t + MINUTE));
            }
        }
        if !self.whole.takes(w.rank) {
            return Err(None);
        }
        match self.models.get(&w.model) {
            Some(m) if !m.takes(w.rank) => Err(None),
            Some(m) if w.rank == Rank::Agent && m.quiet_until.is_some_and(|t| now < t) => Err(m.quiet_until),
            _ => Ok(()),
        }
    }

    fn look(&mut self, ticket: u64, now: Instant) -> Look {
        while self.sent.front().is_some_and(|t| now.duration_since(*t) >= MINUTE) {
            self.sent.pop_front();
        }
        for m in self.models.values_mut().chain([&mut self.whole]) {
            m.refresh(now);
        }
        let first = self
            .line
            .iter()
            .filter(|w| self.may_go(w, now).is_ok())
            .min_by_key(|w| match w.rank {
                Rank::Person => (w.rank, 0, w.ticket),
                Rank::Agent => (w.rank, self.turns.get(&w.group).copied().unwrap_or(0), w.ticket),
            })
            .map(|w| w.ticket);
        let Some(at) = self.line.iter().position(|w| w.ticket == ticket) else { return Look::Wait(None) };
        if first != Some(ticket) {
            let w = &self.line[at];
            let until = self.may_go(w, now).err().flatten();
            if let Some(m) = self.models.get_mut(&self.line[at].model).filter(|m| m.limit.is_some()) {
                m.felt = now;
            }
            self.whole.felt = now;
            return Look::Wait(until);
        }
        let w = self.line.remove(at);
        self.given += 1;
        self.whole.now += 1;
        if self.a_minute.is_some() {
            self.sent.push_back(now);
        }
        if self.line.is_empty() {
            self.turns.clear();
        } else {
            self.turns.insert(w.group, self.given);
        }
        let m = self.models.entry(w.model).or_insert_with(|| Model::new(now));
        m.now += 1;
        Look::Go { seq: self.given, level: m.now, total: self.whole.now }
    }
}

#[derive(Default)]
struct Shared {
    providers: Mutex<HashMap<String, State>>,
    /// A place may be free, or the line moved: those who wait look again.
    moved: Notify,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, State>> {
        self.providers.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// See the module's documentation. Cheap to clone.
#[derive(Clone, Default)]
pub(crate) struct Gate(Arc<Shared>);

/// One request under way; the place is free again when this is dropped.
struct Place {
    gate: Gate,
    provider: String,
    model: String,
    seq: u64,
    level: usize,
    total: usize,
    answered: bool,
    /// Turned away with 429: how long it waits before it asks again.
    refused: Option<Duration>,
}

impl Place {
    fn answered(&mut self) {
        if std::mem::replace(&mut self.answered, true) {
            return;
        }
        let more = {
            let mut all = self.gate.0.lock();
            let Some(st) = all.get_mut(&self.provider) else { return };
            let Some(m) = st.models.get_mut(&self.model) else { return };
            m.taking += 1;
            m.took = m.took.max(m.taking);
            m.answered(self.seq, self.level);
            st.whole.answered(self.seq, self.total);
            if st.whole.grown >= 2 {
                st.whole = Model { now: st.whole.now, ..Model::new(Instant::now()) };
            }
            !st.line.is_empty()
        };
        if more {
            self.gate.0.moved.notify_waiters();
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        {
            let mut all = self.gate.0.lock();
            if let Some(st) = all.get_mut(&self.provider) {
                st.whole.now = st.whole.now.saturating_sub(1);
                if let Some(m) = st.models.get_mut(&self.model) {
                    m.now = m.now.saturating_sub(1);
                    m.taking -= usize::from(self.answered);
                }
                if let Some(wait) = self.refused {
                    st.refused(&self.model, self.seq, (self.level, self.total), wait, Instant::now());
                }
                if st.models.get(&self.model).is_some_and(|m| m.now == 0 && m.limit.is_none()) {
                    st.models.remove(&self.model);
                }
            }
        }
        self.gate.0.moved.notify_waiters();
    }
}

/// A request standing in the line; it leaves when this is dropped (it goes, or nobody wants it
/// any more).
struct InLine<'a> {
    gate: &'a Gate,
    provider: &'a str,
    ticket: u64,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        let left = {
            let mut all = self.gate.0.lock();
            all.get_mut(self.provider).is_some_and(|st| {
                let before = st.line.len();
                st.line.retain(|w| w.ticket != self.ticket);
                before != st.line.len()
            })
        };
        if left {
            self.gate.0.moved.notify_waiters();
        }
    }
}

impl Gate {
    /// Follows the configuration: limits changed in the settings count for those who wait already.
    pub fn configure(&self, config: &Config) {
        {
            let set = |n: Option<u32>| n.filter(|n| *n > 0).map(|n| n as usize);
            let mut all = self.0.lock();
            for st in all.values_mut() {
                (st.at_once, st.a_minute) = (None, None);
            }
            for (id, p) in &config.providers {
                let (at_once, a_minute) = (set(p.max_concurrent), set(p.requests_per_minute));
                if at_once.is_some() || a_minute.is_some() || all.contains_key(id) {
                    let st = all.entry(id.clone()).or_default();
                    (st.at_once, st.a_minute) = (at_once, a_minute);
                }
            }
        }
        self.0.moved.notify_waiters();
    }

    /// Waits for `asker`'s turn. Dropping the future leaves the line.
    async fn place(&self, provider: &str, model: &str, asker: &Asker, ticket: u64) -> Place {
        self.0.lock().entry(provider.to_owned()).or_default().line.push(Waiter {
            ticket,
            rank: asker.rank,
            group: asker.group.clone(),
            model: model.to_owned(),
        });
        let _line = InLine { gate: self, provider, ticket };
        let mut told = false;
        loop {
            // Before looking, so that a place freed meanwhile is not missed.
            let moved = self.0.moved.notified();
            tokio::pin!(moved);
            moved.as_mut().enable();
            let (look, others) = {
                let mut all = self.0.lock();
                let st = all.entry(provider.to_owned()).or_default();
                (st.look(ticket, Instant::now()), !st.line.is_empty())
            };
            let until = match look {
                Look::Go { seq, level, total } => {
                    let place = Place { gate: self.clone(), provider: provider.to_owned(), model: model.to_owned(), seq, level, total, answered: false, refused: None };
                    if others {
                        self.0.moved.notify_waiters();
                    }
                    asker.tell(false);
                    return place;
                }
                Look::Wait(until) => until,
            };
            if !std::mem::replace(&mut told, true) {
                asker.tell(true);
            }
            tokio::select! {
                () = &mut moved => {}
                () = tokio::time::sleep_until(until.unwrap_or_else(|| Instant::now() + MINUTE)) => {}
            }
        }
    }

    /// Whether `model` gets one request at a time, as configured or learned: an extra request would
    /// stand in the way of the work itself.
    pub fn one_at_a_time(&self, provider: &str, model: &str) -> bool {
        let all = self.0.lock();
        let Some(st) = all.get(provider) else { return false };
        st.at_once == Some(1) || st.models.get(model).is_some_and(Model::single) || st.whole.single()
    }

    /// `provider.stream(req, cancel)` at `asker`'s turn, and again at its turn each time the
    /// provider has the request repeated. Returns once the first request may go out; dropping the
    /// future, dropping the stream or cancelling `cancel` gives the place back at once.
    pub async fn stream(&self, provider: &dyn Provider, req: ChatRequest, asker: Asker, cancel: CancellationToken) -> Result<EventStream, ProviderError> {
        let id = provider.id().to_owned();
        let model = req.model.clone();
        // Kept for every try, so that a request turned away stands before those that came later.
        static TICKETS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let ticket = TICKETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let place = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            p = self.place(&id, &model, &asker, ticket) => p,
        };
        let mut place = Some(place);
        let events = match provider.stream(req, cancel.clone()).await {
            Ok(events) => events,
            Err(e) => {
                if let Some(p) = place.as_mut() {
                    p.refused = refusal(&e);
                }
                return Err(e);
            }
        };
        let run = Run { events, place, again_at: None, gate: self.clone(), provider: id, model, asker, ticket, cancel };
        Ok(Box::pin(futures::stream::unfold(run, |mut run| async move {
            let item = run.next().await?;
            Some((item, run))
        })))
    }
}

/// The wait of a 429 that says "too many", not "your quota is used up".
fn refusal(e: &ProviderError) -> Option<Duration> {
    match e {
        ProviderError::Http { status: 429, retry_after, .. } if e.is_outage() => Some(retry_after.unwrap_or(Duration::from_secs(5)).min(MINUTE)),
        _ => None,
    }
}

/// An answer on its way. `events` goes before `place`: the connection ends first.
struct Run {
    events: EventStream,
    place: Option<Place>,
    /// The provider asks again then, and needs a place for it.
    again_at: Option<Instant>,
    gate: Gate,
    provider: String,
    model: String,
    asker: Asker,
    ticket: u64,
    cancel: CancellationToken,
}

impl Run {
    async fn next(&mut self) -> Option<Result<StreamEvent, ProviderError>> {
        if let Some(at) = self.again_at.take() {
            let turn = async {
                tokio::time::sleep_until(at).await;
                self.gate.place(&self.provider, &self.model, &self.asker, self.ticket).await
            };
            self.place = tokio::select! {
                biased;
                // The provider says so itself, below.
                () = self.cancel.cancelled() => None,
                p = turn => Some(p),
            };
        }
        let item = self.events.next().await;
        match &item {
            Some(Ok(StreamEvent::Retrying { delay_ms, reason, .. })) => {
                let wait = Duration::from_millis(*delay_ms);
                if let Some(mut p) = self.place.take() {
                    p.refused = reason.starts_with("HTTP 429").then_some(wait);
                }
                self.again_at = Some(Instant::now() + wait);
                self.asker.tell(true);
            }
            Some(Ok(_)) => {
                if let Some(p) = self.place.as_mut() {
                    p.answered();
                }
            }
            Some(Err(e)) => {
                if let Some(mut p) = self.place.take() {
                    p.refused = refusal(e);
                }
            }
            None => self.place = None,
        }
        item
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use async_trait::async_trait;
    use codado_core::chat::ChatMessage;
    use codado_core::config::ProviderConfig;
    use codado_core::{Effort, FinishReason, ModelInfo};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    fn who(rank: Rank, group: &str) -> Asker {
        Asker { rank, group: SessionId::from(group.to_owned()), told: None }
    }

    fn agent() -> Asker {
        who(Rank::Agent, "team")
    }

    fn limits(at_once: u32, a_minute: u32) -> Config {
        let mut c = Config::default();
        c.providers.insert("p".into(), ProviderConfig { max_concurrent: Some(at_once), requests_per_minute: Some(a_minute), ..Default::default() });
        c
    }

    /// The place `asker` gets without waiting.
    async fn now(g: &Gate, asker: &Asker) -> Option<Place> {
        on(g, "m", asker).await
    }

    async fn on(g: &Gate, model: &str, asker: &Asker) -> Option<Place> {
        static T: AtomicUsize = AtomicUsize::new(1_000);
        let p = g.place("p", model, asker, T.fetch_add(1, SeqCst) as u64);
        tokio::time::timeout(Duration::from_millis(1), p).await.ok()
    }

    async fn fill(g: &Gate, n: usize) -> Vec<Place> {
        let mut v = Vec::new();
        for _ in 0..n {
            v.push(now(g, &agent()).await.expect("a place"));
        }
        v
    }

    fn refuse(mut p: Place) {
        p.refused = Some(Duration::from_secs(3));
    }

    fn limit(g: &Gate) -> Option<usize> {
        g.0.lock().get("p").and_then(|s| s.models.get("m")).and_then(|m| m.limit)
    }

    /// Nobody is counted, and nobody stands in a line.
    fn idle(g: &Gate) -> bool {
        g.0.lock().values().all(|s| s.whole.now == 0 && s.line.is_empty() && s.models.values().all(|m| m.now == 0))
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_limit_nobody_waits() {
        let g = Gate::default();
        let all = fill(&g, 500).await;
        drop(all);
        assert!(idle(&g));
        assert_eq!(limit(&g), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_halves_once_and_the_rest_of_it_shows_what_fits() {
        let g = Gate::default();
        let mut all = fill(&g, 32).await;
        refuse(all.pop().unwrap());
        assert_eq!(limit(&g), Some(16), "half of the 31 left");
        // The other 27 sent with it are refused too: that is the same news, and 4 were taken.
        for _ in 0..27 {
            refuse(all.pop().unwrap());
        }
        assert_eq!(limit(&g), Some(4));
        assert!(now(&g, &agent()).await.is_none());
        all.pop();
        assert!(now(&g, &agent()).await.is_none(), "the last one is kept for a person");
        let person = now(&g, &who(Rank::Person, "me")).await.expect("a person goes at once");
        drop((person, all));
        assert!(idle(&g));
    }

    #[tokio::test(start_paused = true)]
    async fn those_that_survive_a_wave_of_refusals_do_not_undo_it() {
        for survive in [3, 4, 11, 20, 30] {
            let g = Gate::default();
            let mut all = fill(&g, 32).await;
            // The last ones sent are the ones that got through.
            for p in all.drain(..32 - survive) {
                refuse(p);
            }
            let learned = limit(&g);
            assert_eq!(learned, Some(survive.min(16)));
            for p in &mut all {
                p.answered();
            }
            assert_eq!(limit(&g), learned, "{survive} survived");
        }
    }

    /// A key that takes four in all, filled by agents on another model than the person's.
    #[tokio::test(start_paused = true)]
    async fn a_model_refused_because_of_another_ones_requests_is_not_held_to_one() {
        let g = Gate::default();
        let me = who(Rank::Person, "me");
        let mut agents = fill(&g, 12).await;
        for p in agents.drain(4..) {
            refuse(p);
        }
        for p in &mut agents {
            p.answered();
        }
        refuse(on(&g, "mine", &me).await.unwrap());
        assert!(!g.one_at_a_time("p", "mine"));
        // The agents' free place counts for the whole provider now.
        agents.pop();
        assert!(now(&g, &agent()).await.is_none() && on(&g, "third", &agent()).await.is_none());
        let mut turn = on(&g, "mine", &me).await.expect("the place they leave free");
        turn.answered();
        agents.pop();
        let quick = on(&g, "mine", &me).await.expect("beside the turn");
        // And refused there it is still the provider's limit, not the model's.
        refuse(quick);
        assert!(!g.one_at_a_time("p", "mine"));
    }

    /// Limits per model: a model at its own limit takes nothing from the others.
    #[tokio::test(start_paused = true)]
    async fn a_model_at_its_own_limit_holds_no_other_model_back() {
        let g = Gate::default();
        let mut other = vec![on(&g, "other", &agent()).await.unwrap(), on(&g, "other", &agent()).await.unwrap()];
        for p in &mut other {
            p.answered();
        }
        let mut all = fill(&g, 12).await;
        for p in all.drain(4..) {
            refuse(p);
        }
        assert_eq!(limit(&g), Some(4));
        for _ in 0..20 {
            other.push(on(&g, "other", &agent()).await.expect("no limit for this one"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_lone_refusal_does_not_keep_a_person_to_one_request() {
        let g = Gate::default();
        let me = who(Rank::Person, "me");
        refuse(now(&g, &me).await.unwrap());
        assert!(g.one_at_a_time("p", "m"));
        let mut turn = now(&g, &me).await.unwrap();
        turn.answered();
        assert!(!g.one_at_a_time("p", "m"), "it answers again: a second one may be tried");
        let second = now(&g, &me).await.expect("beside the turn");
        // Refused beside the turn: one at a time it is, and the next try comes later.
        refuse(second);
        assert!(g.one_at_a_time("p", "m"));
        drop(turn);
        now(&g, &me).await.unwrap().answered();
        assert!(g.one_at_a_time("p", "m"));
        now(&g, &me).await.unwrap().answered();
        let (mut turn, mut second) = (now(&g, &me).await.unwrap(), now(&g, &me).await.unwrap());
        turn.answered();
        second.answered();
        assert_eq!(limit(&g), Some(2));
    }

    #[tokio::test(start_paused = true)]
    async fn the_limit_grows_back_one_by_one_and_forgets_itself_when_nobody_feels_it() {
        let g = Gate::default();
        let mut all = fill(&g, 8).await;
        refuse(all.pop().unwrap());
        drop(all);
        assert_eq!(limit(&g), Some(4));
        let mut held = fill(&g, 3).await;
        for p in &mut held {
            p.answered();
        }
        let (g2, asks) = (g.clone(), agent());
        let waiting = tokio::spawn(async move { g2.place("p", "m", &asks, 1).await });
        tokio::time::sleep(Duration::from_millis(5)).await;
        now(&g, &who(Rank::Person, "me")).await.unwrap().answered(); // a round is full: one more is tried
        let fourth = waiting.await.unwrap();
        let mut fifth = now(&g, &agent()).await.expect("one more than the limit");
        assert!(now(&g, &agent()).await.is_none());
        fifth.answered();
        assert_eq!(limit(&g), Some(5));
        drop((held, fourth, fifth));
        tokio::time::sleep(FORGET_AFTER + MINUTE).await;
        assert_eq!(fill(&g, 40).await.len(), 40);
    }

    #[tokio::test(start_paused = true)]
    async fn configured_limits_are_kept_and_follow_the_settings() {
        let g = Gate::default();
        g.configure(&limits(2, 0));
        let held = fill(&g, 2).await;
        assert!(now(&g, &who(Rank::Person, "me")).await.is_none());
        g.configure(&limits(0, 0));
        assert!(now(&g, &agent()).await.is_some(), "0 is no limit");
        drop(held);
        g.configure(&limits(0, 10));
        drop(fill(&g, 9).await);
        assert!(now(&g, &agent()).await.is_none());
        assert!(now(&g, &who(Rank::Person, "me")).await.is_some());
        assert!(now(&g, &who(Rank::Person, "me")).await.is_none(), "ten in this minute");
        let asked = Instant::now();
        let _p = g.place("p", "m", &who(Rank::Person, "me"), 1).await;
        assert!((55..=61).contains(&asked.elapsed().as_secs()), "{:?}", asked.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn people_go_first_and_groups_take_turns() {
        let g = Gate::default();
        g.configure(&limits(1, 0));
        let held = fill(&g, 1).await;
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for (i, (rank, group)) in
            [(Rank::Agent, "A"), (Rank::Agent, "A"), (Rank::Agent, "A"), (Rank::Agent, "B"), (Rank::Agent, "B"), (Rank::Person, "me")].into_iter().enumerate()
        {
            let (g, order) = (g.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let _p = g.place("p", "m", &who(rank, group), i as u64).await;
                order.lock().unwrap().push(group);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        // One that gives up while it waits leaves the line to the others.
        tasks.remove(1).abort();
        drop(held);
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), ["me", "A", "B", "A", "B"]);
        assert!(idle(&g));
    }

    #[tokio::test(start_paused = true)]
    async fn refused_with_nothing_under_way_agents_wait_out_the_pause_and_a_person_does_not() {
        let g = Gate::default();
        refuse(now(&g, &agent()).await.unwrap());
        assert!(now(&g, &agent()).await.is_none());
        assert!(now(&g, &who(Rank::Person, "me")).await.is_some());
        let asked = Instant::now();
        drop(g.place("p", "m", &agent(), 1).await);
        assert!(asked.elapsed() <= Duration::from_secs(3), "{:?}", asked.elapsed());
    }

    /// Ends each request the way its model's name says.
    pub(crate) struct Odd;

    #[async_trait]
    impl Provider for Odd {
        fn id(&self) -> &str {
            "p"
        }
        fn models(&self) -> Vec<ModelInfo> {
            Vec::new()
        }
        async fn stream(&self, req: ChatRequest, _cancel: CancellationToken) -> Result<EventStream, ProviderError> {
            let text = || Ok(StreamEvent::TextDelta { text: "x".into() });
            let items: Vec<Result<StreamEvent, ProviderError>> = match req.model.as_str() {
                "config" => return Err(ProviderError::Config("no key".into())),
                "error" => vec![text(), Err(ProviderError::Stream("broke".into()))],
                "retry" => vec![
                    Ok(StreamEvent::Retrying { attempt: 1, max_attempts: 5, delay_ms: 1_000, reason: "HTTP 429: slow down".into() }),
                    text(),
                    Ok(StreamEvent::Finish { reason: FinishReason::Stop }),
                ],
                "late" => vec![text(), Err(ProviderError::Http { status: 429, code: None, message: "slow down".into(), retry_after: None })],
                "panic" => return Ok(Box::pin(futures::stream::poll_fn(|_| panic!("a bug in a stream")))),
                _ => return Ok(Box::pin(futures::stream::iter(vec![text()]).chain(futures::stream::pending()))),
            };
            Ok(Box::pin(futures::stream::iter(items)))
        }
    }

    /// Runs `ask` (one request to [`Odd`]'s "retry") through a gate for one request at a time, which
    /// another request holds for `held` from the refusal on.
    pub(crate) async fn held_up<T: Send + 'static, F: Future<Output = T> + Send + 'static>(held: Duration, ask: impl FnOnce(Gate) -> F) -> T {
        let g = Gate::default();
        g.configure(&limits(1, 0));
        let asked = tokio::spawn(ask(g.clone()));
        tokio::time::sleep(Duration::from_millis(500)).await;
        let other = now(&g, &who(Rank::Person, "me")).await.expect("free during the pause");
        tokio::time::sleep(held).await;
        assert!(!asked.is_finished(), "it gave up while it waited for its turn");
        drop(other);
        asked.await.unwrap()
    }

    pub(crate) fn request(model: &str) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            system: String::new(),
            messages: vec![ChatMessage::user_text("hi".to_owned())],
            tools: Vec::new(),
            max_tokens: None,
            effort: Effort::Off,
            temperature: None,
            user_id: None,
            session_key: None,
            extra: serde_json::Value::Null,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn no_place_is_lost_however_a_request_ends() {
        let g = Gate::default();
        g.configure(&limits(1, 0));
        let open = |model: &'static str, cancel: CancellationToken| {
            let g = g.clone();
            async move { g.stream(&Odd, request(model), agent(), cancel).await }
        };
        let live = CancellationToken::new();
        assert!(open("config", live.clone()).await.is_err());
        assert!(idle(&g));
        assert_eq!(open("error", live.clone()).await.unwrap().count().await, 2);
        assert!(idle(&g));
        // Dropped half way.
        let mut half = open("endless", live.clone()).await.unwrap();
        assert!(half.next().await.is_some());
        assert!(!idle(&g));
        drop(half);
        assert!(idle(&g));
        // A panic takes the stream with it.
        let g2 = g.clone();
        let broke = tokio::spawn(async move {
            let mut s = g2.stream(&Odd, request("panic"), agent(), CancellationToken::new()).await.unwrap();
            s.next().await;
        });
        assert!(broke.await.is_err());
        assert!(idle(&g));
        // Stopped while it waits for its turn.
        let held = open("endless", live.clone()).await.unwrap();
        let stop = CancellationToken::new();
        let waiting = tokio::spawn(open("error", stop.clone()));
        tokio::time::sleep(Duration::from_millis(5)).await;
        stop.cancel();
        assert!(matches!(waiting.await.unwrap(), Err(ProviderError::Cancelled)));
        drop(held);
        assert!(idle(&g));
    }

    /// The provider said so inside an answer that had begun (`ApiError::is_rate_limit`).
    #[tokio::test(start_paused = true)]
    async fn a_refusal_in_the_middle_of_an_answer_teaches_too() {
        let g = Gate::default();
        let mut s = g.stream(&Odd, request("late"), agent(), CancellationToken::new()).await.unwrap();
        assert!(s.next().await.unwrap().is_ok() && s.next().await.unwrap().is_err());
        assert_eq!(g.0.lock()["p"].models["late"].limit, Some(1));
    }

    #[tokio::test(start_paused = true)]
    async fn the_pause_before_another_try_holds_no_place() {
        let g = Gate::default();
        g.configure(&limits(1, 0));
        let told = Arc::new(Mutex::new(Vec::new()));
        let heard = told.clone();
        let mut s = g.stream(&Odd, request("retry"), agent().telling(move |w| heard.lock().unwrap().push(w)), CancellationToken::new()).await.unwrap();
        assert!(matches!(s.next().await, Some(Ok(StreamEvent::Retrying { .. }))));
        let other = now(&g, &who(Rank::Person, "me")).await.expect("the place is free meanwhile");
        let asked = Instant::now();
        let rest = tokio::spawn(async move { s.count().await });
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!rest.is_finished(), "its second try waits for a place");
        drop(other);
        assert_eq!(rest.await.unwrap(), 2);
        assert!(asked.elapsed() < Duration::from_secs(6));
        assert_eq!(*told.lock().unwrap(), [false, true, true, false], "goes, pauses, waits for a place, goes");
        assert!(idle(&g));
    }
}
