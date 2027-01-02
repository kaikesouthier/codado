//! One actor per live session: a tokio task that owns the session's turn lifecycle (start,
//! queue, steer, interrupt, abort, shutdown) and persists the session row. The turn itself runs
//! in its own task and shares state through `SessionShared`, and so does a manual compaction.

use crate::compact::Compacted;
use crate::converter::MediaCache;
use crate::forks;
use crate::hub::{HubError, HubInner, HubResult, RewindRequest};
use crate::quick_reply;
use crate::session::{self, SessionShared};
use crate::turn::{self, StopReason, TurnCtl, TurnKind, TurnOutcome};
use codado_core::protocol::{
    DiscardMessagesResult, DiscardScope, EraseMessagesResult, RestoreMessagesResult, RewindFilesResult,
};
use codado_core::protocol::{AllowRule, CompactSessionResult, Event, NoticeLevel, PROMPT_HELPER_META_KEY, SendResult, SessionSnapshot, ShutdownMode};
use codado_core::{Delivery, Effort, MessageId, MessageOrigin, ModelRef, PermissionMode, QueuedMessage, SessionId, SessionStatus};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Answer to an abort: the user's queued messages it took out of the session.
pub(crate) type AbortReply = oneshot::Sender<HubResult<Vec<QueuedMessage>>>;

type CompactReply = oneshot::Sender<HubResult<CompactSessionResult>>;

/// A change to one queued message (`update_queued`, `remove_queued`, `promote_queued`).
#[derive(Debug)]
pub(crate) enum QueueEdit {
    Text(String),
    Remove,
    /// Deliver at the next step boundary of the running turn.
    Promote,
}

pub(crate) enum ActorCmd {
    Snapshot(oneshot::Sender<HubResult<(SessionSnapshot, u64)>>),
    Send { msg: QueuedMessage, reply: oneshot::Sender<HubResult<SendResult>> },
    /// Stops the running turn. Queued user messages are not run afterwards: they are removed from
    /// the session and handed back so the client can restore them into its composer.
    Abort(AbortReply),
    /// `archive_session` for this session: sets or clears `archived_at` (see `SessionHub::archive_session`).
    Archive { at: Option<i64>, reply: oneshot::Sender<HubResult<()>> },
    /// `abort` with `keep_agents`: stops this session's turn only. Its running agents keep working,
    /// and its wake budget is used up, so their reports wait for the user's next message.
    AbortOwn(AbortReply),
    SetModel { model: ModelRef, effort: Option<Effort>, reply: oneshot::Sender<HubResult<()>> },
    SetMode { mode: PermissionMode, reply: oneshot::Sender<HubResult<()>> },
    Rename { title: String, reply: oneshot::Sender<HubResult<()>> },
    SetMeta { meta: serde_json::Value, reply: oneshot::Sender<HubResult<()>> },
    Delete(oneshot::Sender<HubResult<()>>),
    /// Continue a turn that was interrupted by a daemon restart.
    Resume { note: bool },
    /// A note from the daemon (e.g. a background job ended: `system`): steered into a running
    /// turn, or queued for the next turn when idle; with `wake` it starts one,
    /// like an agent's report, unless the user pressed Stop and has not written since.
    Notify { text: String, origin: MessageOrigin, wake: bool },
    /// The report of this session's agent `agent` (a note from `subagent:<id>`), queued like a
    /// daemon note. With `wake` it starts a turn of an idle session, within `limits.agent_wakes`
    /// turns per user message (see `Actor::try_wake`).
    AgentReport { agent: SessionId, text: String, wake: bool },
    /// The session's parent became at least this strict: an agent may not stay looser.
    CapMode { mode: PermissionMode },
    /// The user pressed the desktop tool's stop hotkey while this session's turn had the
    /// indicator up between its desktop calls: the turn stops, as when the hotkey stops a call
    /// (`run_call`'s `stop_turn`).
    DesktopStop,
    /// Runs a closure on the live state, serialized with the other commands (see
    /// `HubInner::with_state`). Dropping it unrun means "not available".
    Edit(StateEdit),
    Shutdown { mode: ShutdownMode, reply: oneshot::Sender<()> },
    /// The remembered "allow always" rules.
    Rules(oneshot::Sender<HubResult<Vec<AllowRule>>>),
    RemoveRule { rule_id: String, reply: oneshot::Sender<HubResult<()>> },
    /// Edits a queued user message.
    EditQueued { message_id: MessageId, edit: QueueEdit, reply: oneshot::Sender<HubResult<()>> },
    /// Runs the last user turn again (`retry_turn`).
    Retry(oneshot::Sender<HubResult<()>>),
    /// Summarizes older turns into `Session.meta["compaction"]` (`compact_session`).
    Compact { focus: Option<String>, reply: CompactReply },
    /// Takes messages out of the context (`discard_messages`).
    Discard {
        message_id: MessageId,
        scope: DiscardScope,
        allow_summary_reset: bool,
        reply: oneshot::Sender<HubResult<DiscardMessagesResult>>,
    },
    /// Puts removed messages back (`restore_messages`).
    Restore { message_ids: Vec<MessageId>, allow_summary_reset: bool, reply: oneshot::Sender<HubResult<RestoreMessagesResult>> },
    /// Erases removed messages for good (`erase_messages`).
    Erase { message_ids: Vec<MessageId>, reply: oneshot::Sender<HubResult<EraseMessagesResult>> },
    /// Rewinds the files the session and its agents changed (`rewind_files`, crate::checkpoints).
    RewindFiles { request: RewindRequest, reply: oneshot::Sender<HubResult<RewindFilesResult>> },
    /// Reads the live state without copying it (daemon modules: the watchguard's digest). The
    /// closure answers through its own channel; dropping it unanswered means "not available".
    Inspect(Box<dyn FnOnce(&session::SessionState) + Send>),
    /// Atomic read-modify-write of one module-owned key of `Session.meta` (see `MetaEdit`).
    EditMeta { key: String, edit: MetaEdit, reply: oneshot::Sender<HubResult<Option<serde_json::Value>>> },
}

/// A closure over a session's live state (see `ActorCmd::Edit`).
pub(crate) type StateEdit = Box<dyn for<'a> FnOnce(&mut session::Guard<'a>) + Send>;

/// Computes the new value of a meta key from its current one (`None`: absent) and the events to
/// announce with it, under the session's lock. Returning `Ok(None)` removes the key. The session
/// is upserted (and persisted) only when the value changed; `updated_at` is left alone, so module
/// bookkeeping never reorders the session list.
pub(crate) type MetaEdit =
    Box<dyn FnOnce(Option<&serde_json::Value>) -> HubResult<(Option<serde_json::Value>, Vec<Event>)> + Send>;

impl ActorCmd {
    /// Answers a command that reached an actor whose session no longer exists.
    pub fn reject(self, err: impl Fn() -> HubError) {
        match self {
            ActorCmd::Snapshot(r) => drop(r.send(Err(err()))),
            ActorCmd::Send { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::Abort(r) | ActorCmd::AbortOwn(r) => drop(r.send(Err(err()))),
            ActorCmd::Archive { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::Delete(r) => drop(r.send(Err(err()))),
            ActorCmd::Rules(r) => drop(r.send(Err(err()))),
            ActorCmd::Retry(r) => drop(r.send(Err(err()))),
            ActorCmd::Compact { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::Discard { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::Restore { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::Erase { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::RewindFiles { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::SetModel { reply, .. }
            | ActorCmd::SetMode { reply, .. }
            | ActorCmd::Rename { reply, .. }
            | ActorCmd::SetMeta { reply, .. }
            | ActorCmd::RemoveRule { reply, .. }
            | ActorCmd::EditQueued { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::EditMeta { reply, .. } => drop(reply.send(Err(err()))),
            ActorCmd::Resume { .. }
            | ActorCmd::Notify { .. }
            | ActorCmd::AgentReport { .. }
            | ActorCmd::CapMode { .. }
            | ActorCmd::DesktopStop
            | ActorCmd::Edit(_)
            | ActorCmd::Inspect(_) => {}
            ActorCmd::Shutdown { reply, .. } => drop(reply.send(())),
        }
    }
}

struct RunningTurn {
    ctl: Arc<TurnCtl>,
    join: JoinHandle<TurnOutcome>,
}

/// A manual compaction (`compact_session`). The summarizer can take a minute and a half, so it
/// runs in its own task and the actor keeps answering meanwhile. No turn starts while it runs:
/// input sent meanwhile waits in the queue.
struct RunningCompaction {
    /// A child of `HubInner::compaction_stop`.
    cancel: CancellationToken,
    join: JoinHandle<HubResult<Compacted>>,
    reply: CompactReply,
}

/// The quick reply being asked for (`quick_reply`): one at a time, for every message it covers.
struct Asking {
    number: u64,
    cancel: CancellationToken,
    covers: Vec<MessageId>,
}

/// Queues a note for the model naming background jobs codado stopped: it still believes they run.
fn queue_jobs_note(shared: &SessionShared, jobs: &[codado_tools::JobInfo], why: &str) {
    if jobs.is_empty() {
        return;
    }
    let list: Vec<String> = jobs
        .iter()
        .take(10)
        .map(|j| format!("{} (`{}`)", j.id, j.command.lines().next().unwrap_or("").chars().take(200).collect::<String>()))
        .collect();
    let mut g = shared.lock();
    g.session.queued.push(QueuedMessage {
        id: codado_core::MessageId::new(),
        text: format!("{why}: {}. Start them again if they are still needed.", list.join(", ")),
        attachments: Vec::new(),
        delivery: Delivery::Steer,
        origin: MessageOrigin::System,
        created_at: codado_core::now_ms(),
        client_msg_id: None,
        keep_tools: false,
        quick_reply: None,
    });
    g.upserted();
}

struct Stopping {
    mode: ShutdownMode,
    replies: Vec<oneshot::Sender<()>>,
    grace_until: Option<Instant>,
}

pub(crate) struct Actor {
    hub: Arc<HubInner>,
    shared: Arc<SessionShared>,
    rx: mpsc::UnboundedReceiver<ActorCmd>,
    turn: Option<RunningTurn>,
    compaction: Option<RunningCompaction>,
    /// Aborts waiting for the turn (or the compaction) to end, with the messages each one took out
    /// of the queue.
    abort_waiters: Vec<(AbortReply, Vec<QueuedMessage>)>,
    stopping: Option<Stopping>,
    media: Arc<Mutex<MediaCache>>,
    last_activity: Instant,
    /// Agents' reports in the queue that may start a turn (see `try_wake`).
    wakeful: HashSet<MessageId>,
    /// The user pressed Stop and has not written since: a background job that ends starts no turn.
    stopped_by_user: bool,
    asking: Option<Asking>,
    /// Requests for quick replies still out: `asking`'s, and replaced ones that only report what
    /// they cost.
    replies: JoinSet<quick_reply::Done>,
    replies_asked: u64,
}

enum Next {
    Continue,
    Exit,
}

impl Actor {
    pub fn new(hub: Arc<HubInner>, shared: Arc<SessionShared>, rx: mpsc::UnboundedReceiver<ActorCmd>) -> Self {
        Self {
            hub,
            shared,
            rx,
            turn: None,
            compaction: None,
            abort_waiters: Vec::new(),
            stopping: None,
            media: Arc::new(Mutex::new(MediaCache::default())),
            last_activity: Instant::now(),
            wakeful: HashSet::new(),
            stopped_by_user: false,
            asking: None,
            replies: JoinSet::new(),
            replies_asked: 0,
        }
    }

    pub async fn run(mut self) {
        loop {
            let idle_at = (!self.busy() && self.stopping.is_none()).then(|| self.last_activity + self.hub.idle_timeout);
            let grace_at = self.stopping.as_ref().and_then(|s| s.grace_until);
            tokio::select! {
                biased;
                outcome = join_turn(&mut self.turn) => self.on_turn_end(outcome).await,
                done = join_compaction(&mut self.compaction) => self.on_compaction_end(done).await,
                Some(done) = self.replies.join_next(), if !self.replies.is_empty() => self.on_quick_reply(done).await,
                cmd = self.rx.recv() => match cmd {
                    Some(cmd) => {
                        self.last_activity = Instant::now();
                        if let Next::Exit = self.handle(cmd).await {
                            return;
                        }
                    }
                    None => {
                        // Nothing can reach the session any more; a turn still running ends
                        // unwatched, so its desktop indicator goes now.
                        if self.turn.take().is_some() {
                            codado_tools::desktop::turn_ended(&self.shared.id);
                        }
                        break;
                    }
                },
                _ = self.shared.persist.notified() => self.persist().await,
                _ = sleep_until(grace_at), if grace_at.is_some() => {
                    if let Some(s) = &mut self.stopping {
                        s.grace_until = None;
                    }
                    if let Some(t) = &self.turn {
                        t.ctl.stop(StopReason::Handoff);
                    }
                }
                _ = sleep_until(idle_at), if idle_at.is_some() => {
                    self.persist().await;
                    if self.hub.try_remove_idle(&self.shared, &self.rx) {
                        return;
                    }
                    self.last_activity = Instant::now();
                }
            }
            if !self.busy()
                && let Some(stopping) = self.stopping.take()
            {
                // Cancelled, so this only waits for what they cost.
                self.drop_quick_reply();
                while let Some(done) = self.replies.join_next().await {
                    self.on_quick_reply(done).await;
                }
                // Only now: a turn that went on until here still had them.
                let jobs = self.hub.jobs.running(&self.shared.id);
                queue_jobs_note(&self.shared, &jobs, "codado restarted, which stopped these background jobs");
                self.persist().await;
                self.hub.remove_actor(&self.shared);
                for r in stopping.replies {
                    let _ = r.send(());
                }
                self.drain_after_exit();
                return;
            }
        }
        self.persist().await;
    }

    async fn persist(&self) {
        let session = self.shared.lock().session.clone();
        if let Err(e) = self.shared.store.upsert_session(&session).await {
            tracing::error!(session = %session.id, "cannot persist session: {e}");
        }
    }

    fn drain_after_exit(&mut self) {
        self.rx.close();
        while let Ok(cmd) = self.rx.try_recv() {
            cmd.reject(|| HubError::ShuttingDown);
        }
    }

    /// A turn or a manual compaction is running.
    fn busy(&self) -> bool {
        self.turn.is_some() || self.compaction.is_some()
    }

    /// Asks for a quick reply to `new` and to whatever still waits for one (a request already out is
    /// replaced: one reply for several messages sent in a row). Only while a turn runs.
    fn ask_quick_reply(&mut self, new: Option<MessageId>) {
        let mut covers = self.drop_quick_reply();
        covers.extend(new);
        {
            let g = self.shared.lock();
            if self.turn.is_none() || !self.hub.config().quick_reply || g.session.meta.get(PROMPT_HELPER_META_KEY).is_some() {
                return;
            }
            covers.retain(|id| quick_reply::unanswered(&g, id));
        }
        if covers.is_empty() {
            return;
        }
        self.replies_asked += 1;
        let (number, cancel) = (self.replies_asked, CancellationToken::new());
        let (hub, shared, media) = (self.hub.clone(), self.shared.clone(), self.media.clone());
        self.replies.spawn(quick_reply::ask(hub, shared, media, number, covers.clone(), cancel.clone()));
        self.asking = Some(Asking { number, cancel, covers });
    }

    /// Gives up the quick reply being asked for, or held; returns the messages it was for.
    fn drop_quick_reply(&mut self) -> Vec<MessageId> {
        let held = self.shared.lock().held_reply.take().map_or_else(Vec::new, |h| h.covers);
        match self.asking.take() {
            Some(a) => {
                a.cancel.cancel();
                a.covers
            }
            None => held,
        }
    }

    async fn on_quick_reply(&mut self, done: Result<quick_reply::Done, JoinError>) {
        let done = match done {
            Ok(done) => done,
            Err(e) => {
                tracing::error!(session = %self.shared.id, "quick reply task failed: {e}");
                return;
            }
        };
        if let Some(asking) = self.asking.take_if(|a| a.number == done.number)
            && let Some(text) = done.text
        {
            quick_reply::place(&mut self.shared.lock(), asking.covers, text);
        }
        if let Some((model, usage)) = done.usage {
            let header = quick_reply::count(&mut self.shared.lock(), &model, &usage);
            if let Some(header) = header
                && let Err(e) = self.shared.store.update_message_header(&header).await
            {
                tracing::error!(session = %self.shared.id, "cannot persist message header: {e}");
            }
        }
    }

    fn start_turn(&mut self, kind: TurnKind) {
        let ctl = Arc::new(TurnCtl::new());
        {
            let mut g = self.shared.lock();
            g.activity.start_turn();
            g.set_status(SessionStatus::Running);
        }
        let join = tokio::spawn(turn::run(self.hub.clone(), self.shared.clone(), ctl.clone(), self.media.clone(), kind));
        self.turn = Some(RunningTurn { ctl, join });
        self.last_activity = Instant::now();
    }

    async fn on_turn_end(&mut self, outcome: Result<TurnOutcome, tokio::task::JoinError>) {
        if self.turn.take().is_none() {
            return;
        }
        // The desktop indicator a call of this turn left up (dimmed) goes with the turn.
        codado_tools::desktop::turn_ended(&self.shared.id);
        // The idle clock starts when the session goes idle, not at the last command: otherwise
        // every turn longer than the idle timeout would unload the session the moment it ends.
        self.last_activity = Instant::now();
        let outcome = outcome.unwrap_or_else(|e| {
            tracing::error!(session = %self.shared.id, "turn task failed: {e}");
            TurnOutcome::Failed(format!("internal error: {e}"))
        });
        let shutting_down = self.stopping.is_some();
        // An agent whose report lacks parts its type asks for goes on to write them (once): queued
        // here, so that its turn runs on and nobody takes the incomplete report meanwhile.
        if outcome != TurnOutcome::Interrupted {
            crate::agents::check_report(&self.hub, &self.shared, outcome == TurnOutcome::Completed);
        }
        let has_queue = session::has_pending_input(&self.shared.lock().session);
        // User input still queued when a turn ends asks for the next turn, whatever ended this
        // one: an abort already handed back everything queued before it (see `take_user_queue`),
        // so what is left was sent after it (or is the message of an interrupt). Only a turn
        // handed over to the next daemon keeps its queue for the resumed turn.
        let next_turn = has_queue && outcome != TurnOutcome::Interrupted;
        let stopping = shutting_down || self.hub.is_shutting_down();
        if next_turn && !shutting_down {
            // Straight into the next turn: the session never looks idle in between.
            self.start_turn(TurnKind::Fresh);
        } else if next_turn {
            self.leave_queue_to_next_daemon().await;
        } else if outcome == TurnOutcome::Completed && !stopping && self.try_wake() {
            // An agent's report arrived while the turn ran and was not delivered before it ended.
        } else {
            // Nothing is left that a quick reply would run beside.
            self.drop_quick_reply();
            let status = match &outcome {
                TurnOutcome::Interrupted => SessionStatus::Interrupted,
                TurnOutcome::Failed(_) => SessionStatus::Error,
                _ => SessionStatus::Idle,
            };
            {
                let mut g = self.shared.lock();
                g.set_status(status);
                g.mark_dirty();
            }
            // An agent reports to its parent (a turn handed over to the next daemon resumes there;
            // a stopping daemon leaves the report to the next one, see `agents::report_pending`).
            if outcome != TurnOutcome::Interrupted && !stopping {
                crate::agents::turn_ended(self.hub.clone(), self.shared.clone()).await;
            }
        }
        // The turn they stopped is over (a turn started afterwards runs input sent later).
        for (w, returned) in self.abort_waiters.drain(..) {
            let _ = w.send(Ok(returned));
        }
        if outcome == TurnOutcome::Aborted {
            self.notice_running_jobs();
        }
    }

    /// Stops the running turn (or compaction). Without `keep_agents` the session's running agents
    /// stop too: one kill switch. With it they keep working, and the wake budget is used up so their
    /// reports wait in the queue until the user writes again (which renews it): a session the user
    /// stopped does not start again behind their back.
    async fn abort(&mut self, reply: AbortReply, keep_agents: bool) {
        if keep_agents {
            let budget = self.hub.config().limits.agent_wakes;
            let mut g = self.shared.lock();
            if session::agent_wakes_used(&g.session.meta) < budget {
                session::set_agent_wakes_used(&mut g.session.meta, budget);
                g.upserted();
            }
        } else {
            crate::agents::stop_agents(self.hub.clone(), self.shared.id.clone()).await;
        }
        self.stopped_by_user = true;
        self.wakeful.clear();
        self.drop_quick_reply();
        let returned = self.take_user_queue();
        match (&self.turn, &self.compaction) {
            (Some(t), _) => {
                t.ctl.stop(StopReason::Abort);
                self.abort_waiters.push((reply, returned));
            }
            (None, Some(c)) => {
                c.cancel.cancel();
                self.abort_waiters.push((reply, returned));
                self.notice_running_jobs();
            }
            (None, None) => {
                let _ = reply.send(Ok(returned));
                self.notice_running_jobs();
            }
        }
    }

    /// Starts a turn for agents' reports waiting in the queue, if one of them may wake the session
    /// and the wake budget allows it: `limits.agent_wakes` report-started turns per user message
    /// (the count lives in the meta, so a restart does not reset it). Out of budget, the reports
    /// wait like any note, and a notice says so. Returns whether a turn started.
    fn try_wake(&mut self) -> bool {
        if self.busy() || self.stopping.is_some() || self.hub.is_shutting_down() {
            return false;
        }
        let budget = self.hub.config().limits.agent_wakes;
        let mut g = self.shared.lock();
        let queued: HashSet<&MessageId> = g.session.queued.iter().map(|q| &q.id).collect();
        self.wakeful.retain(|id| queued.contains(id));
        if self.wakeful.is_empty() {
            return false;
        }
        let used = session::agent_wakes_used(&g.session.meta);
        if used >= budget {
            self.wakeful.clear();
            g.emit(Event::Notice {
                session_id: Some(self.shared.id.clone()),
                level: NoticeLevel::Info,
                message: format!(
                    "Something finished and is waiting in this session: agents and background jobs already started {used} turn(s) since your last message (limits.agent_wakes = {budget}). Send a message to continue."
                ),
            });
            return false;
        }
        session::set_agent_wakes_used(&mut g.session.meta, used + 1);
        g.upserted();
        drop(g);
        self.wakeful.clear();
        self.start_turn(TurnKind::Fresh);
        true
    }

    /// Changes the permission mode. Becoming read-only stops the session's background jobs, and
    /// becoming stricter tightens its agents (never looser than their parent); a looser mode
    /// leaves them as they are.
    async fn apply_mode(&mut self, mode: PermissionMode) {
        let before = {
            let mut g = self.shared.lock();
            let before = g.session.permission_mode;
            g.session.permission_mode = mode;
            g.touch();
            g.upserted();
            before
        };
        // Read-only means nothing keeps changing the workspace: a background job started earlier
        // (when the mode allowed it) is stopped, and the user is told.
        if mode == PermissionMode::ReadOnly && before != PermissionMode::ReadOnly {
            let stopped = self.hub.jobs.kill_running(&self.shared.id).await;
            if !stopped.is_empty() {
                queue_jobs_note(&self.shared, &stopped, "The session became read-only, which stopped these background jobs");
                self.notice(
                    NoticeLevel::Warn,
                    format!(
                        "Stopped {} background job(s): the session is now read-only. Their output is still available with job_output.",
                        stopped.len()
                    ),
                );
            }
        }
        if crate::agents::strictness(mode) > crate::agents::strictness(before) {
            self.hub.spawn_background(crate::agents::cap_agent_modes(self.hub.clone(), self.shared.id.clone(), mode));
        }
    }

    /// The daemon is stopping with user input still queued: takes it into the history now. The
    /// next daemon then answers it (it continues sessions that end with a user message) instead
    /// of resuming a turn that had finished, or of leaving it queued in an idle session.
    async fn leave_queue_to_next_daemon(&self) {
        turn::deliver_queued(&self.shared, |_| true).await;
        let mut g = self.shared.lock();
        g.set_status(SessionStatus::Interrupted);
        g.mark_dirty();
    }

    async fn on_compaction_end(&mut self, done: Result<HubResult<Compacted>, JoinError>) {
        let Some(compaction) = self.compaction.take() else {
            return;
        };
        self.last_activity = Instant::now();
        let result = match done {
            Ok(Ok(done)) => {
                // No step ran: the summary counts on the latest assistant message.
                self.add_side_usage(None, done.usage.as_slice()).await;
                // The task stored its own copy of the session, and a change the actor made
                // meanwhile (a queued message, a rename) may have been stored before it: the
                // latest state goes last.
                self.persist().await;
                Ok(done.result)
            }
            Ok(Err(e)) => Err(e),
            Err(e) => {
                tracing::error!(session = %self.shared.id, "compaction task failed: {e}");
                Err(HubError::Internal(format!("compaction failed: {e}")))
            }
        };
        let _ = compaction.reply.send(result);
        // Input sent during the compaction (after an abort of it: sent since) starts its turn now.
        // A stopping daemon cancels compactions before its `Shutdown` reaches the actor, so a
        // compaction ending now may be the first sign of the stop.
        if session::has_pending_input(&self.shared.lock().session) {
            if self.stopping.is_none() && !self.hub.is_shutting_down() {
                self.start_turn(TurnKind::Fresh);
            } else {
                self.leave_queue_to_next_daemon().await;
            }
        } else {
            // An agent's report that arrived during the compaction may start its turn now.
            self.try_wake();
        }
        for (w, returned) in self.abort_waiters.drain(..) {
            let _ = w.send(Ok(returned));
        }
    }

    /// Stopping a turn does not stop the background jobs it started: say which ones keep running.
    fn notice_running_jobs(&self) {
        let running = self.hub.jobs.running(&self.shared.id);
        if running.is_empty() {
            return;
        }
        let names: Vec<String> = running
            .iter()
            .take(5)
            .map(|j| {
                let first = j.command.lines().next().unwrap_or("").chars().take(60).collect::<String>();
                format!("{} (`{first}`)", j.id)
            })
            .collect();
        let more = if running.len() > names.len() { format!(" and {} more", running.len() - names.len()) } else { String::new() };
        self.notice(
            NoticeLevel::Info,
            format!("Stopped. Background job(s) still running: {}{more}. Stop them with job_kill, or let the agent do it.", names.join(", ")),
        );
    }

    fn notice(&self, level: NoticeLevel, message: String) {
        self.shared.lock().emit(Event::Notice { session_id: Some(self.shared.id.clone()), level, message });
    }

    /// Removes the user's queued messages from the session (daemon notes stay; they ride along
    /// with the next turn) and announces it. An abort hands them back instead of running them
    /// later or leaving them stranded in the queue.
    fn take_user_queue(&mut self) -> Vec<QueuedMessage> {
        let mut g = self.shared.lock();
        if !session::has_pending_input(&g.session) {
            return Vec::new();
        }
        let (returned, kept): (Vec<QueuedMessage>, Vec<QueuedMessage>) =
            std::mem::take(&mut g.session.queued).into_iter().partition(|q| !session::is_daemon_note(&q.origin));
        g.session.queued = kept;
        g.touch();
        g.upserted();
        g.emit(Event::Notice {
            session_id: Some(self.shared.id.clone()),
            level: NoticeLevel::Info,
            message: returned_notice(&returned),
        });
        returned
    }

    /// Changes one queued user message. Daemon notes cannot be edited, and a message that was
    /// delivered meanwhile is no longer in the queue (`not_found`).
    fn edit_queued(&mut self, id: &MessageId, edit: QueueEdit) -> HubResult<()> {
        let mut g = self.shared.lock();
        let Some(pos) = g.session.queued.iter().position(|q| &q.id == id && !session::is_daemon_note(&q.origin)) else {
            return Err(HubError::NotFound(format!("queued message {id} not found (it may have been delivered already)")));
        };
        let promote = matches!(edit, QueueEdit::Promote);
        let mine = g.session.queued[pos].origin == MessageOrigin::User;
        match edit {
            QueueEdit::Text(text) => {
                if text.trim().is_empty() && g.session.queued[pos].attachments.is_empty() {
                    return Err(HubError::Invalid("message is empty".into()));
                }
                g.session.queued[pos].text = text;
                g.session.queued[pos].quick_reply = None;
            }
            QueueEdit::Remove => {
                g.session.queued.remove(pos);
            }
            QueueEdit::Promote => {
                g.session.queued[pos].delivery = Delivery::Steer;
                g.session.queued[pos].keep_tools = false;
            }
        }
        g.touch();
        g.upserted();
        drop(g);
        // The words a quick reply answers changed, or are gone.
        if mine && !promote {
            self.ask_quick_reply(Some(id.clone()));
        }
        // "Steer now" on a queued message: a long shell call of the running turn moves to the background.
        if promote && let Some(t) = &self.turn {
            t.ctl.detach_tools();
            t.ctl.end_waits();
        }
        // A promoted message waiting while no turn runs (an older daemon could leave one) starts
        // a turn now; during a compaction it waits for the compaction to end.
        if promote && !self.busy() && self.stopping.is_none() && session::has_pending_input(&self.shared.lock().session) {
            self.start_turn(TurnKind::Fresh);
        }
        Ok(())
    }

    /// `retry_turn`: marks the trailing failed or stopped answers discarded (kept and shown, never
    /// sent to the model again; see `turn::retry_plan`) and starts a turn that continues from the
    /// last answer that did not fail, or answers the user's message again. The user's message is
    /// not repeated.
    async fn retry(&mut self) -> HubResult<()> {
        if self.stopping.is_some() {
            return Err(HubError::ShuttingDown);
        }
        if self.turn.is_some() {
            return Err(HubError::Invalid("the session is running; stop it before retrying".into()));
        }
        if self.compaction.is_some() {
            return Err(HubError::Invalid("the session is compacting; retry when it is done".into()));
        }
        let headers: Vec<codado_core::Message> = {
            let mut g = self.shared.lock();
            let discard = turn::retry_plan(&g.messages).map_err(HubError::Invalid)?;
            let mut headers = Vec::with_capacity(discard.len());
            for &i in &discard {
                let m = &mut g.messages[i];
                m.discarded = true;
                headers.push(codado_core::Message { parts: Vec::new(), ..m.clone() });
            }
            if !headers.is_empty() {
                crate::situation::forget(&mut g.session.meta);
                let message_ids = headers.iter().map(|h| h.id.clone()).collect();
                g.emit(Event::MessagesDiscarded { session_id: self.shared.id.clone(), message_ids, removed_at: None });
            }
            headers
        };
        if !headers.is_empty() {
            // The discarded answers' desktop images are no longer sent (see `forget_images`).
            codado_tools::desktop::forget_images(&self.shared.id);
        }
        // Stored before the new turn appends anything, so a restart never sends them again.
        for header in &headers {
            if let Err(e) = self.shared.store.update_message_header(header).await {
                tracing::error!(session = %self.shared.id, "cannot persist discarded message: {e}");
            }
        }
        self.start_turn(TurnKind::Fresh);
        Ok(())
    }

    /// Why the history cannot be changed now, if so. Removing and restoring run on an idle session
    /// only, like `retry_turn`: a turn holds indices into the messages and builds on what they say.
    fn refuse_history_change(&self) -> HubResult<()> {
        if self.stopping.is_some() {
            return Err(HubError::ShuttingDown);
        }
        if self.turn.is_some() {
            return Err(HubError::Invalid("the session is running; stop it first".into()));
        }
        if self.compaction.is_some() {
            return Err(HubError::Invalid("the session is compacting; try again when it is done".into()));
        }
        if session::has_pending_input(&self.shared.lock().session) {
            return Err(HubError::Invalid("messages are waiting to be sent; remove them first".into()));
        }
        Ok(())
    }

    /// `discard_messages` (docs/FORKS_PLAN.md): marks the messages discarded, tells the model about
    /// work that was not undone, stops the agents of removed `task` calls, measures the context again.
    async fn discard(&mut self, message_id: MessageId, scope: DiscardScope, allow_summary_reset: bool) -> HubResult<DiscardMessagesResult> {
        self.discard_with(message_id, scope, allow_summary_reset, None).await
    }

    /// `discard`; with `rewound`, the removal came with a rewind of the files, which says which
    /// changed files it covered: the note and `changed_files` name only the others.
    async fn discard_with(
        &mut self,
        message_id: MessageId,
        scope: DiscardScope,
        allow_summary_reset: bool,
        rewound: Option<&(dyn Fn(&str) -> bool + Sync)>,
    ) -> HubResult<DiscardMessagesResult> {
        self.refuse_history_change()?;
        let removed_at = codado_core::now_ms();
        let (result, headers, session, calls) = {
            let mut g = self.shared.lock();
            let range = forks::removal_range(&g.messages, &message_id, scope)?;
            let indices = forks::removed_indices(&g.messages, range.clone(), scope);
            let summary_reset = forks::touches_summary(&g.session.meta, indices.iter().map(|&i| g.messages[i].seq));
            if summary_reset && !allow_summary_reset {
                return Err(HubError::Invalid(forks::SUMMARY_RESET_NEEDED.into()));
            }
            let mut changed_files = crate::compact::modified_paths(&g.messages[range.clone()]);
            let note = match rewound {
                Some(covered) => {
                    changed_files.retain(|f| !covered(f));
                    forks::queued_rewound_removal_note(&g.messages[range.clone()], removed_at, covered)
                }
                None => forks::queued_removal_note(&g.messages[range.clone()], removed_at),
            };
            let calls = forks::task_calls(&g.messages[range.clone()]);
            let draft = indices.iter().find_map(|&i| forks::draft_of(&g.messages[i]));
            let mut headers = Vec::with_capacity(indices.len());
            for &i in &indices {
                let m = &mut g.messages[i];
                m.discarded = true;
                m.removed_at = Some(removed_at);
                headers.push(codado_core::Message { parts: Vec::new(), ..m.clone() });
            }
            if summary_reset {
                forks::reset_summary(&mut g);
            }
            crate::situation::forget(&mut g.session.meta);
            g.session.queued.extend(note);
            if g.session.status != SessionStatus::Idle {
                g.set_status(SessionStatus::Idle);
            }
            let message_ids: Vec<MessageId> = headers.iter().map(|h| h.id.clone()).collect();
            g.emit(Event::MessagesDiscarded {
                session_id: self.shared.id.clone(),
                message_ids: message_ids.clone(),
                removed_at: Some(removed_at),
            });
            let context_tokens = {
                let media = self.media.lock().unwrap_or_else(|e| e.into_inner());
                forks::refresh_context(&self.hub, &mut g, &media)
            };
            g.touch();
            g.upserted();
            let result = DiscardMessagesResult { message_ids, removed_at, changed_files, summary_reset, draft, context_tokens };
            (result, headers, g.session.clone(), calls)
        };
        // The images of the removed messages are no longer sent: a desktop call sends a full image
        // of its app again rather than a part of one the model may no longer have (also for
        // `agent_manage` clear and a rewind of the conversation, which remove messages this way).
        codado_tools::desktop::forget_images(&self.shared.id);
        self.store_history_change(&headers, &session).await;
        if !calls.is_empty() {
            self.hub.spawn_background(crate::agents::silence_agents(self.hub.clone(), self.shared.id.clone(), calls));
        }
        Ok(result)
    }

    /// `restore_messages`: everything the given messages' removals took out comes back, and the
    /// note about them is withdrawn if the model has not seen it yet.
    async fn restore(&mut self, message_ids: Vec<MessageId>, allow_summary_reset: bool) -> HubResult<RestoreMessagesResult> {
        self.refuse_history_change()?;
        let wanted: HashSet<&MessageId> = message_ids.iter().collect();
        let (result, headers, session) = {
            let mut g = self.shared.lock();
            let indices: Vec<usize> = g.messages.iter().enumerate().filter(|(_, m)| wanted.contains(&m.id)).map(|(i, _)| i).collect();
            if indices.len() != wanted.len() {
                return Err(HubError::NotFound("some of these messages do not exist".into()));
            }
            if indices.iter().any(|&i| g.messages[i].removed_at.is_none()) {
                return Err(HubError::Invalid("only messages removed from the context can be restored".into()));
            }
            let summary_reset = forks::touches_summary(&g.session.meta, indices.iter().map(|&i| g.messages[i].seq));
            if summary_reset && !allow_summary_reset {
                return Err(HubError::Invalid(forks::SUMMARY_RESET_NEEDED.into()));
            }
            let mut notes = HashSet::new();
            let mut headers = Vec::with_capacity(indices.len());
            for &i in &indices {
                let m = &mut g.messages[i];
                notes.extend(m.removed_at.map(|at| format!("{}{at}", forks::REMOVAL_NOTE_PREFIX)));
                m.discarded = false;
                m.removed_at = None;
                headers.push(codado_core::Message { parts: Vec::new(), ..m.clone() });
            }
            g.session.queued.retain(|q| !q.client_msg_id.as_ref().is_some_and(|c| notes.contains(c)));
            if summary_reset {
                forks::reset_summary(&mut g);
            }
            crate::situation::forget(&mut g.session.meta);
            let ids: Vec<MessageId> = headers.iter().map(|h| h.id.clone()).collect();
            g.emit(Event::MessagesRestored { session_id: self.shared.id.clone(), message_ids: ids.clone() });
            let context_tokens = {
                let media = self.media.lock().unwrap_or_else(|e| e.into_inner());
                forks::refresh_context(&self.hub, &mut g, &media)
            };
            g.touch();
            g.upserted();
            (RestoreMessagesResult { message_ids: ids, summary_reset, context_tokens }, headers, g.session.clone())
        };
        self.store_history_change(&headers, &session).await;
        Ok(result)
    }

    /// `erase_messages`: the content of removed messages goes for good; each row stays with its
    /// spend. Safe while a turn runs: discarded messages are no part of it.
    async fn erase(&mut self, message_ids: Vec<MessageId>) -> HubResult<EraseMessagesResult> {
        if self.stopping.is_some() {
            return Err(HubError::ShuttingDown);
        }
        let wanted: HashSet<&MessageId> = message_ids.iter().collect();
        let originals: Vec<codado_core::Message> = {
            let mut g = self.shared.lock();
            let indices: Vec<usize> = g.messages.iter().enumerate().filter(|(_, m)| wanted.contains(&m.id)).map(|(i, _)| i).collect();
            if indices.len() != wanted.len() {
                return Err(HubError::NotFound("some of these messages do not exist".into()));
            }
            if indices.iter().any(|&i| !g.messages[i].discarded) {
                return Err(HubError::Invalid("remove a message from the context before erasing it".into()));
            }
            let mut originals = Vec::with_capacity(indices.len());
            for &i in &indices {
                originals.push(g.messages[i].clone());
                g.messages[i].parts.clear();
            }
            g.emit(Event::MessagesErased { session_id: self.shared.id.clone(), message_ids: message_ids.clone() });
            originals
        };
        for m in &originals {
            if let Err(e) = self.shared.store.erase_message(m).await {
                tracing::error!(session = %self.shared.id, "cannot erase a message: {e}");
                return Err(HubError::Internal(format!("cannot erase a message: {e}")));
            }
        }
        Ok(EraseMessagesResult { message_ids })
    }

    /// `rewind_files` (docs/CHECKPOINTS_PLAN.md): puts the files back as the plan says, records the
    /// rewind for undo and queues the note for the model; with `conversation`, the message and
    /// everything after it then leave the context (checked before any file is touched).
    async fn rewind_files(&mut self, req: RewindRequest) -> HubResult<RewindFilesResult> {
        self.refuse_history_change()?;
        crate::checkpoints::refuse_running_agents(&self.hub, &self.shared.id)?;
        let anchor = {
            let g = self.shared.lock();
            let anchor = crate::checkpoints::anchor(&g, req.message_id.as_ref(), req.rewind_id.as_deref())?;
            if req.conversation {
                let Some(id) = &req.message_id else {
                    return Err(HubError::Invalid("rewinding the conversation needs a message_id".into()));
                };
                let range = forks::removal_range(&g.messages, id, DiscardScope::FromHere)?;
                let indices = forks::removed_indices(&g.messages, range, DiscardScope::FromHere);
                let summary_reset = forks::touches_summary(&g.session.meta, indices.iter().map(|&i| g.messages[i].seq));
                if summary_reset && !req.allow_summary_reset {
                    return Err(HubError::Invalid(forks::SUMMARY_RESET_NEEDED.into()));
                }
            }
            anchor
        };
        let rewind_id = crate::checkpoints::new_rewind_id();
        let applied = crate::checkpoints::apply(&self.hub, &anchor, &req.overwrite, &req.skip, &rewind_id).await?;
        if applied.result.rewind_id.is_some() {
            let session = {
                let mut g = self.shared.lock();
                crate::checkpoints::book(&mut g, &anchor, &rewind_id, &applied);
                g.session.clone()
            };
            if let Err(e) = self.shared.store.upsert_session(&session).await {
                tracing::error!(session = %self.shared.id, "cannot persist the session: {e}");
            }
        }
        let mut result = applied.result;
        if req.conversation
            && let Some(message_id) = req.message_id
        {
            let (covered, cwd) = (applied.covered, anchor.cwd);
            let rewound = move |p: &str| crate::checkpoints::covers(&covered, &cwd, p);
            result.discarded =
                Some(self.discard_with(message_id, DiscardScope::FromHere, req.allow_summary_reset, Some(&rewound)).await?);
        }
        Ok(result)
    }

    /// Stored before the command answers, so a restart never sends removed messages again.
    async fn store_history_change(&self, headers: &[codado_core::Message], session: &codado_core::Session) {
        for header in headers {
            if let Err(e) = self.shared.store.update_message_header(header).await {
                tracing::error!(session = %self.shared.id, "cannot persist a changed message: {e}");
            }
        }
        if let Err(e) = self.shared.store.upsert_session(session).await {
            tracing::error!(session = %self.shared.id, "cannot persist the session: {e}");
        }
    }

    /// Starts a manual compaction in its own task (see `RunningCompaction`); `on_compaction_end`
    /// answers `reply`.
    fn compact(&mut self, focus: Option<String>, reply: CompactReply) {
        let refused = if self.stopping.is_some() {
            HubError::ShuttingDown
        } else if self.turn.is_some() {
            HubError::Invalid("the session is running; stop it before compacting".into())
        } else if self.compaction.is_some() {
            HubError::Invalid("the session is already compacting".into())
        } else {
            let window = {
                let g = self.shared.lock();
                let info = self.hub.providers().model_info(&g.session.model);
                crate::compact::effective_context_window(info.as_ref())
            };
            let params = crate::compact::CompactParams {
                focus,
                keep_budget_tokens: crate::compact::default_keep_budget(window),
                allow_mid_turn: true,
                force: true,
                up_to_index: None,
                on_failure: crate::compact::OnSummaryFailure::Fallback,
                put_back: crate::compact::PutBack::Everything,
            };
            let cancel = self.hub.compaction_stop.child_token();
            let (hub, shared, media, token) = (self.hub.clone(), self.shared.clone(), self.media.clone(), cancel.clone());
            let join = tokio::spawn(async move { crate::compact::compact_session(&hub, &shared, &media, params, token).await });
            self.compaction = Some(RunningCompaction { cancel, join, reply });
            return;
        };
        let _ = reply.send(Err(refused));
    }

    /// Counts `usages` with `session::add_side_usage` and stores the message header it changed.
    async fn add_side_usage(&self, message_id: Option<&MessageId>, usages: &[codado_core::Usage]) {
        let header = session::add_side_usage(&mut self.shared.lock(), message_id, usages);
        if let Some(header) = header
            && let Err(e) = self.shared.store.update_message_header(&header).await
        {
            tracing::error!(session = %self.shared.id, "cannot persist message header: {e}");
        }
    }

    async fn handle(&mut self, cmd: ActorCmd) -> Next {
        match cmd {
            ActorCmd::Snapshot(reply) => {
                let _ = reply.send(Ok(self.shared.snapshot()));
            }
            ActorCmd::Send { msg, reply } => {
                if self.stopping.is_some() {
                    let _ = reply.send(Err(HubError::ShuttingDown));
                    return Next::Continue;
                }
                let id = msg.id.clone();
                let delivery = msg.delivery;
                let mut g = self.shared.lock();
                if let Some(earlier) = msg.client_msg_id.as_deref().and_then(|c| session::find_client_msg(&g, c)) {
                    drop(g);
                    let _ = reply.send(Ok(earlier));
                    return Next::Continue;
                }
                // A message from the user (or from this session's parent, for an agent) renews the
                // budget of turns its agents' reports may start.
                let from_user = matches!(msg.origin, MessageOrigin::User | MessageOrigin::Session(_));
                self.stopped_by_user &= !from_user;
                if from_user && session::agent_wakes_used(&g.session.meta) > 0 {
                    session::set_agent_wakes_used(&mut g.session.meta, 0);
                }
                // At once, not when it enters the history: a queued message is the user acting now.
                if msg.origin == MessageOrigin::User {
                    g.session.last_user_at = Some(msg.created_at);
                    // After a stop by the desktop tool's hotkey, the user writing is the go-ahead.
                    codado_tools::desktop::resume();
                }
                let note = session::is_daemon_note(&msg.origin);
                let steer_now = delivery == Delivery::Steer && msg.origin == MessageOrigin::User && !msg.keep_tools;
                // An interrupt starts a turn that answers at once.
                let quick = (msg.origin == MessageOrigin::User && delivery != Delivery::Interrupt).then(|| id.clone());
                g.session.queued.push(msg);
                g.touch();
                match &self.turn {
                    // Whatever its delivery, it waits for the compaction (`on_compaction_end`).
                    None if self.compaction.is_some() => {
                        g.upserted();
                        drop(g);
                        let _ = reply.send(Ok(SendResult { message_id: id, queued: true, duplicate: false }));
                    }
                    None => {
                        drop(g);
                        self.start_turn(TurnKind::Fresh);
                        let _ = reply.send(Ok(SendResult { message_id: id, queued: false, duplicate: false }));
                    }
                    Some(t) => {
                        g.upserted();
                        drop(g);
                        let queued = delivery != Delivery::Interrupt;
                        if delivery == Delivery::Interrupt {
                            t.ctl.stop(StopReason::Interrupt);
                        } else if !note {
                            // An `agent_wait` in the running turn returns so the turn can answer it.
                            t.ctl.user_input();
                        }
                        if delivery == Delivery::Steer && from_user {
                            t.ctl.end_waits();
                        }
                        if steer_now {
                            // "Steer now": a long shell call moves to the background.
                            t.ctl.detach_tools();
                        }
                        let _ = reply.send(Ok(SendResult { message_id: id, queued, duplicate: false }));
                        if quick.is_some() {
                            self.ask_quick_reply(quick);
                        }
                    }
                }
            }
            ActorCmd::Abort(reply) => self.abort(reply, false).await,
            ActorCmd::AbortOwn(reply) => self.abort(reply, true).await,
            ActorCmd::SetModel { model, effort, reply } => {
                let mut g = self.shared.lock();
                let has_history = !g.messages.is_empty();
                let model_changed = g.session.model != model;
                let effort_changed = effort.is_some_and(|e| e != g.session.effort);
                if has_history && (model_changed || effort_changed) {
                    let what = if model_changed {
                        format!(
                            "Switched to {model}: the next request cannot reuse the provider's prompt cache (full input price), and reasoning from the previous model is not replayed."
                        )
                    } else {
                        "Changed the effort level: the next request likely misses the provider's prompt cache.".to_owned()
                    };
                    g.emit(Event::Notice { session_id: Some(self.shared.id.clone()), level: NoticeLevel::Warn, message: what });
                }
                g.session.model = model;
                if let Some(e) = effort {
                    g.session.effort = e;
                }
                g.touch();
                g.upserted();
                if (model_changed || effort_changed) && let Some(t) = &self.turn {
                    t.ctl.model_changed.notify_waiters();
                }
                let _ = reply.send(Ok(()));
            }
            ActorCmd::SetMode { mode, reply } => {
                self.apply_mode(mode).await;
                let _ = reply.send(Ok(()));
            }
            ActorCmd::DesktopStop => {
                if let Some(t) = &self.turn {
                    t.ctl.stop(StopReason::Abort);
                    self.drop_quick_reply();
                    self.notice(NoticeLevel::Info, "Stopped: the desktop stop hotkey was pressed. Desktop control stays paused until you send a message.".to_owned());
                }
            }
            ActorCmd::CapMode { mode } => {
                let current = self.shared.lock().session.permission_mode;
                if crate::agents::strictness(mode) > crate::agents::strictness(current) {
                    self.apply_mode(mode).await;
                }
            }
            ActorCmd::Archive { at, reply } => {
                if self.turn.is_some() || self.compaction.is_some() {
                    let _ = reply.send(Err(HubError::Invalid("the session is running; stop it first".into())));
                } else {
                    // Not `touch`: archiving is not activity, and must not move the session in lists.
                    let mut g = self.shared.lock();
                    g.session.archived_at = at;
                    g.upserted();
                    let _ = reply.send(Ok(()));
                }
            }
            ActorCmd::Rename { title, reply } => {
                let mut g = self.shared.lock();
                g.session.title = title;
                g.touch();
                g.upserted();
                let _ = reply.send(Ok(()));
            }
            ActorCmd::SetMeta { meta, reply } => {
                let mut g = self.shared.lock();
                match session::merge_meta(&g.session.meta, meta) {
                    Ok(m) => {
                        g.session.meta = m;
                        g.touch();
                        g.upserted();
                        let _ = reply.send(Ok(()));
                    }
                    Err(e) => {
                        let _ = reply.send(Err(HubError::Invalid(e)));
                    }
                }
            }
            ActorCmd::Inspect(f) => {
                let g = self.shared.lock();
                f(&g);
            }
            ActorCmd::EditMeta { key, edit, reply } => {
                let mut g = self.shared.lock();
                let old = g.session.meta.get(&key).cloned();
                let result = edit(old.as_ref()).map(|(new, events)| {
                    if new != old {
                        let meta = session::ensure_object(&mut g.session.meta);
                        match &new {
                            Some(v) => meta.insert(key, v.clone()),
                            None => meta.remove(&key),
                        };
                        g.upserted();
                    }
                    for ev in events {
                        g.emit(ev);
                    }
                    new
                });
                let _ = reply.send(result);
            }
            ActorCmd::Delete(reply) => {
                if let Some(t) = self.turn.take() {
                    t.ctl.stop(StopReason::Abort);
                    let mut join = t.join;
                    if tokio::time::timeout(Duration::from_secs(10), &mut join).await.is_err() {
                        join.abort();
                    }
                    // Ended without `on_turn_end`: the desktop indicator it left goes too.
                    codado_tools::desktop::turn_ended(&self.shared.id);
                }
                // Ended before the rows go: its last write would store the session again.
                if let Some(RunningCompaction { cancel, mut join, reply }) = self.compaction.take() {
                    cancel.cancel();
                    if tokio::time::timeout(Duration::from_secs(10), &mut join).await.is_err() {
                        join.abort();
                    }
                    let _ = reply.send(Err(HubError::SessionNotFound(self.shared.id.clone())));
                }
                self.replies.shutdown().await;
                let result = self.hub.finish_delete(&self.shared).await;
                for (w, returned) in self.abort_waiters.drain(..) {
                    let _ = w.send(Ok(returned));
                }
                let _ = reply.send(result);
                self.rx.close();
                while let Ok(cmd) = self.rx.try_recv() {
                    let id = self.shared.id.clone();
                    cmd.reject(|| HubError::SessionNotFound(id.clone()));
                }
                return Next::Exit;
            }
            ActorCmd::AgentReport { agent, text, wake } => {
                // Queued even while the daemon stops: the queue is stored with the session, and
                // the report was already marked delivered in the agent.
                let delivery = if self.turn.is_some() { Delivery::Steer } else { Delivery::Queue };
                let msg = crate::agents::report_message(&agent, text, delivery);
                if wake {
                    self.wakeful.insert(msg.id.clone());
                }
                {
                    let mut g = self.shared.lock();
                    g.session.queued.push(msg);
                    g.touch();
                    g.upserted();
                }
                // A running turn takes it at its next step (or wakes after it, see `on_turn_end`).
                self.try_wake();
            }
            ActorCmd::Edit(f) => {
                let mut g = self.shared.lock();
                f(&mut g);
            }
            ActorCmd::Notify { text, origin, wake } => {
                if self.stopping.is_none() {
                    let delivery = if self.turn.is_some() { Delivery::Steer } else { Delivery::Queue };
                    let msg = QueuedMessage {
                        id: codado_core::MessageId::new(),
                        text,
                        attachments: Vec::new(),
                        delivery,
                        origin,
                        created_at: codado_core::now_ms(),
                        client_msg_id: None,
                        keep_tools: false,
                        quick_reply: None,
                    };
                    let mut g = self.shared.lock();
                    // An agent's session answers its parent once: it waits for its jobs itself.
                    let wake = wake && !self.stopped_by_user && g.session.meta.get("agent").is_none();
                    if wake {
                        self.wakeful.insert(msg.id.clone());
                    }
                    g.session.queued.push(msg);
                    g.touch();
                    g.upserted();
                    drop(g);
                    if wake {
                        self.try_wake();
                    }
                }
            }
            ActorCmd::Resume { note } => {
                // Resumes reach the actor before any client can, so before any compaction.
                if !self.busy() && self.stopping.is_none() {
                    self.start_turn(TurnKind::Resume { note });
                }
            }
            ActorCmd::Rules(reply) => {
                let rules = self.shared.lock().rules();
                let _ = reply.send(Ok(rules.iter().map(crate::permissions::PermissionRule::wire).collect()));
            }
            ActorCmd::RemoveRule { rule_id, reply } => {
                let removed = self.shared.lock().remove_rule(&rule_id);
                let _ = reply.send(if removed {
                    Ok(())
                } else {
                    Err(HubError::NotFound(format!("allow rule {rule_id} not found")))
                });
            }
            ActorCmd::EditQueued { message_id, edit, reply } => {
                let result = self.edit_queued(&message_id, edit);
                let _ = reply.send(result);
            }
            ActorCmd::Retry(reply) => {
                let result = self.retry().await;
                let _ = reply.send(result);
            }
            ActorCmd::Compact { focus, reply } => self.compact(focus, reply),
            ActorCmd::Discard { message_id, scope, allow_summary_reset, reply } => {
                let result = self.discard(message_id, scope, allow_summary_reset).await;
                let _ = reply.send(result);
            }
            ActorCmd::Restore { message_ids, allow_summary_reset, reply } => {
                let result = self.restore(message_ids, allow_summary_reset).await;
                let _ = reply.send(result);
            }
            ActorCmd::Erase { message_ids, reply } => {
                let result = self.erase(message_ids).await;
                let _ = reply.send(result);
            }
            ActorCmd::RewindFiles { request, reply } => {
                let result = self.rewind_files(request).await;
                let _ = reply.send(result);
            }
            ActorCmd::Shutdown { mode, reply } => {
                let stronger = match &self.stopping {
                    None => true,
                    Some(s) => rank(mode) > rank(s.mode),
                };
                self.drop_quick_reply();
                let stopping = self.stopping.get_or_insert(Stopping { mode, replies: Vec::new(), grace_until: None });
                stopping.replies.push(reply);
                // Every mode ends a compaction now: the summary is not worth holding up the stop
                // for (the stop waits for the task to end, see `run`).
                if let Some(c) = &self.compaction {
                    c.cancel.cancel();
                }
                if stronger {
                    stopping.mode = mode;
                    if let Some(t) = &self.turn {
                        // Every mode ends permission waits at once (the call stays pending and the
                        // next daemon asks again): nobody may be there to answer, and a graceful
                        // stop that waits for a human never ends.
                        t.ctl.park.cancel();
                        match mode {
                            ShutdownMode::Graceful => {}
                            ShutdownMode::Handoff => {
                                t.ctl.boundary.cancel();
                                stopping.grace_until = Some(Instant::now() + self.hub.handoff_grace);
                            }
                            ShutdownMode::Now => t.ctl.stop(StopReason::Handoff),
                        }
                    }
                }
            }
        }
        Next::Continue
    }
}

/// "Stopped. 2 queued messages were not sent: "fix the tests", "then commit"".
fn returned_notice(returned: &[QueuedMessage]) -> String {
    const SHOWN: usize = 3;
    const PREVIEW_CHARS: usize = 80;
    let previews: Vec<String> = returned
        .iter()
        .take(SHOWN)
        .map(|q| {
            let text = q.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                return "(attachments only)".to_owned();
            }
            match text.char_indices().nth(PREVIEW_CHARS) {
                Some((cut, _)) => format!("\"{}…\"", &text[..cut]),
                None => format!("\"{text}\""),
            }
        })
        .collect();
    let what = match returned.len() {
        1 => "1 queued message was".to_owned(),
        n => format!("{n} queued messages were"),
    };
    let mut s = format!("Stopped. {what} not sent: {}", previews.join(", "));
    if returned.len() > SHOWN {
        s.push_str(&format!(" and {} more", returned.len() - SHOWN));
    }
    s
}

fn rank(mode: ShutdownMode) -> u8 {
    match mode {
        ShutdownMode::Graceful => 0,
        ShutdownMode::Handoff => 1,
        ShutdownMode::Now => 2,
    }
}

async fn join_turn(turn: &mut Option<RunningTurn>) -> Result<TurnOutcome, tokio::task::JoinError> {
    match turn {
        Some(t) => (&mut t.join).await,
        None => std::future::pending().await,
    }
}

async fn join_compaction(compaction: &mut Option<RunningCompaction>) -> Result<HubResult<Compacted>, JoinError> {
    match compaction {
        Some(c) => (&mut c.join).await,
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued(text: &str) -> QueuedMessage {
        QueuedMessage {
            id: codado_core::MessageId::new(),
            text: text.into(),
            attachments: Vec::new(),
            delivery: Delivery::Queue,
            origin: MessageOrigin::User,
            created_at: 0,
            client_msg_id: None,
            keep_tools: false,
            quick_reply: None,
        }
    }

    #[test]
    fn returned_messages_are_previewed() {
        assert_eq!(returned_notice(&[queued("fix the\n tests")]), "Stopped. 1 queued message was not sent: \"fix the tests\"");
        let long = "é".repeat(100);
        let many = [queued("a"), queued(""), queued(&long), queued("d"), queued("e")];
        let s = returned_notice(&many);
        assert!(s.starts_with("Stopped. 5 queued messages were not sent: \"a\", (attachments only), \""), "{s}");
        assert!(s.contains(&format!("{}…\"", "é".repeat(80))) && s.ends_with(" and 2 more"), "{s}");
    }
}
