//! The watchguard: an objective supervisor, built as a [`DaemonModule`] on the session hub
//! (ARCHITECTURE.md, "Modularity, orchestration and live upgrades"; the protocol is in
//! docs/desktop/PROTOCOL_ADDITIONS.md).
//!
//! The user turns it on for a session with an objective (`set_watch`). After every turn end, or
//! every N minutes while the session is idle, a cheap model reads the objective and a compact
//! digest of the recent messages and answers on track / stuck / drifting / done / needs the user.
//! Stuck or drifting sends a short nudge into the session (origin `watchguard`: queued when the
//! session is idle, a steering message when a turn runs); done or needs-the-user ends the watch
//! and notifies (`watch_status` with `notify`, plus a notice). The watch lives in
//! `Session.meta.watchguard` (a [`WatchStatus`]), so it survives restarts and reaches every client
//! with the session; `watch_status` announces each change.
//!
//! What it can do is deliberately small: look at a session, write its own meta key, send a
//! message. It never answers a permission request and never runs a tool (the judging request
//! offers none). The limits are in [`policy`].

mod check;
mod digest;
mod policy;
mod verdict;

use crate::hub::{HubError, HubResult, SessionHub};
use crate::module::{DaemonModule, ModuleCtx};
use async_trait::async_trait;
use codado_core::protocol::{Event, NoticeLevel, WatchCheck, WatchSettings, WatchState, WatchStatus, WatchTrigger};
use codado_core::{Delivery, MessageOrigin, Role, SessionId, SessionStatus, now_ms};
use policy::{Action, Gate, Since};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// The key of `Session.meta` the watchguard owns.
pub(crate) const META_KEY: &str = codado_core::protocol::WATCH_META_KEY;
const OBJECTIVE_MAX_CHARS: usize = 4_000;
const MAX_INTERVAL_MINUTES: u32 = 24 * 60;
const MAX_NUDGES: u32 = 100;
const MAX_BUDGET_USD: f64 = 100.0;

/// Timing of the watchguard (tests shorten it).
#[derive(Clone, Debug)]
pub struct WatchguardOptions {
    /// Wait after a turn ends (or a watch is set) before checking: a queued message may start the
    /// next turn at once.
    pub settle: Duration,
    /// The length of one minute of `interval_minutes`.
    pub minute: Duration,
    /// The longest a judging request may take.
    pub check_timeout: Duration,
}

impl Default for WatchguardOptions {
    fn default() -> Self {
        Self { settle: Duration::from_secs(2), minute: Duration::from_secs(60), check_timeout: Duration::from_secs(90) }
    }
}

/// The watchguard module (started by default with every daemon).
#[derive(Default)]
pub struct Watchguard {
    opts: WatchguardOptions,
}

impl Watchguard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_options(opts: WatchguardOptions) -> Self {
        Self { opts }
    }
}

#[async_trait]
impl DaemonModule for Watchguard {
    fn name(&self) -> &'static str {
        "watchguard"
    }

    async fn run(self: Arc<Self>, ctx: ModuleCtx) -> anyhow::Result<()> {
        let changes = ctx.hub.inner.watch.attach();
        let runner = Runner {
            hub: ctx.hub,
            opts: self.opts.clone(),
            stop: ctx.shutdown,
            changes,
            watched: HashMap::new(),
            tasks: JoinSet::new(),
            running: HashMap::new(),
        };
        runner.run().await;
        Ok(())
    }
}

/// How `set_watch` and `clear_watch` reach the running module (absent: the watch is stored and
/// announced, and nothing checks it until a watchguard runs).
#[derive(Default)]
pub(crate) struct Control {
    tx: Mutex<Option<mpsc::UnboundedSender<SessionId>>>,
}

impl Control {
    fn attach(&self) -> mpsc::UnboundedReceiver<SessionId> {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        rx
    }

    fn changed(&self, id: &SessionId) {
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(id.clone());
        }
    }
}

/// The watch stored in a session's meta, if any.
pub(crate) fn read_watch(meta: &Value) -> Option<WatchStatus> {
    WatchStatus::from_meta(meta)
}

fn parse(v: Option<&Value>) -> Option<WatchStatus> {
    v.and_then(|v| serde_json::from_value(v.clone()).ok())
}

fn to_value(w: &WatchStatus) -> HubResult<Value> {
    serde_json::to_value(w).map_err(|e| HubError::Internal(format!("cannot store the watch: {e}")))
}

fn check_settings(s: &WatchSettings) -> HubResult<()> {
    let bad = |m: String| Err(HubError::Invalid(m));
    if s.trigger == WatchTrigger::Unknown {
        return bad("unknown watch trigger".into());
    }
    if !(1..=MAX_INTERVAL_MINUTES).contains(&s.interval_minutes) {
        return bad(format!("interval_minutes must be between 1 and {MAX_INTERVAL_MINUTES}"));
    }
    if s.max_nudges > MAX_NUDGES {
        return bad(format!("max_nudges must be at most {MAX_NUDGES}"));
    }
    if !s.budget_usd.is_finite() || !(0.0..=MAX_BUDGET_USD).contains(&s.budget_usd) {
        return bad(format!("budget_usd must be between 0 and {MAX_BUDGET_USD}"));
    }
    Ok(())
}

// ---- the hub's watch commands ----------------------------------------------------------------

impl SessionHub {
    /// Starts or changes the watch of a session. A new objective starts a new watch (fresh
    /// counters); the same objective keeps the nudges used and the cost so far, so raising a cap
    /// resumes a stopped watch. Announced with `watch_status`.
    pub async fn set_watch(&self, id: &SessionId, objective: &str, settings: WatchSettings) -> HubResult<WatchStatus> {
        let objective = objective.trim();
        if objective.is_empty() {
            return Err(HubError::Invalid("the objective must not be empty".into()));
        }
        if objective.chars().count() > OBJECTIVE_MAX_CHARS {
            return Err(HubError::Invalid(format!("the objective is limited to {OBJECTIVE_MAX_CHARS} characters")));
        }
        check_settings(&settings)?;
        if let Some(m) = &settings.model {
            self.check_model(m)?;
        }
        let (objective, sid, now) = (objective.to_owned(), id.clone(), now_ms());
        let stored = self
            .edit_meta(
                id,
                META_KEY,
                Box::new(move |old: Option<&Value>| {
                    let mut w = match parse(old) {
                        Some(w) if w.objective == objective => w,
                        _ => WatchStatus { id: format!("wg_{}", crate::util::random_hex(8)), objective, started_at: now, ..WatchStatus::default() },
                    };
                    w.state = if settings.enabled { WatchState::Watching } else { WatchState::Off };
                    w.settings = settings;
                    w.stop_reason = None;
                    w.updated_at = now;
                    let value = to_value(&w)?;
                    Ok((Some(value), vec![Event::WatchStatus { session_id: sid, watch: Some(w), notify: false }]))
                }),
            )
            .await?;
        self.inner.watch.changed(id);
        parse(stored.as_ref()).ok_or_else(|| HubError::Internal("the watch was not stored".into()))
    }

    /// Stops watching a session and forgets its watch (nothing happens when there is none).
    pub async fn clear_watch(&self, id: &SessionId) -> HubResult<()> {
        let sid = id.clone();
        self.edit_meta(
            id,
            META_KEY,
            Box::new(move |old: Option<&Value>| {
                let events = if old.is_some() { vec![Event::WatchStatus { session_id: sid, watch: None, notify: false }] } else { Vec::new() };
                Ok((None, events))
            }),
        )
        .await?;
        self.inner.watch.changed(id);
        Ok(())
    }

    /// The session's watch (`None`: not watched).
    pub async fn get_watch(&self, id: &SessionId) -> HubResult<Option<WatchStatus>> {
        Ok(read_watch(&self.session_row(id).await?.meta))
    }
}

// ---- the module's loop -----------------------------------------------------------------------

/// What the module tracks for one watched session.
struct Watched {
    trigger: WatchTrigger,
    interval: Duration,
    /// When the next check is due.
    due: Option<Instant>,
    checking: bool,
    /// The message count the last check judged (a turn-end watch does not judge it twice).
    checked: Option<usize>,
}

/// How one check task ended.
struct CheckEnd {
    id: SessionId,
    checked: Option<usize>,
    /// The watch can still check (active and enabled).
    active: bool,
    /// The session is idle (nothing runs and no nudge was just sent).
    idle: bool,
}

struct Runner {
    hub: SessionHub,
    opts: WatchguardOptions,
    stop: CancellationToken,
    changes: mpsc::UnboundedReceiver<SessionId>,
    watched: HashMap<SessionId, Watched>,
    tasks: JoinSet<CheckEnd>,
    running: HashMap<tokio::task::Id, SessionId>,
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn idle_status(s: SessionStatus) -> bool {
    matches!(s, SessionStatus::Idle | SessionStatus::Error)
}

impl Runner {
    async fn run(mut self) {
        let mut events = self.hub.events();
        self.resync(false).await;
        loop {
            let next = self.watched.values().filter(|w| !w.checking).filter_map(|w| w.due).min();
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => break,
                Some(id) = self.changes.recv() => self.reload(&id).await,
                ev = events.recv() => match ev {
                    Ok(ev) => self.on_event(&ev),
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("watchguard missed {n} events; re-reading the watched sessions");
                        self.resync(true).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                Some(done) = self.tasks.join_next_with_id(), if !self.tasks.is_empty() => self.on_check_end(done).await,
                _ = sleep_until(next), if next.is_some() => self.start_due(),
            }
        }
        self.tasks.shutdown().await;
    }

    fn track(&mut self, id: &SessionId, w: &WatchStatus) -> &mut Watched {
        let interval = self.opts.minute.saturating_mul(w.settings.interval_minutes.max(1));
        let entry = self.watched.entry(id.clone()).or_insert(Watched {
            trigger: w.settings.trigger,
            interval,
            due: None,
            checking: false,
            checked: None,
        });
        entry.trigger = w.settings.trigger;
        entry.interval = interval;
        entry
    }

    /// Reads every watched session again (start, or after missing events). `missed`: turns may
    /// have ended unseen, so idle sessions get a check (one that judged the same messages before
    /// is skipped by the gate).
    async fn resync(&mut self, missed: bool) {
        let sessions = match self.hub.list_sessions().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("watchguard cannot list sessions: {e}");
                return;
            }
        };
        let mut seen = Vec::new();
        for s in sessions {
            let Some(w) = read_watch(&s.meta).filter(|w| w.state.is_active() && w.settings.enabled) else { continue };
            seen.push(s.id.clone());
            let settle = self.opts.settle;
            let entry = self.track(&s.id, &w);
            if idle_status(s.status) && entry.due.is_none() && (missed || entry.trigger == WatchTrigger::Interval) {
                let wait = if entry.trigger == WatchTrigger::Interval { entry.interval } else { settle };
                entry.due = Some(Instant::now() + wait);
            }
        }
        self.watched.retain(|id, w| w.checking || seen.contains(id));
    }

    /// A watch was set or cleared: track it, and check an idle session soon.
    async fn reload(&mut self, id: &SessionId) {
        let row = match self.hub.session_row(id).await {
            Ok(row) => row,
            Err(_) => {
                self.watched.remove(id);
                return;
            }
        };
        match read_watch(&row.meta).filter(|w| w.state.is_active() && w.settings.enabled) {
            Some(w) => {
                let settle = self.opts.settle;
                let entry = self.track(id, &w);
                // A new objective (or new settings) is judged afresh.
                entry.checked = None;
                entry.due = idle_status(row.status).then(|| Instant::now() + settle);
            }
            None => {
                if self.watched.get(id).is_some_and(|w| !w.checking) {
                    self.watched.remove(id);
                }
            }
        }
    }

    fn on_event(&mut self, ev: &Event) {
        match ev {
            Event::SessionStatus { session_id, status } => {
                let Some(w) = self.watched.get_mut(session_id) else { return };
                w.due = match status {
                    SessionStatus::Idle | SessionStatus::Error => {
                        let wait = if w.trigger == WatchTrigger::Interval { w.interval } else { self.opts.settle };
                        Some(Instant::now() + wait)
                    }
                    _ => None,
                };
            }
            Event::SessionDeleted { session_id } => {
                self.watched.remove(session_id);
            }
            _ => {}
        }
    }

    fn start_due(&mut self) {
        let now = Instant::now();
        let due: Vec<(SessionId, Option<usize>)> = self
            .watched
            .iter_mut()
            .filter(|(_, w)| !w.checking && w.due.is_some_and(|d| d <= now))
            .map(|(id, w)| {
                w.checking = true;
                w.due = None;
                (id.clone(), w.checked)
            })
            .collect();
        for (id, checked) in due {
            let ctx = CheckCtx { hub: self.hub.clone(), id: id.clone(), checked, timeout: self.opts.check_timeout, stop: self.stop.child_token() };
            let handle = self.tasks.spawn(check(ctx));
            self.running.insert(handle.id(), id);
        }
    }

    async fn on_check_end(&mut self, done: Result<(tokio::task::Id, CheckEnd), tokio::task::JoinError>) {
        let end = match done {
            Ok((task, end)) => {
                self.running.remove(&task);
                end
            }
            Err(e) => {
                let Some(id) = self.running.remove(&e.id()) else { return };
                if !e.is_cancelled() {
                    tracing::error!(session = %id, "watchguard check failed: {e}");
                }
                CheckEnd { id, checked: None, active: true, idle: false }
            }
        };
        if !end.active {
            // The watch this check judged is over; a new one may have been set meanwhile: track
            // whatever is stored now.
            if let Some(w) = self.watched.get_mut(&end.id) {
                w.checking = false;
            }
            self.reload(&end.id).await;
            return;
        }
        let Some(w) = self.watched.get_mut(&end.id) else { return };
        w.checking = false;
        if end.checked.is_some() {
            w.checked = end.checked;
        }
        // An idle session on an interval is looked at again after the interval; a turn-end watch
        // waits for the next turn to end (a status event while checking set `due` already).
        if end.idle && w.due.is_none() && w.trigger == WatchTrigger::Interval {
            w.due = Some(Instant::now() + w.interval);
        }
    }
}

// ---- one check -------------------------------------------------------------------------------

struct CheckCtx {
    hub: SessionHub,
    id: SessionId,
    checked: Option<usize>,
    timeout: Duration,
    stop: CancellationToken,
}

async fn check(ctx: CheckCtx) -> CheckEnd {
    let CheckCtx { hub, id, checked, timeout, stop } = ctx;
    let mut end = CheckEnd { id: id.clone(), checked: None, active: false, idle: false };
    let look = hub
        .inspect(&id, |st| {
            let w = read_watch(&st.session.meta);
            let facts = match &w {
                Some(w) => digest::facts_for(&st.session, &st.messages, st.pending.len(), w.started_at),
                None => digest::facts(&st.session, &st.messages, st.pending.len()),
            };
            (w, st.session.model.clone(), facts)
        })
        .await;
    let Ok((Some(w), session_model, facts)) = look else { return end };
    end.active = w.state.is_active() && w.settings.enabled;
    end.idle = !facts.busy();
    match policy::gate(&w, &facts, checked) {
        Gate::Check => {}
        Gate::Skip(why) => {
            tracing::debug!(session = %id, "watchguard check skipped: {why}");
            return end;
        }
        Gate::Stop(reason) => {
            end.active = false;
            finish_by_limit(&hub, &id, &w.id, reason).await;
            return end;
        }
    }
    let model = check::judge_model(&w.settings, &session_model, &hub.inner.providers(), |id| {
        hub.inner.provider_status(id).is_some_and(|s| s.has_api_key)
    });
    let judged = check::judge(&hub.inner, crate::gate::Asker::person(&id), &model, check::prompt(&w, &facts), stop, timeout).await;
    end.checked = Some(facts.message_count);

    // What happened in the session while the judge thought.
    let count_before = facts.message_count;
    let since = hub
        .inspect(&id, move |st| {
            let user_took_over = st.messages.iter().skip(count_before).any(|m| m.role == Role::User && m.origin == MessageOrigin::User && !m.discarded);
            let permission_pending = !st.pending.is_empty() || st.session.status == SessionStatus::AwaitingPermission;
            (Since { permission_pending, user_took_over }, st.session.status)
        })
        .await;
    let Ok((since, status)) = since else { return end };

    let (decision, cost) = match judged {
        Ok(j) => (verdict::parse_decision(&j.text), j.cost_usd),
        Err(e) => (Err(e), 0.0),
    };
    let decision = match decision {
        Ok(d) => d,
        Err(e) => {
            tracing::info!(session = %id, %model, "watchguard check failed: {e}");
            record_failure(&hub, &id, &w.id, cost, format!("check failed: {e}")).await;
            return end;
        }
    };
    tracing::info!(session = %id, %model, verdict = ?decision.verdict, reason = %decision.reason, cost, "watchguard check");

    let unseen = facts.objective_unseen();
    let nudge: Arc<Mutex<Option<String>>> = Arc::default();
    let still_active = Arc::new(AtomicBool::new(false));
    let (sid, watch_id, at) = (id.clone(), w.id.clone(), now_ms());
    let (nudge_out, active_out) = (nudge.clone(), still_active.clone());
    let applied = hub
        .edit_meta(
            &id,
            META_KEY,
            Box::new(move |old: Option<&Value>| {
                let Some(mut cur) = parse(old) else { return Ok((old.cloned(), Vec::new())) };
                active_out.store(cur.state.is_active() && cur.settings.enabled, Ordering::SeqCst);
                if cur.id != watch_id {
                    // A new objective replaced this watch while the judge thought.
                    return Ok((old.cloned(), Vec::new()));
                }
                cur.checks += 1;
                cur.cost_usd += cost;
                cur.updated_at = at;
                let mut events = Vec::new();
                let mut notify = false;
                if cur.state.is_active() && cur.settings.enabled {
                    let action = policy::decide(&cur, &decision, since, unseen);
                    let nudged = matches!(action, Action::Nudge(_));
                    cur.last_verdict = Some(WatchCheck { verdict: decision.verdict, reason: decision.reason.clone(), at, nudged });
                    cur.last_error = None;
                    match action {
                        Action::Record => cur.state = WatchState::Watching,
                        Action::Nudge(text) => {
                            cur.nudges_used += 1;
                            cur.state = WatchState::Nudged;
                            *nudge_out.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
                        }
                        Action::Finish(state, stop_reason) => {
                            cur.state = state;
                            cur.stop_reason = stop_reason.map(str::to_owned);
                            // The record in the transcript; clients notify on `watch_status.notify`.
                            let message = policy::finish_notice(state, stop_reason, &cur, &decision.reason);
                            events.push(Event::Notice { session_id: Some(sid.clone()), level: NoticeLevel::Info, message });
                            notify = true;
                        }
                    }
                }
                active_out.store(cur.state.is_active() && cur.settings.enabled, Ordering::SeqCst);
                let value = to_value(&cur)?;
                events.push(Event::WatchStatus { session_id: sid, watch: Some(cur), notify });
                Ok((Some(value), events))
            }),
        )
        .await;
    if let Err(e) = applied {
        tracing::warn!(session = %id, "watchguard cannot record its check: {e}");
        return end;
    }
    end.active = still_active.load(Ordering::SeqCst);
    let text = nudge.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(text) = text {
        // A turn running now (it started while the judge thought) gets the nudge at its next step
        // boundary; an idle session starts a turn with it.
        let delivery = if status == SessionStatus::Running { Delivery::Steer } else { Delivery::Queue };
        match hub.send_message(&id, text, Vec::new(), delivery, MessageOrigin::Watchguard).await {
            Ok(_) => end.idle = false,
            Err(e) => {
                tracing::warn!(session = %id, "watchguard cannot send its nudge: {e}");
                record_failure(&hub, &id, &w.id, 0.0, format!("cannot send the nudge: {e}")).await;
            }
        }
    } else {
        end.idle = idle_status(status);
    }
    end
}

/// Records a check that produced nothing usable (its cost still counts).
async fn record_failure(hub: &SessionHub, id: &SessionId, watch_id: &str, cost: f64, error: String) {
    let (sid, watch_id, at) = (id.clone(), watch_id.to_owned(), now_ms());
    let result = hub
        .edit_meta(
            id,
            META_KEY,
            Box::new(move |old: Option<&Value>| {
                let Some(mut cur) = parse(old).filter(|c| c.id == watch_id) else { return Ok((old.cloned(), Vec::new())) };
                if cost > 0.0 {
                    cur.checks += 1;
                    cur.cost_usd += cost;
                }
                cur.last_error = Some(verdict::one_line(&error, 300));
                cur.updated_at = at;
                let value = to_value(&cur)?;
                Ok((Some(value), vec![Event::WatchStatus { session_id: sid, watch: Some(cur), notify: false }]))
            }),
        )
        .await;
    if let Err(e) = result {
        tracing::warn!(session = %id, "watchguard cannot record a failed check: {e}");
    }
}

/// Ends an active watch because a limit was reached before a check (the budget), and says so.
async fn finish_by_limit(hub: &SessionHub, id: &SessionId, watch_id: &str, reason: &'static str) {
    let (sid, watch_id, at) = (id.clone(), watch_id.to_owned(), now_ms());
    let result = hub
        .edit_meta(
            id,
            META_KEY,
            Box::new(move |old: Option<&Value>| {
                let Some(mut cur) = parse(old).filter(|c| c.id == watch_id && c.state.is_active()) else {
                    return Ok((old.cloned(), Vec::new()));
                };
                cur.state = WatchState::Stopped;
                cur.stop_reason = Some(reason.to_owned());
                cur.updated_at = at;
                let message = policy::finish_notice(WatchState::Stopped, Some(reason), &cur, "");
                let value = to_value(&cur)?;
                Ok((
                    Some(value),
                    vec![
                        Event::Notice { session_id: Some(sid.clone()), level: NoticeLevel::Info, message },
                        Event::WatchStatus { session_id: sid, watch: Some(cur), notify: true },
                    ],
                ))
            }),
        )
        .await;
    if let Err(e) = result {
        tracing::warn!(session = %id, "watchguard cannot stop a watch: {e}");
    }
}
