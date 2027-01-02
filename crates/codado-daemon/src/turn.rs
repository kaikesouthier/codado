//! The agent loop: one turn = deliver pending input, then repeat {stream one assistant message,
//! run its tool calls} until the model stops calling tools, the user aborts, an error occurs or
//! the step limit is hit.

use crate::converter::{self, ConvertCtx, Media, MediaCache};
use crate::hub::HubInner;
use crate::permissions::{self, Check, Verdict};
use crate::prompt;
use crate::session::{self, META_CONTEXT, PendingPermission, SessionShared};
use codado_core::chat::{ChatMessage, ChatRequest, ContentPart, StreamEvent};
use codado_core::protocol::{ContextBreakdown, Delta, Event, NoticeLevel};
use codado_core::{
    AttachmentId, Delivery, Effort, FinishReason, Message, MessageId, MessageOrigin, ModelInfo, ModelRef, Part,
    PermissionDecision, PermissionRequest, QueuedMessage, RequestId, Role, SessionStatus, TodoItem, ToolCallPart, ToolOutput,
    ToolState, Usage, now_ms,
};
use codado_provider::profile::ReasoningRoundtrip;
use codado_provider::{Provider, ProviderError};
use codado_tools::{OutputSink, ToolCtx, ToolKind};
use codado_tools::desktop::activity::Outcome as DesktopActivity;
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// How long a cancelled tool may take to wind down before its task is dropped.
pub(crate) const TOOL_CANCEL_GRACE: Duration = Duration::from_secs(5);
/// Live tool output forwarded per call; the final (capped) result replaces it anyway.
const LIVE_OUTPUT_MAX_BYTES: usize = 1024 * 1024;
const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 65_536;
const MAX_EFFORT_OUTPUT_TOKENS: u64 = 131_072;

pub(crate) const RESUME_NOTE: &str = "The codado daemon restarted while this task was running. Tool calls that were in progress were aborted, so their effects may be partial: check the current state before relying on them, then continue with the task.";
const NOT_EXECUTED_DENIED: &str =
    "Not executed: the user denied an earlier tool call in this step. Wait for the user's instructions.";
const NOT_EXECUTED_FAILED: &str = "Not executed: the response failed before the call was complete.";
const NOT_EXECUTED_CUT_OFF: &str = "Not executed: an earlier tool call in this step was cut off when the codado daemon stopped, and this call may depend on it. Check the current state, then call the tool again if it is still needed.";
/// `finish_reason: error` without an error message (DeepSeek `insufficient_system_resource`, GLM
/// `network_error`, ...): the provider gave up in the middle of the answer.
pub(crate) const FINISH_ERROR: &str = "The provider ended the response with an error (finish_reason: error); the answer is incomplete.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    None,
    Abort,
    Interrupt,
    /// Daemon shutdown/handoff: the session is resumed by the next daemon.
    Handoff,
}

impl StopReason {
    /// A stronger reason replaces a weaker one, never the reverse.
    fn strength(self) -> u8 {
        match self {
            StopReason::None => 0,
            StopReason::Interrupt => 1,
            StopReason::Handoff => 2,
            StopReason::Abort => 3,
        }
    }
}

/// Control handle of a running turn.
pub(crate) struct TurnCtl {
    /// Fires to stop now (abort, interrupt, shutdown).
    pub cancel: CancellationToken,
    /// Fires to stop at the next step boundary (handoff grace period).
    pub boundary: CancellationToken,
    /// Fires when the daemon stops: a permission wait ends at once (the call stays pending and
    /// the next daemon asks again) instead of holding the shutdown until someone answers.
    pub park: CancellationToken,
    /// Counts the messages (from the user, or from an agent's parent) that arrived while the turn
    /// runs: an `agent_wait` returns at the first one, so the session can answer it.
    pub input: tokio::sync::watch::Sender<u64>,
    /// The session's model or effort changed: a step waiting for its provider asks at once.
    pub model_changed: tokio::sync::Notify,
    /// Deliver every queued message at the next step boundary, not only steering ones (set by an
    /// `agent_wait` that a message ended: a queued message must not wait behind it).
    deliver_all: std::sync::atomic::AtomicBool,
    /// Fired by the user's steer (`detach_tools`): the calls of this step that can go on without
    /// the turn move to background jobs (`ToolCtx::detach`). Renewed once the steer is delivered.
    detach: Mutex<CancellationToken>,
    /// Fired by any message of the user that joins the turn (`end_waits`): `ToolCtx::wait_over`.
    wait_over: Mutex<CancellationToken>,
    reason: Mutex<StopReason>,
}

impl TurnCtl {
    pub fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            boundary: CancellationToken::new(),
            park: CancellationToken::new(),
            input: tokio::sync::watch::Sender::new(0),
            model_changed: tokio::sync::Notify::new(),
            deliver_all: std::sync::atomic::AtomicBool::new(false),
            detach: Mutex::new(CancellationToken::new()),
            wait_over: Mutex::new(CancellationToken::new()),
            reason: Mutex::new(StopReason::None),
        }
    }

    /// A message arrived for the session while the turn runs (see `input`).
    pub fn user_input(&self) {
        self.input.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// The user steered the session ("Steer now"): the calls running now, and the ones this step
    /// still starts, that can go on without the turn move to the background, so the steer is
    /// delivered after a moment instead of after the slowest call.
    pub fn detach_tools(&self) {
        self.detach.lock().unwrap_or_else(|e| e.into_inner()).cancel();
    }

    /// A message of the user joins the turn at its next step: calls that only wait return now.
    pub fn end_waits(&self) {
        self.wait_over.lock().unwrap_or_else(|e| e.into_inner()).cancel();
    }

    /// The token a call's `ToolCtx::wait_over` is.
    pub fn wait_token(&self) -> CancellationToken {
        self.wait_over.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The token a call's `ToolCtx::detach` is.
    pub fn detach_token(&self) -> CancellationToken {
        self.detach.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// After a step boundary delivered the steer: later calls run to their end again.
    fn renew_detach(&self) {
        for token in [&self.detach, &self.wait_over] {
            let mut t = token.lock().unwrap_or_else(|e| e.into_inner());
            if t.is_cancelled() {
                *t = CancellationToken::new();
            }
        }
    }

    /// The next step boundary delivers every queued message.
    pub fn deliver_all_next(&self) {
        self.deliver_all.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn take_deliver_all(&self) -> bool {
        self.deliver_all.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    pub fn reason(&self) -> StopReason {
        *self.reason.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Cancels the turn now. A stronger reason replaces a weaker one: an explicit user abort beats
    /// a daemon handoff (the next daemon must never resume a turn the user stopped), and a handoff
    /// beats an interrupt (the next daemon delivers the interrupt message).
    pub fn stop(&self, reason: StopReason) {
        {
            let mut r = self.reason.lock().unwrap_or_else(|e| e.into_inner());
            if reason.strength() > r.strength() {
                *r = reason;
            }
        }
        self.cancel.cancel();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnKind {
    /// Deliver every pending message, then run.
    Fresh,
    /// Continue after a daemon restart: finish the interrupted step first.
    Resume { note: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TurnOutcome {
    Completed,
    /// The user denied a tool call (without a note): wait for them.
    Stopped,
    MaxSteps,
    Aborted,
    /// Stopped for a daemon handoff/shutdown; resumes on the next start.
    Interrupted,
    Failed(String),
}

enum Flow {
    Continue,
    Done(TurnOutcome),
}

/// A request ready to go out, with what it was built from.
pub(crate) struct Built {
    pub provider: Arc<dyn Provider>,
    pub info: Option<ModelInfo>,
    pub model: ModelRef,
    pub req: ChatRequest,
    /// Attachments the request carries as image parts.
    image_ids: Vec<AttachmentId>,
    meta: ReqMeta,
}

/// What the usage accounting of one request needs to know about it.
#[derive(Clone)]
struct ReqMeta {
    model: ModelRef,
    /// The request carries the tool specs.
    tools_sent: bool,
    /// Characters of earlier reasoning the request sends back (`usage_updated.context`).
    reasoning_chars: usize,
    roundtrip: ReasoningRoundtrip,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallResult {
    Done,
    DenyStop,
    Aborted,
    Interrupted,
}

enum Answer {
    Allow(Option<String>),
    Deny(Option<String>),
    Cancelled,
    Interrupted,
}

pub(crate) async fn run(
    hub: Arc<HubInner>,
    shared: Arc<SessionShared>,
    ctl: Arc<TurnCtl>,
    media: Arc<Mutex<MediaCache>>,
    kind: TurnKind,
) -> TurnOutcome {
    // The session's tool set: fixed by its meta (an agent's kind and depth), plus the tools of its
    // MCP servers, refreshed before every step. The first request waits for servers still starting.
    let session = shared.lock().session.clone();
    let (profile, pending) = hub.turn_profile(&session, Some(&ctl.cancel)).await;
    // An agent starts as its parent's turn stands: instructions written after untrusted content
    // are untrusted too.
    let inherited = session.parent_id.as_ref().is_some_and(|p| hub.safety_downloads(p).untrusted());
    hub.safety_downloads(&session.id).set_untrusted(inherited);
    let turn = Turn {
        hub,
        shared: shared.clone(),
        ctl,
        media,
        profile: Mutex::new(profile),
        proactive_failed: Default::default(),
        unfinished: Default::default(),
        recent_calls: Default::default(),
        output_budget: Mutex::new(None),
        untrusted: inherited.into(),
    };
    turn.announce_mcp(&pending);
    let body = turn.run(kind);
    tokio::pin!(body);
    // The session's live activity goes out at most once a second while the turn runs; the ticker
    // stops with the turn (the `idle` event comes from the status change that follows).
    let mut tick = tokio::time::interval(crate::activity::MIN_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            outcome = &mut body => return outcome,
            _ = tick.tick() => shared.activity_tick(),
        }
    }
}

/// Turns the queued messages selected by `pick` into user messages of the history, in arrival
/// order; returns how many were delivered. Each message is stored before it leaves the queue, so
/// a crash in between can only leave it in both places, and a queued entry whose message is
/// already in the history is dropped instead of being delivered twice.
pub(crate) async fn deliver_queued(shared: &SessionShared, pick: impl Fn(&QueuedMessage) -> bool) -> usize {
    let picked: Vec<QueuedMessage> = {
        let g = shared.lock();
        g.session.queued.iter().filter(|q| pick(q)).cloned().collect()
    };
    if picked.is_empty() {
        return 0;
    }
    let mut delivered = 0;
    for q in picked {
        {
            let mut g = shared.lock();
            if g.messages.iter().any(|m| m.id == q.id) {
                g.session.queued.retain(|x| x.id != q.id);
                continue;
            }
        }
        let (parts, first_attachment_name) = queued_parts(shared, &q).await;
        // Only the turn task (or the actor once no turn runs) appends messages, so the sequence
        // number stays free while the insert is awaited. A user message is finished as it is
        // added.
        let created_at = now_ms();
        let message = Message {
            id: q.id.clone(),
            session_id: shared.id.clone(),
            seq: shared.lock().next_seq(),
            role: Role::User,
            origin: q.origin.clone(),
            created_at,
            model: None,
            parts,
            usage: None,
            finish: None,
            error: None,
            finished_at: Some(created_at),
            discarded: false,
            removed_at: None,
            client_msg_id: q.client_msg_id.clone(),
        };
        if let Err(e) = shared.store.insert_message(&message).await {
            tracing::error!(session = %shared.id, "cannot persist user message: {e}");
        }
        let mut g = shared.lock();
        let first_user = !g.messages.iter().any(|m| m.role == Role::User);
        // Read now: a quick reply may have come in while the message was being stored.
        let reply = g.session.queued.iter().find(|x| x.id == q.id).and_then(|x| x.quick_reply.clone());
        g.session.queued.retain(|x| x.id != q.id);
        if first_user {
            g.set_title_from_first_message(&q.text, first_attachment_name.as_deref());
        }
        let mi = g.push_message(message);
        if let Some(text) = reply {
            crate::quick_reply::attach(&mut g, mi, text);
        }
        delivered += 1;
    }
    shared.lock().upserted();
    delivered
}

/// The parts the queued message becomes in the history, and the name of its first attachment.
pub(crate) async fn queued_parts(shared: &SessionShared, q: &QueuedMessage) -> (Vec<Part>, Option<String>) {
    let mut parts = Vec::new();
    if !q.text.is_empty() {
        parts.push(Part::Text { text: q.text.clone() });
    }
    let mut first_attachment_name = None;
    for id in &q.attachments {
        match shared.store.attachment(id).await {
            Ok(Some(meta)) => {
                first_attachment_name.get_or_insert_with(|| meta.name.clone());
                parts.push(Part::Attachment { attachment: meta });
            }
            Ok(None) | Err(_) => parts.push(Part::Text { text: format!("[attachment {id} is no longer available]") }),
        }
    }
    (parts, first_attachment_name)
}

/// What `retry_turn` discards: the indices of the trailing answers that failed or were stopped
/// (`finish` `error` or `aborted`, or never finished), skipping answers discarded earlier. Such an
/// answer never ran a tool (tools run only after a response ended normally), so nothing it did
/// is lost; answers that ran tools stay, and the retried turn continues after them.
///
/// `Err` (the reason) when there is nothing to retry: no user message yet, or the last turn
/// completed (once the failures are set aside, the history ends with an answer that has no tool
/// results the model has not seen).
pub(crate) fn retry_plan(messages: &[Message]) -> Result<Vec<usize>, String> {
    let Some(last_user) = messages.iter().rposition(|m| m.role == Role::User && !m.discarded) else {
        return Err("nothing to retry: the session has no message yet".to_owned());
    };
    let failed = |m: &Message| {
        m.role == Role::Assistant && matches!(m.finish, None | Some(FinishReason::Error | FinishReason::Aborted))
    };
    let mut discard = Vec::new();
    let mut kept = last_user;
    for i in (last_user + 1..messages.len()).rev() {
        let m = &messages[i];
        if m.discarded {
            continue;
        }
        if !failed(m) {
            kept = i;
            break;
        }
        discard.push(i);
    }
    discard.reverse();
    let k = &messages[kept];
    let needs_reply = k.role == Role::User || k.parts.iter().any(|p| matches!(p, Part::ToolCall(_) | Part::Note { .. }));
    if !needs_reply {
        return Err("nothing to retry: the last turn completed".to_owned());
    }
    Ok(discard)
}

/// Which project instructions the session's context block gave the model, as `Announced` keeps them:
/// for a session from before the notes, a fork, or one whose notes left the context.
fn told_instructions(g: &session::Guard<'_>, now: Option<&prompt::Instructions>) -> Option<String> {
    let told = g.context_text()?;
    Some(match now {
        Some(i) if told.contains(i.text.trim_end()) => crate::situation::instructions_hash(Some(i)),
        None if !told.contains("\n<instructions source=") => String::new(),
        _ => "older".to_owned(),
    })
}

/// The request for the session's next step, or, with `history`, for these messages in place of the
/// session's own (a quick reply): one builder, so that both start with the same bytes and share the
/// provider's prompt cache.
pub(crate) async fn build_request(
    hub: &HubInner,
    shared: &SessionShared,
    media: &Mutex<MediaCache>,
    profile: &crate::agents::ToolProfile,
    effort_override: Option<Effort>,
    images: converter::Images,
    history: Option<&[Message]>,
) -> Result<Built, String> {
    let (model, effort) = {
        let g = shared.lock();
        (g.session.model.clone(), effort_override.unwrap_or(g.session.effort))
    };
    let registry = hub.providers();
    let provider = registry
        .get(&model.provider)
        .ok_or_else(|| format!("Provider `{}` is not configured (model {model}).", model.provider))?;
    let info = registry.model_info(&model);
    let supports_images = info.as_ref().is_some_and(|i| i.supports_images);

    let needed = {
        let g = shared.lock();
        let first_kept_seq = g.compaction().map_or(0, |c| c.first_kept_seq);
        let cache = media.lock().unwrap_or_else(|e| e.into_inner());
        converter::media_needed_after(history.unwrap_or(&g.messages), first_kept_seq, supports_images && images != converter::Images::None, &cache)
    };
    for meta in needed {
        let loaded = converter::load_media(hub.blobs.as_ref(), &meta).await;
        media.lock().unwrap_or_else(|e| e.into_inner()).insert(meta.id.clone(), loaded);
    }
    let roundtrip = provider.reasoning_roundtrip();
    let (messages, image_ids) = {
        let g = shared.lock();
        let cache = media.lock().unwrap_or_else(|e| e.into_inner());
        let context = g.context_text();
        let compaction = g.compaction();
        let ctx = ConvertCtx {
            model: &model,
            supports_images,
            images,
            context: context.as_deref(),
            compaction: compaction.as_ref(),
            media: &cache,
        };
        let messages = history.unwrap_or(&g.messages);
        (converter::convert(messages, &ctx), converter::sent_image_ids(messages, &ctx))
    };
    // What the request really sends back decides the context estimate: the converter drops
    // answers without text or calls (stopped while thinking) and other models' reasoning.
    let reasoning_chars = sent_reasoning_chars(&messages, roundtrip);
    let tools_sent = info.as_ref().is_none_or(|i| i.supports_tools);
    let tools = if tools_sent { (*profile.specs).clone() } else { Vec::new() };
    let desired_max = max_output_tokens(info.as_ref(), effort, hub.config().limits.max_output_tokens);
    let max_tokens = match info.as_ref().map(|i| i.context_window).filter(|&w| w > 0) {
        Some(window) => {
            let (sys, tls) = profile.context_base;
            let est_input = sys
                + if tools_sent { tls } else { 0 }
                + crate::hub::estimate_tokens(request_chars(&messages, roundtrip));
            let available = window.saturating_sub(est_input);
            if available >= 1_024 && u64::from(desired_max) > available {
                u32::try_from(available).unwrap_or(desired_max)
            } else {
                desired_max
            }
        }
        None => desired_max,
    };
    let req = ChatRequest {
        model: model.model.clone(),
        system: profile.system.to_owned(),
        messages,
        tools,
        max_tokens: Some(max_tokens),
        effort,
        temperature: None,
        // One stable id per install (never per session) so parallel sessions share the
        // provider's prefix cache.
        user_id: Some(hub.install_id.clone()),
        session_key: Some(shared.id.to_string()),
        extra: Value::Null,
    };
    let meta = ReqMeta { model: model.clone(), tools_sent, reasoning_chars, roundtrip };
    Ok(Built { provider, info, model, req, image_ids, meta })
}

/// As [`told_instructions`], for what its agents may use (`agents::context_block`).
fn told_agents(g: &session::Guard<'_>, now: Option<&str>) -> Option<String> {
    let told = g.context_text()?;
    Some(match now {
        Some(block) if told.contains(block) => crate::situation::agents_hash(now),
        None if !["\n<agent_models>", "\n<agent_types>"].iter().any(|t| told.contains(t)) => String::new(),
        // Nothing of it in the context (a list the user made since, for one): it is new.
        _ => "older".to_owned(),
    })
}

struct Turn {
    hub: Arc<HubInner>,
    shared: Arc<SessionShared>,
    ctl: Arc<TurnCtl>,
    media: Arc<Mutex<MediaCache>>,
    /// The tool set of the current step (see `refresh_profile`).
    profile: Mutex<Arc<crate::agents::ToolProfile>>,
    /// A proactive compaction's summarizer failed this turn: the later steps do not ask (and pay
    /// for) it again while the context still fits the model's window. Past the window it compacts
    /// anyway (with the fallback checkpoint if need be), and a context overflow still compacts.
    /// Holds the context's size at that failure (it is tried again once the context grew a good
    /// deal), `u64::MAX` when compacting cannot help this turn, 0 when nothing failed.
    proactive_failed: std::sync::atomic::AtomicU64,
    /// Answers in a row that ended without finishing the task (cut off, or empty) and were asked to
    /// go on (see `go_on`).
    unfinished: std::sync::atomic::AtomicU32,
    /// The latest tool calls of this turn and their results, as hashes (see `repeated`).
    recent_calls: Mutex<std::collections::VecDeque<(u64, u64)>>,
    /// What the tool outputs of the step running now may still add to the context (`fit_output`).
    output_budget: Mutex<Option<OutputBudget>>,
    /// Safety limits, phase 2: this turn has used untrusted content (a web page, search results,
    /// a tool codado does not control, a file outside the workspace), so `note` and `off` act as
    /// `ask` for the rest of it.
    untrusted: std::sync::atomic::AtomicBool,
}

/// Characters the tool outputs of one step may add before the context reaches the compaction
/// ceiling, shared among its calls (see `Turn::fit_output`).
struct OutputBudget {
    remaining: usize,
    /// Calls of the step whose output has not come in yet: each keeps at least [`MIN_OUTPUT_SHARE`].
    unfinished: usize,
}

/// The least a call's output is shortened to, however full the context is.
const MIN_OUTPUT_SHARE: usize = 4_000;

/// `content` shortened to about `keep` characters, its head and tail kept, with a note on what
/// was left out and why.
fn shorten_for_context(content: &str, keep: usize, saved_at: Option<&str>) -> String {
    let total = content.chars().count();
    let head_n = keep * 2 / 3;
    let tail_n = keep.saturating_sub(head_n);
    let head_end = content.char_indices().nth(head_n).map_or(content.len(), |(i, _)| i);
    let tail_start = content.char_indices().nth(total.saturating_sub(tail_n)).map_or(content.len(), |(i, _)| i);
    // Whole lines where a line break is near.
    let head_end = content[..head_end].rfind('\n').filter(|&i| i + 400 >= head_end).map_or(head_end, |i| i + 1);
    let tail_start = content[tail_start..].find('\n').filter(|&i| i <= 400).map_or(tail_start, |i| tail_start + i + 1);
    let omitted = total - content[..head_end].chars().count() - content[tail_start..].chars().count();
    let saved = saved_at.map(|p| format!(" The full output is saved at {p}.")).unwrap_or_default();
    format!(
        "{}\n[... {omitted} of {total} characters left out here: this step's tool output had to fit the room left in the \
         context window. Ask for less at a time: a narrower range (read offset/limit), grep for what you need, or a smaller \
         max_chars.{saved}]\n{}",
        content[..head_end].trim_end_matches('\n'),
        &content[tail_start..]
    )
}

impl Turn {
    /// The tool set of the current step.
    fn profile(&self) -> Arc<crate::agents::ToolProfile> {
        self.profile.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Takes the session's tool set for the next step: an MCP server that came up or changed its
    /// tools since the last step is in it (the same set is the same object, so the request stays
    /// byte-identical while nothing changes).
    async fn refresh_profile(&self) {
        let session = self.shared.lock().session.clone();
        let (profile, pending) = self.hub.turn_profile(&session, None).await;
        *self.profile.lock().unwrap_or_else(|e| e.into_inner()) = profile;
        self.announce_mcp(&pending);
    }

    /// Tells the session, once per server, about project MCP servers waiting for approval.
    fn announce_mcp(&self, pending: &[String]) {
        if pending.is_empty() {
            return;
        }
        let mut g = self.shared.lock();
        let fresh = crate::mcp::announce(&mut g.session.meta, pending);
        if fresh.is_empty() {
            return;
        }
        g.upserted();
        let list = fresh.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ");
        let message = format!(
            "This project's .mcp.json defines MCP servers that wait for your approval: {list}. They do not run until you approve \
             them (Settings › MCP in the desktop app, /mcp trust <name> in the terminal)."
        );
        g.emit(Event::Notice { session_id: Some(self.shared.id.clone()), level: NoticeLevel::Info, message });
    }

    async fn run(&self, kind: TurnKind) -> TurnOutcome {
        match kind {
            TurnKind::Fresh => {
                let delivered = self.deliver(|_| true).await;
                if delivered == 0 && !self.history_needs_reply() {
                    // What was queued is already in the history (delivered before a crash).
                    return TurnOutcome::Completed;
                }
                self.note_turn_start(delivered).await;
            }
            TurnKind::Resume { note } => {
                let ran_calls = match self.finish_interrupted_step().await {
                    Ok(ran) => ran,
                    Err(outcome) => return outcome,
                };
                if note {
                    self.append_note(RESUME_NOTE).await;
                }
                if ran_calls || note || self.history_needs_reply() {
                    // Steering and interrupt messages join the continuing turn; queued ones wait
                    // for its end.
                    self.deliver(|q| q.delivery != Delivery::Queue).await;
                } else if self.deliver(|_| true).await == 0 {
                    // The turn had in fact finished (for instance while the previous daemon was
                    // stopping) and nothing waits: calling the model now would only make it
                    // answer its own last message.
                    return TurnOutcome::Completed;
                }
            }
        }
        let stopped = async {
            tokio::select! {
                _ = self.ctl.cancel.cancelled() => {}
                _ = self.ctl.boundary.cancelled() => {}
                // A stopping daemon waits for running turns; this one goes on with the next daemon.
                _ = self.ctl.park.cancelled() => self.ctl.boundary.cancel(),
            }
        };
        if crate::agents::wait_for_place(&self.hub, &self.shared, stopped).await {
            // What its parent said and read meanwhile counts.
            self.deliver(|q| q.delivery == Delivery::Steer).await;
            if self.shared.lock().session.parent_id.as_ref().is_some_and(|p| self.hub.safety_downloads(p).untrusted()) {
                self.hub.safety_downloads(&self.shared.id).set_untrusted(true);
                self.untrusted.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.ensure_context().await;
        let max_steps = self.profile().max_steps.unwrap_or(self.hub.config().limits.max_steps).max(1);
        let mut steps = 0u32;
        loop {
            if let Some(o) = self.check_stop() {
                return o;
            }
            if steps >= max_steps {
                self.notice(NoticeLevel::Warn, format!("Stopped after {max_steps} steps (limits.max_steps). Send a message to continue."));
                return TurnOutcome::MaxSteps;
            }
            steps += 1;
            match self.step().await {
                Flow::Continue => {}
                Flow::Done(o) => return o,
            }
            if let Some(o) = self.check_stop() {
                return o;
            }
            self.note_step().await;
            if self.ctl.take_deliver_all() {
                self.deliver(|_| true).await;
            } else {
                self.deliver(|q| q.delivery == Delivery::Steer).await;
            }
            self.ctl.renew_detach();
        }
    }

    /// Whether the history ends with something the model has not answered yet: a user message, or
    /// tool results it has not seen. Discarded answers (see `retry_turn`) do not count.
    fn history_needs_reply(&self) -> bool {
        let g = self.shared.lock();
        match g.messages.iter().rev().find(|m| !m.discarded) {
            None => false,
            Some(m) if m.role == Role::User => true,
            Some(m) => m.parts.iter().any(|p| matches!(p, Part::ToolCall(_) | Part::Note { .. })),
        }
    }

    fn stopped_outcome(&self) -> TurnOutcome {
        if self.handing_off() { TurnOutcome::Interrupted } else { TurnOutcome::Aborted }
    }

    fn check_stop(&self) -> Option<TurnOutcome> {
        if self.ctl.cancel.is_cancelled() {
            return Some(self.stopped_outcome());
        }
        if self.ctl.boundary.is_cancelled() {
            return Some(TurnOutcome::Interrupted);
        }
        None
    }

    fn notice(&self, level: NoticeLevel, message: String) {
        let mut g = self.shared.lock();
        g.emit(Event::Notice { session_id: Some(self.shared.id.clone()), level, message });
    }

    // ---- input delivery -------------------------------------------------------------------

    /// Turns queued messages selected by `pick` into user messages, in order; returns how many.
    async fn deliver(&self, pick: impl Fn(&QueuedMessage) -> bool) -> usize {
        deliver_queued(&self.shared, pick).await
    }

    /// The context's size now, against the model's window (see [`crate::situation`]).
    fn context_use(&self) -> crate::situation::ContextUse {
        let g = self.shared.lock();
        let registry = self.hub.providers();
        let info = registry.model_info(&g.session.model);
        let window = crate::compact::effective_context_window(info.as_ref());
        let roundtrip =
            registry.get(&g.session.model.provider).map_or(ReasoningRoundtrip::Always, |p| p.reasoning_roundtrip());
        let tools_sent = info.as_ref().is_none_or(|i| i.supports_tools);
        let cache = self.media.lock().unwrap_or_else(|e| e.into_inner());
        let (estimate, _) =
            crate::compact::estimate_session_context(&g, &cache, self.profile().context_base, tools_sent, roundtrip, None);
        crate::situation::ContextUse {
            tokens: g.session.usage.last_context_tokens.max(estimate),
            window: u64::from(window),
            ceiling: crate::compact::auto_compact_ceiling(window),
        }
    }

    /// Adds the note on the model's situation to the message that started this turn, one of the
    /// last `delivered`. After the delivery, so looking at the project never delays the message.
    async fn note_turn_start(&self, delivered: usize) {
        let cwd = {
            let g = self.shared.lock();
            // A prompt helper answers one question about a text: nothing of this concerns it.
            if delivered == 0 || g.session.meta.get(codado_core::protocol::PROMPT_HELPER_META_KEY).is_some() {
                return;
            }
            PathBuf::from(&g.session.cwd)
        };
        let looked = async { tokio::join!(prompt::read_instructions(&cwd), prompt::git_branch(&cwd)) };
        let (instructions, branch) = tokio::select! {
            r = looked => r,
            _ = self.ctl.cancel.cancelled() => return,
        };
        let agents = self.agents_block().await;
        let context = self.context_use();
        let (id, index, part) = {
            let mut g = self.shared.lock();
            let mut before = crate::situation::Announced::of(&g.session.meta);
            if before.instructions.is_none() {
                before.instructions = told_instructions(&g, instructions.as_ref());
            }
            if before.agents.is_none() {
                before.agents = told_agents(&g, agents.as_deref());
            }
            let first = g.messages.len().saturating_sub(delivered);
            let (text, announced) = crate::situation::turn_start_note(
                &before,
                &crate::situation::TurnStart {
                    now: now_ms(),
                    context,
                    messages: &g.messages[..first],
                    mode: g.session.permission_mode,
                    branch,
                    instructions: instructions.as_ref(),
                    agents: agents.as_deref(),
                },
            );
            // With what the user sent, rather than with codado's own notes beside it.
            let at = g.messages[first..].iter().rposition(|m| m.origin == MessageOrigin::User).map_or(g.messages.len() - 1, |i| first + i);
            let part = Part::Note { text };
            let m = &mut g.messages[at];
            m.parts.push(part.clone());
            let (id, index) = (m.id.clone(), m.parts.len() as u32 - 1);
            self.announce_note(&mut g, &id, index, &part, &announced);
            (id, index, part)
        };
        self.store_note(&id, index, &part).await;
    }

    async fn store_note(&self, id: &MessageId, index: u32, part: &Part) {
        if let Err(e) = self.shared.store.upsert_part(id, index, part).await {
            tracing::error!(session = %self.shared.id, "cannot persist note: {e}");
        }
    }

    /// Tells clients about a note (their copy of the message stays the stored one) and remembers
    /// what it announced.
    fn announce_note(
        &self,
        g: &mut session::Guard<'_>,
        id: &MessageId,
        index: u32,
        part: &Part,
        announced: &crate::situation::Announced,
    ) {
        g.emit(Event::PartStarted { session_id: self.shared.id.clone(), message_id: id.clone(), index, part: part.clone() });
        session::ensure_object(&mut g.session.meta).insert(crate::situation::META_SITUATION.to_owned(), json!(announced));
        // The meta is part of the session every client holds.
        g.upserted();
    }

    /// Between two steps: tells the model the time and its context again once enough changed. The
    /// note joins the step that just ran, after its tool results.
    async fn note_step(&self) {
        let context = self.context_use();
        // What the model was told of the project's instructions may have left the context.
        let unsure = {
            let g = self.shared.lock();
            let told = crate::situation::Announced::of(&g.session.meta);
            (told.at > 0 && told.instructions.is_none()).then(|| PathBuf::from(&g.session.cwd))
        };
        let instructions = match unsure {
            Some(cwd) => tokio::select! {
                i = prompt::read_instructions(&cwd) => Some(i),
                _ = self.ctl.cancel.cancelled() => return,
            },
            None => None,
        };
        let agents = self.agents_block().await;
        let (id, index, part) = {
            let mut g = self.shared.lock();
            let mut before = crate::situation::Announced::of(&g.session.meta);
            if let Some(i) = &instructions {
                before.instructions = told_instructions(&g, i.as_ref());
            }
            if before.agents.is_none() {
                before.agents = told_agents(&g, agents.as_deref());
            }
            let note = crate::situation::step_note(
                &before,
                now_ms(),
                context,
                g.session.permission_mode,
                instructions.as_ref().map(Option::as_ref),
                agents.as_deref(),
                crate::agents::limits_passed(&mut g),
            );
            let Some((text, announced)) = note else { return };
            let Some(m) = g.messages.iter_mut().rev().find(|m| !m.discarded) else { return };
            if m.role != Role::Assistant || !m.parts.iter().any(|p| matches!(p, Part::ToolCall(_))) {
                return;
            }
            let part = Part::Note { text };
            m.parts.push(part.clone());
            let at = (m.id.clone(), m.parts.len() as u32 - 1);
            self.announce_note(&mut g, &at.0, at.1, &part, &announced);
            (at.0, at.1, part)
        };
        self.store_note(&id, index, &part).await;
    }

    async fn append_note(&self, text: &str) {
        let message = {
            let mut g = self.shared.lock();
            let created_at = now_ms();
            let message = Message {
                id: MessageId::new(),
                session_id: self.shared.id.clone(),
                seq: g.next_seq(),
                role: Role::User,
                origin: MessageOrigin::System,
                created_at,
                model: None,
                parts: vec![Part::Text { text: text.to_owned() }],
                usage: None,
                finish: None,
                error: None,
                finished_at: Some(created_at),
                discarded: false,
                removed_at: None,
                client_msg_id: None,
            };
            g.push_message(message.clone());
            message
        };
        if let Err(e) = self.shared.store.insert_message(&message).await {
            tracing::error!(session = %self.shared.id, "cannot persist note: {e}");
        }
    }

    /// What the session is told about the agents it may start (`None`: nothing, or it may not).
    async fn agents_block(&self) -> Option<String> {
        if !self.profile().may_spawn() {
            return None;
        }
        crate::agents::context_block(&self.hub, &self.shared).await
    }

    /// Captures the environment block once per session (on its first turn).
    async fn ensure_context(&self) {
        let cwd = {
            let g = self.shared.lock();
            if g.session.meta.get(META_CONTEXT).is_some() || !g.messages.iter().any(|m| m.role == Role::User) {
                return;
            }
            g.session.cwd.clone()
        };
        let config = self.hub.config();
        let env = tokio::select! {
            env = prompt::capture_environment(&cwd, &config.shell, &config.git) => env,
            // Captured on the next turn instead; an abort must not wait for git.
            _ = self.ctl.cancel.cancelled() => return,
        };
        let mut text = prompt::render_context(&env);
        if let Some(notes) = self.hub.memory_block(&cwd, self.profile().tools.get(codado_tools::memory::NAME).is_some()).await {
            text.push('\n');
            text.push_str(&notes);
        }
        if let Some(agents) = self.agents_block().await {
            text.push('\n');
            text.push_str(&agents);
        }
        let mut g = self.shared.lock();
        let meta = session::ensure_object(&mut g.session.meta);
        meta.insert(META_CONTEXT.to_owned(), json!({ "text": text, "captured_at": now_ms() }));
        g.upserted();
    }

    // ---- one step -------------------------------------------------------------------------

    /// Compacts ahead of the step when the context is near the window. Returns the summarizer's
    /// priced usage, which the step counts as its own (see `step`).
    async fn maybe_auto_compact(&self) -> Option<Usage> {
        if self.ctl.cancel.is_cancelled() || self.ctl.boundary.is_cancelled() {
            return None;
        }
        let failed_at = self.proactive_failed.load(std::sync::atomic::Ordering::Relaxed);
        let (should_compact, keep_budget, ceiling, over_window, current_tokens) = {
            let g = self.shared.lock();
            let prev_first_kept_seq = g.compaction().map_or(0, |c| c.first_kept_seq);
            let active_count = g
                .messages
                .iter()
                .filter(|m| !m.discarded && m.seq >= prev_first_kept_seq && !(m.role == Role::Assistant && m.parts.is_empty()))
                .count();
            if active_count < 2 {
                (false, 0, 0, false, 0)
            } else {
                let registry = self.hub.providers();
                let info = registry.model_info(&g.session.model);
                let window = crate::compact::effective_context_window(info.as_ref());
                let ceiling = crate::compact::auto_compact_ceiling(window);
                let keep_budget = crate::compact::default_keep_budget(window);
                let roundtrip = registry
                    .get(&g.session.model.provider)
                    .map_or(ReasoningRoundtrip::Always, |p| p.reasoning_roundtrip());
                let tools_sent = info.as_ref().is_none_or(|i| i.supports_tools);
                let cache = self.media.lock().unwrap_or_else(|e| e.into_inner());
                let (est_tokens, _) = crate::compact::estimate_session_context(
                    &g,
                    &cache,
                    self.profile().context_base,
                    tools_sent,
                    roundtrip,
                    None,
                );
                let current_tokens = g.session.usage.last_context_tokens.max(est_tokens);
                let over_ceiling = current_tokens >= ceiling;
                let can_split = over_ceiling
                    && crate::compact::choose_split_point(&g.messages, prev_first_kept_seq, keep_budget, true, true).is_some();
                (can_split, keep_budget, ceiling, current_tokens >= u64::from(window), current_tokens)
            }
        };
        // Past the model's window the request would not fit (or a provider that takes more would
        // get a context the model is lost in): compact even after a failure this turn.
        let try_again_at = if failed_at == 0 { 0 } else { failed_at.saturating_add(ceiling / 30) };
        if !should_compact || (current_tokens < try_again_at && !over_window) {
            return None;
        }
        let params = crate::compact::CompactParams {
            focus: None,
            keep_budget_tokens: keep_budget,
            allow_mid_turn: true,
            force: true,
            up_to_index: None,
            on_failure: if over_window {
                crate::compact::OnSummaryFailure::Fallback
            } else {
                crate::compact::OnSummaryFailure::GiveUp
            },
            put_back: crate::compact::PutBack::Everything,
        };
        match crate::compact::compact_session(&self.hub, &self.shared, &self.media, params, self.ctl.cancel.clone()).await {
            Ok(done) => {
                // What stays (system prompt, tools, checkpoint, the kept turn) still fills the
                // window: compacting again before every step would only pay for more summaries.
                if done.result.tokens_after >= ceiling {
                    self.proactive_failed.store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
                }
                done.usage
            }
            Err(e) => {
                if !self.ctl.cancel.is_cancelled() {
                    self.proactive_failed.store(current_tokens, std::sync::atomic::Ordering::Relaxed);
                }
                tracing::warn!(session = %self.shared.id, "proactive auto-compaction skipped: {e}");
                None
            }
        }
    }

    async fn step(&self) -> Flow {
        self.refresh_profile().await;
        // The summaries of compactions this step ran: billed, so they count toward the message,
        // but they say nothing about the session's own context (see `finish_message`).
        let mut side: Vec<Usage> = self.maybe_auto_compact().await.into_iter().collect();
        // Requests of this step whose answer was thrown away and asked again (garbled output,
        // images refused, context overflow): billed all the same, so their usage counts toward the message.
        let mut retried: Vec<Usage> = Vec::new();
        let mut effort_override = None;
        let mut images = converter::Images::All;
        let mut withheld: Vec<AttachmentId> = Vec::new();
        let mut overflow_attempts = 0u8;
        let mut garbled_compacted = false;
        let mut outage = Outage::default();
        let mut current: Option<(usize, MessageId)> = None;
        let (mi, mid, end, info, meta) = loop {
            let built = match self.build_request(effort_override, images).await {
                Ok(x) => x,
                Err(e) => {
                    self.notice(NoticeLevel::Error, e.clone());
                    return Flow::Done(TurnOutcome::Failed(e));
                }
            };
            let (mi, mid) = match current.take() {
                Some(m) => {
                    self.set_model(m.0, &built.model).await;
                    m
                }
                None => self.start_assistant_message(built.model.clone()).await,
            };
            let end = self.stream(built.provider.as_ref(), built.req, mi, &mid).await;
            if end.aborted {
                break (mi, mid, end, built.info, built.meta);
            }
            // An error the step has its own answer to is no outage, whatever its status.
            let recoverable = end.context_overflow || (end.request_rejected && !built.image_ids.is_empty());
            if !recoverable && let Some(wait) = self.outage_wait(&mut outage, &end, &built.model, mi) {
                retried.extend(priced(self.request_usage(&end, true, mi, &built.meta), built.info.as_ref()));
                self.reset_message(mi).await;
                if self.wait_for_provider(&built.model.provider, &end, wait).await {
                    current = Some((mi, mid));
                    continue;
                }
                break (mi, mid, end.after_recovery_failed(true), built.info, built.meta);
            }
            if end.context_overflow && overflow_attempts < 2 {
                overflow_attempts += 1;
                retried.extend(priced(self.request_usage(&end, true, mi, &built.meta), built.info.as_ref()));
                self.reset_message(mi).await;
                let window = crate::compact::effective_context_window(built.info.as_ref());
                let (keep_budget_tokens, put_back) = if overflow_attempts == 1 {
                    (crate::compact::overflow_keep_budget(window), crate::compact::PutBack::Names)
                } else {
                    (0, crate::compact::PutBack::Nothing)
                };
                self.notice(
                    NoticeLevel::Warn,
                    "Context window limit reached; compacting session history and retrying this step.".into(),
                );
                let params = crate::compact::CompactParams {
                    focus: None,
                    keep_budget_tokens,
                    allow_mid_turn: true,
                    force: true,
                    up_to_index: Some(mi),
                    on_failure: crate::compact::OnSummaryFailure::Fallback,
                    put_back,
                };
                match crate::compact::compact_session(&self.hub, &self.shared, &self.media, params, self.ctl.cancel.clone()).await {
                    Ok(done) => {
                        side.extend(done.usage);
                        current = Some((mi, mid));
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(session = %self.shared.id, "overflow compaction failed: {e}");
                        // The request is counted in `retried` and its answer was reset.
                        break (mi, mid, end.after_recovery_failed(self.ctl.cancel.is_cancelled()), built.info, built.meta);
                    }
                }
            }
            // A repetition loop: first the same step again without thinking (what the provider
            // error suggests), then once more after compacting older history.
            if end.garbled_repetition && effort_override.is_none() {
                retried.extend(priced(self.request_usage(&end, true, mi, &built.meta), built.info.as_ref()));
                self.reset_message(mi).await;
                self.notice(
                    NoticeLevel::Warn,
                    "The model entered a repetition loop; retrying this step once with thinking disabled.".into(),
                );
                effort_override = Some(Effort::Off);
                current = Some((mi, mid));
                continue;
            }
            if end.garbled_repetition && !garbled_compacted {
                garbled_compacted = true;
                retried.extend(priced(self.request_usage(&end, true, mi, &built.meta), built.info.as_ref()));
                self.reset_message(mi).await;
                self.notice(
                    NoticeLevel::Warn,
                    "The model entered a repetition loop again; compacting older session history to clear context degradation and retrying.".into(),
                );
                let window = crate::compact::effective_context_window(built.info.as_ref());
                let params = crate::compact::CompactParams {
                    focus: None,
                    keep_budget_tokens: crate::compact::default_keep_budget(window),
                    allow_mid_turn: true,
                    force: true,
                    up_to_index: Some(mi),
                    on_failure: crate::compact::OnSummaryFailure::Fallback,
                    put_back: crate::compact::PutBack::Everything,
                };
                match crate::compact::compact_session(&self.hub, &self.shared, &self.media, params, self.ctl.cancel.clone()).await {
                    Ok(done) => {
                        side.extend(done.usage);
                        current = Some((mi, mid));
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(session = %self.shared.id, "garbled-repetition compaction failed: {e}");
                        break (mi, mid, end.after_recovery_failed(self.ctl.cancel.is_cancelled()), built.info, built.meta);
                    }
                }
            }
            if end.garbled_output && effort_override.is_none() {
                // Measured before the answer is thrown away (an estimate reads its parts).
                retried.extend(priced(self.request_usage(&end, true, mi, &built.meta), built.info.as_ref()));
                self.reset_message(mi).await;
                self.notice(
                    NoticeLevel::Warn,
                    "The model returned garbled output; retrying this step once with thinking disabled.".into(),
                );
                effort_override = Some(Effort::Off);
                current = Some((mi, mid));
                continue;
            }
            if end.request_rejected && !built.image_ids.is_empty() {
                // Every request re-sends the whole history: if an image is what the provider
                // refuses, every later step would fail the same way. Fewer first: often it is only
                // their size together, and the model goes on with what it looks at now.
                retried.extend(priced(self.request_usage(&end, true, mi, &built.meta), built.info.as_ref()));
                self.reset_message(mi).await;
                images = converter::Images::fewer(built.image_ids.len());
                let what = match images {
                    converter::Images::Latest(1) => "with only the latest one",
                    converter::Images::Latest(_) => "with only the latest ones",
                    _ => "without them",
                };
                self.notice(NoticeLevel::Warn, format!("The provider rejected a request that contains images; retrying this step {what}."));
                withheld.extend(built.image_ids);
                current = Some((mi, mid));
                continue;
            }
            if !withheld.is_empty() && !end.request_rejected {
                // Accepted without them, so the images were the problem: stop sending them.
                withheld.retain(|id| !built.image_ids.contains(id));
                codado_tools::desktop::forget_images(&self.shared.id);
                let mut cache = self.media.lock().unwrap_or_else(|e| e.into_inner());
                for id in withheld.drain(..) {
                    cache.insert(id, Media::Unavailable(converter::IMAGE_REJECTED.to_owned()));
                }
            }
            break (mi, mid, end, built.info, built.meta);
        };
        let outcome = self.finish_message(mi, &mid, &end, info.as_ref(), &meta, &retried, &side).await;
        crate::quick_reply::settle(&mut self.shared.lock(), false);
        if let Some(o) = outcome {
            return Flow::Done(o);
        }
        let finish = end.finish.unwrap_or(FinishReason::Stop);
        let has_calls = {
            let g = self.shared.lock();
            g.messages[mi].parts.iter().any(|p| matches!(p, Part::ToolCall(tc) if tc.state == ToolState::Pending))
        };
        if has_calls {
            self.unfinished.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if !has_calls {
            if self.go_on(mi, finish).await {
                return Flow::Continue;
            }
            match finish {
                FinishReason::Length => self.notice(
                    NoticeLevel::Warn,
                    "The response was cut off by the output token limit. Send a message to continue.".into(),
                ),
                FinishReason::ContentFilter => {
                    self.notice(NoticeLevel::Warn, "The provider stopped the response (content filter).".into())
                }
                _ => {}
            }
            return Flow::Done(TurnOutcome::Completed);
        }
        match self.run_tools(mi, finish).await {
            CallResult::Done => Flow::Continue,
            CallResult::DenyStop => Flow::Done(TurnOutcome::Stopped),
            CallResult::Aborted => Flow::Done(self.stopped_outcome()),
            CallResult::Interrupted => Flow::Done(TurnOutcome::Interrupted),
        }
    }

    /// Builds the request for the next step. `images`: fewer than all when the provider just
    /// rejected a request that carried more.
    async fn build_request(&self, effort_override: Option<Effort>, images: converter::Images) -> Result<Built, String> {
        // A quick reply still held goes with the message: this request tells the model of it.
        crate::quick_reply::settle(&mut self.shared.lock(), true);
        let profile = self.profile();
        build_request(&self.hub, &self.shared, &self.media, &profile, effort_override, images, None).await
    }

    async fn start_assistant_message(&self, model: ModelRef) -> (usize, MessageId) {
        let (mi, message) = {
            let mut g = self.shared.lock();
            let message = Message {
                id: MessageId::new(),
                session_id: self.shared.id.clone(),
                seq: g.next_seq(),
                role: Role::Assistant,
                origin: MessageOrigin::Assistant,
                created_at: now_ms(),
                model: Some(model),
                parts: Vec::new(),
                usage: None,
                finish: None,
                error: None,
                finished_at: None,
                discarded: false,
                removed_at: None,
                client_msg_id: None,
            };
            let mi = g.push_message(message.clone());
            (mi, message)
        };
        if let Err(e) = self.shared.store.insert_message(&message).await {
            tracing::error!(session = %self.shared.id, "cannot persist assistant message: {e}");
        }
        (mi, message.id)
    }

    /// Message `mi` is asked for again, maybe from another model than before (the user switched
    /// while the step waited for its provider).
    async fn set_model(&self, mi: usize, model: &ModelRef) {
        if self.shared.lock().messages[mi].model.as_ref() == Some(model) {
            return;
        }
        self.shared.lock().messages[mi].model = Some(model.clone());
        self.reset_message(mi).await;
    }

    /// How long to wait before asking again after `end`: the provider is unavailable for now, and
    /// it has answered before, in this session or the ones that started it (else a wrong address or
    /// a local server that is off would look like an outage), or it tells an agent that it is asked
    /// too much. `None`: the step ends with its error.
    fn outage_wait(&self, outage: &mut Outage, end: &StreamEnd, model: &ModelRef, mi: usize) -> Option<Duration> {
        let gave_up = match (&end.error, end.finish) {
            // The provider ended the answer itself with an error it did not explain, or the stream
            // just stopped. An explained one is judged by what it says (`end.outage`).
            (None, Some(FinishReason::Error) | None) => !end.aborted,
            _ => false,
        };
        let retry_after = end.outage.or(gave_up.then_some(Duration::ZERO))?;
        let limit = Duration::from_secs(self.hub.config().limits.outage_wait_secs);
        if end.finish.is_some_and(|f| f != FinishReason::Error) {
            return None;
        }
        let answers = |messages: &[Message]| {
            messages.iter().any(|m| {
                m.model.as_ref().is_some_and(|x| x.provider == model.provider)
                    && matches!(m.finish, Some(FinishReason::Stop | FinishReason::ToolCalls | FinishReason::Length))
            })
        };
        let answered = || {
            answers(&self.shared.lock().messages[..mi])
                || self.hub.agents.above(&self.shared.id).iter().any(|a| self.hub.live_shared(a).is_some_and(|s| answers(&s.lock().messages)))
        };
        // Many agents started together may all be told to come back later; a chat's first message says so at once.
        let agent = !self.hub.agents.above(&self.shared.id).is_empty();
        if !(end.too_many && agent) && !answered() {
            return None;
        }
        outage.next(retry_after, end.started, limit)
    }

    /// The turn is to end at its next step boundary, or the daemon is stopping.
    async fn leaving(&self) {
        tokio::select! {
            _ = self.ctl.boundary.cancelled() => {}
            _ = self.ctl.park.cancelled() => {}
        }
    }

    /// Waits, telling the user, until it is time to ask the provider again: after `wait`, or as
    /// soon as a message arrives. `false` when the turn was stopped meanwhile.
    async fn wait_for_provider(&self, provider: &str, end: &StreamEnd, wait: Duration) -> bool {
        let reason = end.error.as_deref().unwrap_or("no answer");
        let secs = wait.as_secs();
        let human = if secs < 120 { format!("{secs}s") } else { format!("{} min", secs / 60) };
        // Before the notice: a message sent in answer to it must count.
        let mut input = self.ctl.input.subscribe();
        let model_changed = self.ctl.model_changed.notified();
        tokio::pin!(model_changed);
        model_changed.as_mut().enable();
        self.shared.lock().activity.waiting_for_provider(true);
        self.notice(NoticeLevel::Warn, format!("{provider} is unavailable ({reason}); the task waits and continues by itself, retrying in {human}"));
        tokio::select! {
            biased;
            _ = self.ctl.cancel.cancelled() => false,
            _ = self.ctl.boundary.cancelled() => false,
            _ = self.ctl.park.cancelled() => {
                // The daemon stops once running turns end, and this one may wait for hours: it ends
                // here and goes on with the next daemon.
                self.ctl.boundary.cancel();
                false
            }
            _ = input.changed() => true,
            _ = model_changed => true,
            _ = tokio::time::sleep(wait) => true,
        }
    }

    /// After an answer without tool calls: `true` when it did not finish the task (cut off at the
    /// output limit, or nothing but thinking) and the model was asked to go on. A few times in a
    /// row at most.
    async fn go_on(&self, mi: usize, finish: FinishReason) -> bool {
        const MOST: u32 = 3;
        let (id, index, part, what) = {
            let mut g = self.shared.lock();
            let helper = g.session.meta.get(codado_core::protocol::PROMPT_HELPER_META_KEY).is_some();
            let m = &mut g.messages[mi];
            let said = m.parts.iter().any(|p| matches!(p, Part::Text { text } if !text.trim().is_empty()));
            let (text, what) = match finish {
                FinishReason::Length => (
                    "Your answer was cut off by the output token limit. Continue from where it stopped, without repeating it, in smaller pieces (several smaller tool calls instead of one large one).",
                    "The response was cut off by the output token limit; continuing",
                ),
                FinishReason::Stop | FinishReason::Unknown if !said => (
                    "Your last response had neither text nor a tool call. Continue with the task, or give your final answer if it is done.",
                    "The model returned an empty response; asking it to continue",
                ),
                _ => return false,
            };
            if helper || self.ctl.cancel.is_cancelled() {
                return false;
            }
            let n = self.unfinished.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n >= MOST {
                return false;
            }
            let part = Part::Note { text: text.to_owned() };
            m.parts.push(part.clone());
            let (id, index) = (m.id.clone(), m.parts.len() as u32 - 1);
            g.emit(Event::PartStarted { session_id: self.shared.id.clone(), message_id: id.clone(), index, part: part.clone() });
            (id, index, part, format!("{what} ({}/{MOST}).", n + 1))
        };
        self.notice(NoticeLevel::Info, what);
        self.store_note(&id, index, &part).await;
        true
    }

    /// A line for the result of a call the model already made with the same result several times
    /// this turn: nothing is blocked, but a loop is named. Waiting on something is not a loop.
    fn repeated(&self, name: &str, input: &str, output: &str) -> Option<String> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let name = canonical_tool_name(name);
        if name.starts_with("agent_") || matches!(name, "job_output" | "browser" | "desktop" | "ask_user" | "todo" | "task") {
            return None;
        }
        let hash = |s: &str| {
            let mut h = DefaultHasher::new();
            s.hash(&mut h);
            h.finish()
        };
        let entry = (hash(&format!("{name}\0{input}")), hash(output));
        let times = {
            let mut recent = self.recent_calls.lock().unwrap_or_else(|e| e.into_inner());
            recent.push_back(entry);
            if recent.len() > 24 {
                recent.pop_front();
            }
            recent.iter().filter(|e| **e == entry).count()
        };
        if times == 8 {
            self.notice(NoticeLevel::Warn, format!("The model has made the same {name} call {times} times with the same result; it may be stuck."));
        }
        (times >= 3).then(|| {
            format!("\n\n[codado: you made this same call {times} times recently and got the same result each time. Repeating it will not change that: try a different approach, or tell the user what blocks you.]")
        })
    }

    /// Discards everything streamed into message `mi` (before a retry of the same step).
    async fn reset_message(&self, mi: usize) {
        let message = {
            let mut g = self.shared.lock();
            let id = g.messages[mi].id.clone();
            g.end_message(&id);
            let m = &mut g.messages[mi];
            m.parts.clear();
            m.usage = None;
            m.finish = None;
            m.error = None;
            m.finished_at = None;
            let message = m.clone();
            // Re-announcing the message replaces it in every client view.
            g.emit(Event::MessageStarted { session_id: self.shared.id.clone(), message: message.clone() });
            message
        };
        // Re-inserting an existing id replaces its header and drops all its parts.
        if let Err(e) = self.shared.store.insert_message(&message).await {
            tracing::error!(session = %self.shared.id, "cannot reset message: {e}");
        }
    }

    /// Records a failed request in the provider's health (and announces the change).
    fn provider_failed(&self, id: &str, e: &ProviderError) {
        let key = self.hub.provider_key(id);
        self.hub.health.record_error(id, e, key.as_deref());
        self.hub.publish_provider_status(id);
    }

    async fn stream(&self, provider: &dyn Provider, req: ChatRequest, mi: usize, mid: &MessageId) -> StreamEnd {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let cancel = self.ctl.cancel.clone();
        self.shared.lock().activity.step_started();
        let mut s = Streamer::new(self, mi, mid.clone(), provider.id());
        // Its turn at the provider (`crate::gate`), now and before each time it is asked again.
        let waits = Arc::new(AtomicBool::new(false));
        let asker = {
            let (waits, shared) = (waits.clone(), self.shared.clone());
            crate::gate::Asker::of(&self.hub, &self.shared.id).telling(move |w| {
                waits.store(w, SeqCst);
                shared.lock().activity.waiting_for_provider(w);
            })
        };
        let started = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            r = self.hub.gate.stream(provider, req, asker, cancel.child_token()) => Some(r),
            // Only while it has to wait: nothing is under way, so it goes on with the next daemon
            // instead of holding this one up.
            _ = self.leaving() => {
                self.ctl.boundary.cancel();
                None
            }
        };
        s.started = Instant::now();
        let mut events = match started {
            None => return s.end(None, true),
            Some(Err(e)) => {
                self.provider_failed(provider.id(), &e);
                s.outage = outage_of(&e);
                s.too_many = is_too_many(&e);
                s.context_overflow = e.is_context_overflow();
                s.garbled_output = e.is_garbled_output();
                s.garbled_repetition = e.is_garbled_repetition();
                s.request_rejected = !s.context_overflow && rejects_request(&e);
                return s.end(Some(e.to_string()), false);
            }
            Some(Ok(events)) => events,
        };
        let checkpoint_every = Duration::from_millis(self.hub.config().limits.checkpoint_ms);
        let (error, aborted) = loop {
            let flush_at = self.shared.flush_deadline();
            let checkpoint_at = (!s.dirty.is_empty()).then(|| s.last_checkpoint + checkpoint_every);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break (None, true),
                // Nothing is under way while it waits to ask again: no reason to hold a stop up.
                _ = self.leaving(), if waits.load(SeqCst) => {
                    if waits.load(SeqCst) {
                        self.ctl.boundary.cancel();
                        break (None, true);
                    }
                }
                item = events.next() => match item {
                    None => break (None, false),
                    Some(Ok(ev)) => s.on_event(ev),
                    Some(Err(e)) => {
                        if !cancel.is_cancelled() {
                            self.provider_failed(provider.id(), &e);
                        }
                        s.outage = outage_of(&e);
                        s.too_many = is_too_many(&e);
                        s.context_overflow = e.is_context_overflow();
                        s.garbled_output = e.is_garbled_output();
                        s.garbled_repetition = e.is_garbled_repetition();
                        break (Some(e.to_string()), false);
                    }
                },
                _ = sleep_until(flush_at), if flush_at.is_some() => self.shared.flush_due(),
                _ = sleep_until(checkpoint_at), if checkpoint_at.is_some() => s.checkpoint(),
            }
        };
        drop(events);
        s.end(error, aborted)
    }

    /// The usage of the request that streamed into message `mi`: what the provider reported, else,
    /// when it was stopped or `failed` after the provider had started answering, an estimate (see
    /// [`estimate_usage`]); `None` for a request that never got an answer (nothing to bill).
    fn request_usage(&self, end: &StreamEnd, failed: bool, mi: usize, meta: &ReqMeta) -> Option<Usage> {
        if end.usage.is_some() {
            return end.usage;
        }
        if !end.started || !(end.aborted || failed) {
            return None;
        }
        let g = self.shared.lock();
        let cache = self.media.lock().unwrap_or_else(|e| e.into_inner());
        let context = g.context_text();
        let compaction = g.compaction();
        let ctx = ConvertCtx {
            model: &meta.model,
            supports_images: false,
            images: converter::Images::All,
            context: context.as_deref(),
            compaction: compaction.as_ref(),
            media: &cache,
        };
        let last_context = g.session.usage.last_context_tokens;
        Some(estimate_usage(&g.messages, mi, last_context, self.profile().context_base, meta.tools_sent, &ctx, meta.roundtrip))
    }

    /// Finalizes the streamed message; returns the turn outcome when the turn ends here.
    /// `retried`: the priced usage of earlier requests of this step whose answers were discarded
    /// and asked again (see `step`). `side`: compaction summaries the step paid for, counted on
    /// the message and the totals without becoming the session's live context size.
    #[allow(clippy::too_many_arguments)]
    async fn finish_message(
        &self,
        mi: usize,
        mid: &MessageId,
        end: &StreamEnd,
        info: Option<&ModelInfo>,
        meta: &ReqMeta,
        retried: &[Usage],
        side: &[Usage],
    ) -> Option<TurnOutcome> {
        let error = match (&end.error, end.finish) {
            // The response was complete; a transport hiccup after it changes nothing.
            (Some(e), Some(f)) if !end.aborted && f != FinishReason::Error => {
                tracing::warn!(session = %self.shared.id, "ignoring stream error after the finish reason: {e}");
                None
            }
            (Some(e), _) => Some(e.clone()),
            // The provider gave up mid-answer: a failure, not a short answer.
            (None, Some(FinishReason::Error)) if !end.aborted => Some(FINISH_ERROR.to_owned()),
            (None, None) if !end.aborted => Some("The model response ended unexpectedly (no finish reason).".to_owned()),
            (None, _) => None,
        };
        let finish = if end.aborted {
            FinishReason::Aborted
        } else if error.is_some() {
            FinishReason::Error
        } else {
            end.finish.unwrap_or(FinishReason::Stop)
        };
        // Every request's cost goes into its usage (the provider's own figure, else the catalog
        // price), and the message's usage adds up every request that produced it, so spend
        // summaries computed from the stored messages count each request exactly once and agree
        // with the session's totals. A request stopped or cut off before the provider reported its
        // usage was billed all the same: it gets an estimate (`Usage::estimated`).
        let failed = end.error.is_some() || error.is_some();
        let this_request = self.request_usage(end, failed, mi, meta);
        let requests: Vec<Usage> = retried.iter().copied().chain(priced(this_request, info)).collect();
        let usage = side.iter().chain(&requests).fold(None, |sum: Option<Usage>, u| {
            Some(sum.map_or(*u, |mut s| {
                s.accumulate(u);
                s
            }))
        });
        let finished_at = now_ms();
        let header = {
            let mut g = self.shared.lock();
            let indices: Vec<u32> = g.messages[mi]
                .parts
                .iter()
                .enumerate()
                .filter(|(_, p)| matches!(p, Part::ToolCall(tc) if tc.state == ToolState::Streaming))
                .map(|(i, _)| i as u32)
                .collect();
            for index in indices {
                if let Some(Part::ToolCall(tc)) = g.messages[mi].parts.get_mut(index as usize) {
                    if end.aborted {
                        tc.state = ToolState::Aborted;
                        tc.ended_at = Some(now_ms());
                    } else if error.is_some() {
                        tc.state = ToolState::Aborted;
                        tc.output = Some(ToolOutput::error(NOT_EXECUTED_FAILED));
                        tc.ended_at = Some(now_ms());
                    } else {
                        tc.state = ToolState::Pending;
                        let parsed = serde_json::from_str::<Value>(&tc.input).unwrap_or(Value::Null);
                        tc.title = self.profile().tools.get(canonical_tool_name(&tc.name)).and_then(|t| t.title(&parsed));
                    }
                }
                g.part_updated(mi, index);
                g.checkpoint(mi, index);
            }
            let m = &mut g.messages[mi];
            m.usage = usage;
            m.finish = Some(finish);
            m.error = error.clone();
            m.finished_at = Some(finished_at);
            let header = Message {
                id: m.id.clone(),
                session_id: m.session_id.clone(),
                seq: m.seq,
                role: m.role,
                origin: m.origin.clone(),
                created_at: m.created_at,
                model: m.model.clone(),
                parts: Vec::new(),
                usage: m.usage,
                finish: m.finish,
                error: m.error.clone(),
                finished_at: m.finished_at,
                discarded: m.discarded,
                removed_at: m.removed_at,
                client_msg_id: None,
            };
            g.emit(Event::MessageFinished {
                session_id: self.shared.id.clone(),
                message_id: mid.clone(),
                usage,
                finish: Some(finish),
                error: error.clone(),
                finished_at: Some(finished_at),
            });
            g.end_message(mid);
            if !side.is_empty() {
                let keep = g.session.usage.last_context_tokens;
                for u in side {
                    g.session.usage.add(u, u.cost_usd.unwrap_or(0.0));
                }
                g.session.usage.last_context_tokens = keep;
                if requests.is_empty() {
                    let (totals, context) = (g.session.usage, g.context);
                    g.emit(Event::UsageUpdated { session_id: self.shared.id.clone(), totals, context });
                }
            }
            if let Some(last) = requests.last() {
                // One entry per request: `requests` and `last_context_tokens` stay per request.
                for u in &requests {
                    g.session.usage.add(u, u.cost_usd.unwrap_or(0.0));
                }
                let totals = g.session.usage;
                // An estimated request says nothing new about the live context (its
                // `last_context_tokens` stays the measured one): clients keep the last breakdown.
                let context = (!last.estimated).then(|| {
                    context_breakdown(meta.reasoning_chars, last.input_tokens, self.profile().context_base, meta.tools_sent)
                });
                if context.is_some() {
                    g.context = context;
                }
                g.emit(Event::UsageUpdated { session_id: self.shared.id.clone(), totals, context });
            }
            g.touch();
            g.mark_dirty();
            header
        };
        if let Err(e) = self.shared.store.update_message_header(&header).await {
            tracing::error!(session = %self.shared.id, "cannot persist message header: {e}");
        }
        if end.aborted {
            return Some(self.stopped_outcome());
        }
        if let Some(e) = error {
            self.notice(NoticeLevel::Error, format!("Model request failed: {e}"));
            return Some(TurnOutcome::Failed(e));
        }
        None
    }

    // ---- tools ----------------------------------------------------------------------------

    /// Runs the pending tool calls of message `mi`: consecutive read-only calls concurrently,
    /// mutating calls one at a time, all in call order.
    async fn run_tools(&self, mi: usize, finish: FinishReason) -> CallResult {
        let calls: Vec<(u32, ToolCallPart)> = {
            let g = self.shared.lock();
            g.messages[mi]
                .parts
                .iter()
                .enumerate()
                .filter_map(|(i, p)| match p {
                    Part::ToolCall(tc) if tc.state == ToolState::Pending => Some((i as u32, tc.clone())),
                    _ => None,
                })
                .collect()
        };
        *self.output_budget.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.step_output_budget(mi, calls.len()));
        let mut groups: Vec<Vec<(u32, ToolCallPart)>> = Vec::new();
        for call in calls {
            let read_only = self.is_read_only(&call.1.name);
            match groups.last_mut() {
                Some(g) if read_only && g.iter().all(|(_, c)| self.is_read_only(&c.name)) => g.push(call),
                _ => groups.push(vec![call]),
            }
        }
        for (gi, group) in groups.iter().enumerate() {
            if self.handing_off() {
                // Calls that never started stay pending; the next daemon runs them.
                return CallResult::Interrupted;
            }
            if self.ctl.cancel.is_cancelled() {
                self.abandon(mi, &groups[gi..], None);
                return CallResult::Aborted;
            }
            let results: Vec<CallResult> = if group.len() == 1 {
                vec![self.run_call(mi, group[0].0, &group[0].1, finish).await]
            } else {
                futures::future::join_all(group.iter().map(|(i, c)| self.run_call(mi, *i, c, finish))).await
            };
            let cut = results.contains(&CallResult::Aborted);
            if results.contains(&CallResult::Interrupted) || self.handing_off() {
                if cut {
                    // A call was cut off half-way: the later ones may depend on its effects, so
                    // they must not run blindly in the next daemon; the model decides once it
                    // sees what happened.
                    self.abandon(mi, &groups[gi + 1..], Some(NOT_EXECUTED_CUT_OFF));
                }
                return CallResult::Interrupted;
            }
            if cut || self.ctl.cancel.is_cancelled() {
                self.abandon(mi, &groups[gi + 1..], None);
                return CallResult::Aborted;
            }
            if results.contains(&CallResult::DenyStop) {
                self.abandon(mi, &groups[gi + 1..], Some(NOT_EXECUTED_DENIED));
                return CallResult::DenyStop;
            }
        }
        CallResult::Done
    }

    /// Stopping for a daemon handoff/shutdown (as opposed to a user abort, which always wins: the
    /// next daemon must not resume a turn the user stopped).
    fn handing_off(&self) -> bool {
        let reason = self.ctl.reason();
        reason != StopReason::Abort
            && (self.ctl.boundary.is_cancelled() || (self.ctl.cancel.is_cancelled() && reason == StopReason::Handoff))
    }

    /// How a permission wait ends when the turn is told to stop: a user abort or interrupt cancels
    /// the call; a daemon shutdown leaves it pending so the next daemon asks again.
    fn stopped_answer(&self) -> Answer {
        if self.ctl.cancel.is_cancelled() && !self.handing_off() { Answer::Cancelled } else { Answer::Interrupted }
    }

    /// Runs just before a call starts: `Some(message)` when it must not run after all.
    async fn recheck(
        &self,
        tool: &Arc<dyn codado_tools::Tool>,
        input: &Value,
        ctx: &ToolCtx,
        decided_in: codado_core::PermissionMode,
        approved: Option<&[PathBuf]>,
        approved_hosts: Option<&str>,
    ) -> Option<String> {
        let mode_now = self.shared.lock().session.permission_mode;
        recheck_call(tool, input, ctx, decided_in, mode_now, approved, approved_hosts).await
    }

    fn is_read_only(&self, name: &str) -> bool {
        self.profile().is_read_only(name)
    }

    /// Marks calls that will not run as aborted. `desktop` calls among them are recorded as never
    /// run: refused after "deny and stop", stopped otherwise (Stop, the stop hotkey, a call cut off).
    fn abandon(&self, mi: usize, groups: &[Vec<(u32, ToolCallPart)>], why: Option<&str>) {
        let mut unrun = Vec::new();
        {
            let mut g = self.shared.lock();
            for (index, call) in groups.iter().flatten() {
                if let Some(Part::ToolCall(tc)) = g.messages[mi].parts.get_mut(*index as usize)
                    && !tc.state.is_terminal()
                {
                    tc.state = ToolState::Aborted;
                    tc.output = why.map(ToolOutput::error);
                    tc.ended_at = Some(now_ms());
                    g.part_updated(mi, *index);
                    g.checkpoint(mi, *index);
                    unrun.push(call);
                }
            }
        }
        let outcome = if why == Some(NOT_EXECUTED_DENIED) { DesktopActivity::Refused } else { DesktopActivity::Stopped };
        for call in unrun {
            let input = serde_json::from_str(&call.input).unwrap_or(Value::Null);
            self.record_unrun_desktop(call, &input, outcome);
        }
    }

    /// The room the outputs of a step with `calls` calls (in message `mi`) have: what is left
    /// below the compaction ceiling after the last request's measured context and its answer,
    /// three quarters of it (estimates run low on code), as characters.
    fn step_output_budget(&self, mi: usize, calls: usize) -> OutputBudget {
        let g = self.shared.lock();
        let info = self.hub.providers().model_info(&g.session.model);
        let ceiling = crate::compact::auto_compact_ceiling(crate::compact::effective_context_window(info.as_ref()));
        let answer = g.messages.get(mi).map_or(0, crate::compact::message_tokens);
        let room = ceiling.saturating_sub(g.session.usage.last_context_tokens + answer);
        let chars = usize::try_from(room.saturating_mul(4) / 4 * 3).unwrap_or(usize::MAX);
        OutputBudget { remaining: chars.max(calls * MIN_OUTPUT_SHARE), unfinished: calls }
    }

    /// `output` shortened, when it is more than its share of the step's room in the context:
    /// several huge reads or fetches in one step would otherwise overflow the window in one go
    /// (and a provider that takes more than the window it lists gets a context the model is lost
    /// in). The calls still running keep their minimum share.
    fn fit_output(&self, mut output: ToolOutput) -> ToolOutput {
        let mut guard = self.output_budget.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = guard.as_mut() else { return output };
        b.unfinished = b.unfinished.saturating_sub(1);
        let allowance = b.remaining.saturating_sub(b.unfinished * MIN_OUTPUT_SHARE).max(MIN_OUTPUT_SHARE);
        let len = output.content.chars().count();
        if len > allowance + 200 {
            let saved = output.metadata.get("full_output_path").and_then(Value::as_str).map(str::to_owned);
            output.content = shorten_for_context(&output.content, allowance, saved.as_deref());
            output.truncated = true;
            output.metadata["shortened_for_context"] = serde_json::json!({ "chars": len, "kept": allowance });
        }
        b.remaining = b.remaining.saturating_sub(output.content.chars().count());
        output
    }

    /// A `desktop` call that never ran is recorded too (Settings › Desktop control's recent
    /// activity: `codado_tools::desktop::activity`); one that runs records itself.
    fn record_unrun_desktop(&self, call: &ToolCallPart, input: &Value, outcome: DesktopActivity) {
        if call_name_is(&call.name, codado_tools::desktop::NAME) {
            codado_tools::desktop::record_unrun(&self.shared.id, input, outcome);
        }
    }

    fn finish_call(&self, mi: usize, index: u32, state: ToolState, output: ToolOutput) {
        let mut output = self.fit_output(output);
        if matches!(state, ToolState::Completed | ToolState::Error) {
            let call = match self.shared.lock().messages[mi].parts.get(index as usize) {
                Some(Part::ToolCall(tc)) => Some((tc.name.clone(), tc.input.clone())),
                _ => None,
            };
            if let Some(line) = call.and_then(|(name, input)| self.repeated(&name, &input, &output.content)) {
                output.content.push_str(&line);
            }
        }
        let todos = output
            .metadata
            .get("todos")
            .and_then(|t| serde_json::from_value::<Vec<TodoItem>>(t.clone()).ok());
        // A background job this call started (`shell { background: true }` names it).
        let mcp_load = output.metadata.get("mcp_load").and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok());
        let started_job = (output.metadata.get("background").and_then(Value::as_bool) == Some(true))
            .then(|| output.metadata.get("job_id").and_then(Value::as_str).map(codado_core::JobId::from))
            .flatten();
        let mut g = self.shared.lock();
        let name = match g.messages[mi].parts.get(index as usize) {
            Some(Part::ToolCall(tc)) => tc.name.clone(),
            _ => String::new(),
        };
        // Files may have changed: the `@` mention index is rebuilt on the next query.
        if state != ToolState::Denied && matches!(name.as_str(), "write" | "edit" | "shell") {
            self.hub.files.invalidate();
        }
        if let Some(job) = &started_job {
            self.hub.announce_job_started(job);
        }
        if let Some(Part::ToolCall(tc)) = g.messages[mi].parts.get_mut(index as usize) {
            tc.state = state;
            tc.output = Some(output);
            tc.ended_at = Some(now_ms());
        }
        g.end_part(mi, index);
        g.part_updated(mi, index);
        g.checkpoint(mi, index);
        if let Some(todos) = todos {
            g.session.todos = todos;
            g.upserted();
        }
        // `mcp_search` loaded tools: their schemas join the requests from the next step on.
        if name == crate::mcp::SEARCH_TOOL
            && state == ToolState::Completed
            && let Some(names) = mcp_load
            && crate::mcp::add_loaded(&mut g.session.meta, &names)
        {
            g.upserted();
        }
    }

    fn set_call_state(&self, mi: usize, index: u32, state: ToolState) {
        let mut g = self.shared.lock();
        let mut running = None;
        if let Some(Part::ToolCall(tc)) = g.messages[mi].parts.get_mut(index as usize) {
            tc.state = state;
            if state == ToolState::Running {
                tc.started_at = Some(now_ms());
                running = Some((tc.name.clone(), tc.title.clone()));
            }
        }
        if let Some((name, title)) = running {
            g.activity.tool_running(&name, title);
        }
        g.part_updated(mi, index);
        g.checkpoint(mi, index);
    }

    async fn run_call(&self, mi: usize, index: u32, call: &ToolCallPart, finish: FinishReason) -> CallResult {
        // Only the session's own tool set: an `explore` agent cannot call `write` by naming it.
        let profile = self.profile();
        let Some(tool) = profile.tools.get(canonical_tool_name(&call.name)) else {
            let config = self.hub.config();
            let opt = crate::agents::OptIn { desktop: config.desktop.enabled, browser: config.browser.enabled };
            let msg = match turned_off(canonical_tool_name(&call.name), opt) {
                Some(off) => off,
                None => format!("Error: unknown tool `{}`. Available tools: {}.", call.name, profile.tools.names().join(", ")),
            };
            self.finish_call(mi, index, ToolState::Error, ToolOutput::error(msg));
            return CallResult::Done;
        };
        let parsed = match parse_arguments(&call.name, &call.input, finish) {
            Ok(v) => v,
            Err(msg) => {
                self.finish_call(mi, index, ToolState::Error, ToolOutput::error(msg));
                return CallResult::Done;
            }
        };
        // One normalized view of the call (aliases, key spellings, coercions applied, ambiguous
        // spellings refused) feeds the title, the permission decision, the prompt and `run`, so
        // what is judged and shown is exactly what executes.
        let raw = call_name_is(&call.name, codado_tools::desktop::NAME).then(|| parsed.clone());
        let mut input = match tool.normalize(parsed) {
            Ok(v) => v,
            Err(msg) => {
                if let Some(raw) = &raw {
                    self.record_unrun_desktop(call, raw, codado_tools::desktop::normalize_outcome(&msg));
                }
                self.finish_call(mi, index, ToolState::Error, ToolOutput::error(msg));
                return CallResult::Done;
            }
        };
        if canonical_tool_name(&call.name) == "task" {
            let cwd = self.shared.lock().session.cwd.clone();
            crate::agent_types::without_needless_worktree(&self.hub, &cwd, &mut input).await;
        }
        let (mode, cwd, rules, supports_images, mid, seq, images) = {
            let g = self.shared.lock();
            let info = self.hub.providers().model_info(&g.session.model);
            // `desktop` sends a part of a window only while the full image it belongs to surely
            // still reaches the model: it needs the conversation's images.
            let images = match raw {
                Some(_) => converter::image_tally(&g.messages, g.compaction().map_or(0, |c| c.first_kept_seq)),
                None => codado_tools::ImageTally::default(),
            };
            (
                g.session.permission_mode,
                PathBuf::from(&g.session.cwd),
                g.rules(),
                info.is_some_and(|i| i.supports_images),
                g.messages[mi].id.clone(),
                g.messages[mi].seq,
                images,
            )
        };
        // One reading of the configuration for the whole call (a settings change mid-call applies
        // to the next one).
        let config = self.hub.config();
        let mut ctx = ToolCtx {
            session_id: self.shared.id.clone(),
            cwd: cwd.clone(),
            cancel: self.ctl.cancel.child_token(),
            detach: self.ctl.detach_token(),
            wait_over: self.ctl.wait_token(),
            output: OutputSink::none(),
            files: self.hub.file_times(&self.shared.id),
            blobs: self.hub.blobs.clone(),
            limits: config.limits.clone(),
            jobs: self.hub.jobs.clone(),
            shell: config.shell.clone(),
            supports_images,
            policy: self.hub.policy.clone(),
            // The agent tools reach this session's agents through it; a session whose tool set has
            // none of them (an agent that may not start agents) gets no runner at all.
            subagent: profile.agents.then(|| {
                Arc::new(crate::agents::AgentRunner {
                    hub: self.hub.clone(),
                    shared: self.shared.clone(),
                    ctl: self.ctl.clone(),
                    call_id: call.call_id.clone(),
                    asked_to_merge: Default::default(),
                }) as Arc<dyn codado_tools::SubagentRunner>
            }),
            user_note: None,
            mode,
            // `write` and `edit` hand it what they replaced, for "Rewind files" (crate::checkpoints).
            history: crate::checkpoints::Recorder::for_call(
                &self.hub,
                &config,
                &self.shared.id,
                (&mid, seq),
                &call.call_id,
                canonical_tool_name(&call.name),
            ),
            memory: config.memory.enabled.then(|| codado_tools::MemoryStore::new(&self.hub.data_dir, &cwd)),
            images,
        };
        let message_id = mid.clone();
        // Describing the call and resolving its targets read the file system (diff previews,
        // symlink resolution): keep that off the async workers.
        // ---- safety limits ----
        // An agent's report that came in since the user last wrote (the wake turn it starts, or
        // steered into this one) is read like a web page.
        if !self.untrusted.load(std::sync::atomic::Ordering::Relaxed) && crate::safety::agent_report_since_user(&self.shared.lock().messages) {
            self.untrusted.store(true, std::sync::atomic::Ordering::Relaxed);
            self.hub.safety_downloads(&self.shared.id).set_untrusted(true);
        }
        let safety = crate::safety::SafetyInput {
            cfg: config.safety.clone(),
            tightened: self.untrusted.load(std::sync::atomic::Ordering::Relaxed),
            downloads: self.hub.safety_downloads(&self.shared.id).snapshot(),
            secrets: self.hub.secret_values(),
            known_ssh_hosts: self.hub.known_ssh_hosts.clone(),
        };
        let decision = {
            let (t, i, c) = (tool.clone(), input.clone(), ctx.clone());
            let (name, kind, rules, cwd) = (call.name.clone(), tool.kind_for(&input), rules, cwd.clone());
            let settings = config.permissions.clone();
            match tokio::task::spawn_blocking(move || decide(&*t, &name, kind, mode, &i, &c, &rules, &cwd, &settings, &safety)).await {
                Ok(d) => d,
                Err(e) => {
                    let msg = format!("Error: the {} tool failed to describe the call: {e}", call.name);
                    self.record_unrun_desktop(call, &input, DesktopActivity::Error);
                    self.finish_call(mi, index, ToolState::Error, ToolOutput::error(msg));
                    return CallResult::Done;
                }
            }
        };
        let Decision { info, verdict, approved_targets, approved_hosts, network, safety } = decision;
        // An agent in a git worktree changes only its worktree, in every mode.
        let verdict = {
            let meta = self.shared.lock().session.meta.clone();
            match outside_worktree(&meta, tool.kind_for(&input), approved_targets.as_deref()) {
                Some(msg) => Verdict::Deny(msg),
                None => verdict,
            }
        };
        // ---- safety limits ----: the user hears of every refusal, ask and note (even in `auto`,
        // even when the session is not open), and a refusal's output says why.
        if let Some(report) = &safety.report {
            self.shared.lock().emit(Event::SafetyHit {
                session_id: self.shared.id.clone(),
                call_id: call.call_id.clone(),
                tool: call.name.clone(),
                report: report.clone(),
            });
        }
        if !matches!(verdict, Verdict::Deny(_)) && !safety.downloads.is_empty() {
            self.hub.safety_downloads(&self.shared.id).record(&safety.downloads);
        }
        let brings_untrusted = !matches!(verdict, Verdict::Deny(_)) && crate::safety::brings_untrusted_content(canonical_tool_name(&call.name), approved_targets.as_deref(), &cwd, &input, safety.untrusted);
        // An agent started with `wait` must not inherit the taint of its own report: that one
        // counts once the call is over.
        let untrusted_after = brings_untrusted && canonical_tool_name(&call.name) == "task";
        if brings_untrusted && !untrusted_after {
            // What this call brings in is read by the model before the next call is judged (a
            // refused call brings nothing).
            self.untrusted.store(true, std::sync::atomic::Ordering::Relaxed);
            self.hub.safety_downloads(&self.shared.id).set_untrusted(true);
        }
        let asked = matches!(verdict, Verdict::Ask(_) | Verdict::AskOnce(_));
        match verdict {
            Verdict::Allow => {}
            Verdict::Deny(msg) => {
                let mut output = ToolOutput::error(msg);
                if let Some(report) = &safety.report {
                    output.metadata = serde_json::json!({ "safety": crate::safety::metadata(report) });
                }
                self.record_unrun_desktop(call, &input, DesktopActivity::Refused);
                self.finish_call(mi, index, ToolState::Denied, output);
                return CallResult::Done;
            }
            Verdict::Ask(_) | Verdict::AskOnce(_) => {
                let (note, remember) = match &verdict {
                    Verdict::Ask(n) => (n.clone(), true),
                    Verdict::AskOnce(n) => (n.clone(), false),
                    _ => (None, true),
                };
                // The prompt always says what will run: a tool that describes nothing gets its
                // arguments shown instead of an empty request.
                let shown = if info.detail.trim().is_empty() { describe_arguments(&input) } else { info.detail.clone() };
                let detail = match note {
                    Some(n) if shown.is_empty() => n,
                    Some(n) => format!("{n}\n\n{shown}"),
                    None => shown,
                };
                // Calls that must be looked at every time offer allow-once only.
                // A path with wildcards is never remembered (`permissions::rememberable`).
                let pattern = if remember { info.pattern.clone().filter(|p| permissions::rememberable(&call.name, p)) } else { None };
                let (title, detail, pattern) = display_safe_request(&info.title, detail, pattern);
                let request = PermissionRequest {
                    id: RequestId::new(),
                    session_id: self.shared.id.clone(),
                    message_id: mid,
                    call_id: call.call_id.clone(),
                    tool: call.name.clone(),
                    title,
                    detail,
                    always_options: if remember { mcp_always_options(&call.name) } else { Vec::new() },
                    pattern,
                    created_at: now_ms(),
                };
                // "Always allow" on another prompt answers this one only if the rules then allow
                // this very call (the same decision re-run on it), never by comparing patterns.
                let judged = remember.then(|| permissions::Judged {
                    mode,
                    tool: call.name.clone(),
                    kind: tool.kind_for(&input),
                    input: input.clone(),
                    pattern: info.pattern.clone(),
                    cwd: cwd.clone(),
                    targets: approved_targets.clone(),
                    network: network.clone(),
                    policy: ctx.policy.clone(),
                    settings: config.permissions.clone(),
                });
                match self.ask(mi, index, request, judged).await {
                    Answer::Allow(note) => {
                        ctx.user_note = note;
                    }
                    Answer::Deny(note) => {
                        let stop = note.is_none();
                        // The codado-data guard says what to use instead of the shell (or why an
                        // MCP call may not name codado's data).
                        let denied = if crate::permissions::is_codado_data_guard(&verdict) {
                            format!("{} {}", converter::DENIED_RESULT, crate::permissions::codado_data_denied_hint(&verdict))
                        } else {
                            converter::DENIED_RESULT.to_owned()
                        };
                        let text = match note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                            Some(n) => format!("{denied} The user said: {n}"),
                            None => denied,
                        };
                        self.record_unrun_desktop(call, &input, DesktopActivity::Refused);
                        self.finish_call(mi, index, ToolState::Denied, ToolOutput::error(text));
                        return if stop { CallResult::DenyStop } else { CallResult::Done };
                    }
                    Answer::Cancelled => {
                        self.record_unrun_desktop(call, &input, DesktopActivity::Stopped);
                        self.finish_call(mi, index, ToolState::Aborted, ToolOutput::error(converter::ABORTED_RESULT));
                        return CallResult::Aborted;
                    }
                    Answer::Interrupted => return CallResult::Interrupted,
                }
            }
        }

        if self.handing_off() {
            if asked {
                // Allowed but never started: ask again after the handoff.
                self.set_call_state(mi, index, ToolState::Pending);
            }
            return CallResult::Interrupted;
        }
        if self.ctl.cancel.is_cancelled() {
            self.record_unrun_desktop(call, &input, DesktopActivity::Stopped);
            self.finish_call(mi, index, ToolState::Aborted, ToolOutput::error(converter::ABORTED_RESULT));
            return CallResult::Aborted;
        }
        // Execution-time recheck: what was judged (or approved) must still be what the tool will
        // touch. A link planted between the decision and now, or a mode switch while the call
        // waited for an answer, ends the call before it starts.
        if let Some(refusal) = self.recheck(&tool, &input, &ctx, mode, approved_targets.as_deref(), approved_hosts.as_deref()).await {
            self.record_unrun_desktop(call, &input, DesktopActivity::Refused);
            self.finish_call(mi, index, ToolState::Denied, ToolOutput::error(refusal));
            return CallResult::Done;
        }
        self.set_call_state(mi, index, ToolState::Running);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        ctx.output = OutputSink::new(tx);
        let tool_task = tool.clone();
        let mut join = tokio::spawn(async move { tool_task.run(input, ctx).await });
        let mut live = LiveOutput::default();
        let mut grace: Option<tokio::time::Instant> = None;
        let result = loop {
            let flush_at = self.shared.flush_deadline();
            tokio::select! {
                biased;
                r = &mut join => break r.map_err(|e| e.to_string()),
                Some(chunk) = rx.recv() => live.forward(self, mi, index, &message_id, chunk),
                _ = self.ctl.cancel.cancelled(), if grace.is_none() => {
                    grace = Some(tokio::time::Instant::now() + TOOL_CANCEL_GRACE);
                }
                _ = tokio::time::sleep_until(grace.unwrap_or_else(tokio::time::Instant::now)), if grace.is_some() => {
                    join.abort();
                    break Err("the tool did not stop within the cancel grace period".to_owned());
                }
                _ = sleep_until(flush_at), if flush_at.is_some() => self.shared.flush_due(),
            }
        };
        while let Ok(chunk) = rx.try_recv() {
            live.forward(self, mi, index, &message_id, chunk);
        }
        // A failure while the turn is being cancelled is the cancellation; a call that succeeded
        // anyway (or just before) reports what really happened, since its effects are real.
        let cancel_seen = self.ctl.cancel.is_cancelled();
        let (state, mut output) = match result {
            Ok(output) if cancel_seen && output.is_error => {
                let output = if output.content.trim().is_empty() { ToolOutput::error(converter::ABORTED_RESULT) } else { output };
                (ToolState::Aborted, output)
            }
            Ok(output) if output.is_error => (ToolState::Error, output),
            Ok(output) => (ToolState::Completed, output),
            Err(_) if cancel_seen => (ToolState::Aborted, ToolOutput::error(converter::ABORTED_RESULT)),
            Err(e) => (ToolState::Error, ToolOutput::error(format!("Error: the {} tool crashed: {e}", call.name))),
        };
        // Type-check feedback (docs/LSP_PLAN.md): the language server's verdict on an edited file,
        // and a warm server for a file the session may edit next.
        if state == ToolState::Completed {
            match canonical_tool_name(&call.name) {
                "edit" | "write" => {
                    let stop = self.ctl.cancel.child_token();
                    let detach = self.ctl.detach_token();
                    tokio::select! {
                        _ = crate::lsp::after_edit(&self.hub.lsp, &mut output, &cwd, mode, &stop) => {}
                        _ = detach.cancelled() => {}
                    }
                }
                "read" if self.profile().tools.get("edit").is_some() => crate::lsp::after_read(&self.hub.lsp, &output, &cwd, mode),
                _ => {}
            }
        }
        // The user pressed the desktop tool's stop hotkey: the turn ends as if they had pressed Stop.
        let stop_turn = call_name_is(&call.name, codado_tools::desktop::NAME) && output.metadata.get("stop_turn") == Some(&Value::Bool(true));
        // ---- safety limits ----: a noted call says so in its result; an asked one keeps the record.
        if let Some(report) = &safety.report {
            if let Some(line) = crate::safety::note_line(&safety) {
                if !output.content.is_empty() && !output.content.ends_with('\n') {
                    output.content.push('\n');
                }
                output.content.push_str(&line);
            }
            if !output.metadata.is_object() {
                output.metadata = serde_json::json!({});
            }
            output.metadata["safety"] = crate::safety::metadata(report);
        }
        self.finish_call(mi, index, state, output);
        if untrusted_after {
            self.untrusted.store(true, std::sync::atomic::Ordering::Relaxed);
            self.hub.safety_downloads(&self.shared.id).set_untrusted(true);
        }
        if stop_turn {
            self.ctl.stop(StopReason::Abort);
            return CallResult::Aborted;
        }
        if state == ToolState::Aborted { CallResult::Aborted } else { CallResult::Done }
    }

    async fn ask(&self, mi: usize, index: u32, request: PermissionRequest, judged: Option<permissions::Judged>) -> Answer {
        let stopping = [&self.ctl.cancel, &self.ctl.boundary, &self.ctl.park];
        if stopping.iter().any(|t| t.is_cancelled()) {
            // Never open a prompt nobody will be able to answer before the turn ends.
            return self.stopped_answer();
        }
        if self.profile().never_asks {
            return Answer::Deny(Some(crate::prompt_helper::NEVER_ASKS_NOTE.to_owned()));
        }
        let (tx, rx) = oneshot::channel();
        let request_id = request.id.clone();
        self.hub.register_request(&request_id, &self.shared.id);
        {
            let mut g = self.shared.lock();
            if let Some(Part::ToolCall(tc)) = g.messages[mi].parts.get_mut(index as usize) {
                tc.state = ToolState::AwaitingPermission;
            }
            g.part_updated(mi, index);
            g.checkpoint(mi, index);
            g.activity.waiting_for_permission(&request.tool, &request.title);
            g.pending.push(PendingPermission { request: request.clone(), reply: Some(tx), judged });
            g.emit(Event::PermissionRequested { session_id: self.shared.id.clone(), request });
            g.set_status(SessionStatus::AwaitingPermission);
        }
        let answer = tokio::select! {
            biased;
            _ = self.ctl.cancel.cancelled() => self.stopped_answer(),
            _ = self.ctl.boundary.cancelled() => self.stopped_answer(),
            // A graceful stop must not wait for a human who may never come back.
            _ = self.ctl.park.cancelled() => self.stopped_answer(),
            r = rx => match r {
                Ok((PermissionDecision::AllowOnce | PermissionDecision::AllowAlways, note)) => Answer::Allow(note),
                Ok((PermissionDecision::Deny, note)) => Answer::Deny(note),
                Err(_) => Answer::Cancelled,
            },
        };
        self.hub.unregister_request(&request_id);
        let mut g = self.shared.lock();
        let still_pending = g.pending.iter().position(|p| p.request.id == request_id);
        if let Some(pos) = still_pending {
            g.pending.remove(pos);
            if matches!(answer, Answer::Cancelled) {
                g.emit(Event::PermissionResolved {
                    session_id: self.shared.id.clone(),
                    request_id: request_id.clone(),
                    decision: PermissionDecision::Deny,
                });
            }
        }
        if g.pending.is_empty() && g.session.status == SessionStatus::AwaitingPermission {
            g.set_status(SessionStatus::Running);
        }
        answer
    }

    /// After a restart: run the calls of the last assistant message that never started. `Ok`
    /// tells whether there were any; `Err` ends the turn.
    async fn finish_interrupted_step(&self) -> Result<bool, TurnOutcome> {
        let (mi, finish) = {
            let mut g = self.shared.lock();
            let Some(mi) = g.messages.len().checked_sub(1) else { return Ok(false) };
            if g.messages[mi].role != Role::Assistant {
                return Ok(false);
            }
            let mut any = false;
            let indices: Vec<u32> = (0..g.messages[mi].parts.len() as u32).collect();
            for i in indices {
                if let Some(Part::ToolCall(tc)) = g.messages[mi].parts.get_mut(i as usize)
                    && matches!(tc.state, ToolState::Pending | ToolState::AwaitingPermission)
                {
                    tc.state = ToolState::Pending;
                    any = true;
                    g.part_updated(mi, i);
                }
            }
            if !any {
                return Ok(false);
            }
            (mi, g.messages[mi].finish.unwrap_or(FinishReason::ToolCalls))
        };
        match self.run_tools(mi, finish).await {
            CallResult::Done => Ok(true),
            CallResult::DenyStop => Err(TurnOutcome::Stopped),
            CallResult::Aborted => Err(self.stopped_outcome()),
            CallResult::Interrupted => Err(TurnOutcome::Interrupted),
        }
    }
}

#[derive(Default)]
struct LiveOutput {
    bytes: usize,
    capped: bool,
}

impl LiveOutput {
    fn forward(&mut self, turn: &Turn, mi: usize, index: u32, mid: &MessageId, chunk: String) {
        if self.capped || chunk.is_empty() {
            return;
        }
        let chunk = if self.bytes + chunk.len() > LIVE_OUTPUT_MAX_BYTES {
            self.capped = true;
            "\n[live output truncated; the full result is shown when the tool finishes]\n".to_owned()
        } else {
            chunk
        };
        self.bytes += chunk.len();
        let mut g = turn.shared.lock();
        if let Some(Part::ToolCall(tc)) = g.messages[mi].parts.get_mut(index as usize) {
            tc.output.get_or_insert_with(ToolOutput::default).content.push_str(&chunk);
        }
        g.delta(mid, index, Delta::ToolOutput(chunk));
    }
}

/// The error for a call of an opt-in tool the user has not turned on (`desktop`, `browser`):
/// that it is off and where the user turns it on, instead of "unknown tool". `None` for any other
/// tool, and for an opt-in tool that is on (a session that does not get it, like an `explore`
/// agent without `desktop`, hears that it is unknown).
pub(crate) fn turned_off(name: &str, opt: crate::agents::OptIn) -> Option<String> {
    let (what, place) = match name {
        codado_tools::desktop::NAME if !opt.desktop => ("desktop control (the `desktop` tool)", "Settings › Desktop control"),
        codado_tools::browser::NAME if !opt.browser => ("the `browser` tool", "Settings › Browser"),
        _ => return None,
    };
    Some(format!(
        "Error: {what} is turned off. Only the user can turn it on, in {place} (or in config.toml). Do not retry; do the task another way, or ask the user to turn it on."
    ))
}

/// What the permission layer decided about one call, with the resolved targets it judged.
pub(crate) struct Decision {
    pub(crate) info: codado_tools::PermissionInfo,
    pub(crate) verdict: Verdict,
    /// The targets (through symlinks) the decision was made on; `None` when the tool could not
    /// name them.
    pub(crate) approved_targets: Option<Vec<PathBuf>>,
    /// The hosts the decision was made on (`NetworkTarget::host`); `None` when the tool said it
    /// contacts none.
    pub(crate) approved_hosts: Option<String>,
    /// What the call sends over the network (`Tool::network_target`), as judged.
    pub(crate) network: Option<codado_tools::NetworkTarget>,
    /// What the safety limits made of the call (`crate::safety`).
    pub(crate) safety: crate::safety::SafetyCheck,
}

/// Describes a call and decides on it, from one reading of the tool's own view of its arguments.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decide(
    tool: &dyn codado_tools::Tool,
    name: &str,
    kind: ToolKind,
    mode: codado_core::PermissionMode,
    input: &Value,
    ctx: &ToolCtx,
    rules: &[permissions::PermissionRule],
    cwd: &std::path::Path,
    settings: &codado_core::config::PermissionsConfig,
    safety: &crate::safety::SafetyInput,
) -> Decision {
    let info = tool.permission(input, ctx);
    let targets = tool.target_paths(input, ctx);
    let network = tool.network_target(input, ctx);
    let verdict = permissions::evaluate(&Check {
        mode,
        tool: name,
        kind,
        input,
        pattern: info.pattern.as_deref(),
        cwd,
        rules,
        targets: targets.as_deref(),
        network: network.as_ref(),
        policy: &ctx.policy,
        settings,
    });
    // ---- safety limits ---- (docs/security/HARD_LIMITS_PLAN.md): judged in every mode, `auto`
    // included, and for agents; the stricter of the two verdicts wins. `evaluate` is unchanged.
    let mut check = crate::safety::check(name, kind, mode, input, ctx, targets.as_deref(), cwd, safety);
    // The codado-data guard (a shell command, or an MCP call's arguments) asks in the ask modes;
    // in `auto` it follows `auto_waits` like the limits' own codado hits (refused unless the user
    // would rather be asked).
    let codado_guard = permissions::is_codado_data_guard(&verdict);
    let codado_hint = permissions::codado_data_denied_hint(&verdict);
    if codado_guard && mode == codado_core::PermissionMode::Auto {
        crate::safety::add_codado_guard(&mut check, mode, safety, name);
    }
    let mut safety = check;
    if matches!(verdict, Verdict::Deny(_)) {
        // The ordinary rules already refuse it (read-only mode, a deny rule): that is what the
        // user and the model hear, not a safety limit.
        safety.verdict = None;
        safety.report = None;
    }
    let mut verdict = crate::safety::combine(verdict, &safety);
    if codado_guard && let Verdict::Deny(message) = &mut verdict {
        // What to use instead of the shell (sessions are tidied with codado's own tools).
        message.push(' ');
        message.push_str(codado_hint);
    }
    // ---- end safety limits ----
    let approved_targets = targets.as_deref().map(permissions::real_targets);
    let approved_hosts = network.as_ref().map(|n| n.host.clone());
    Decision { info, verdict, approved_targets, approved_hosts, network, safety }
}

/// An agent in a git worktree (`meta.agent.worktree`) changes only its worktree: a mutating call
/// whose targets lie in its lead's checkout is refused, whatever the mode (the lead's folder is
/// in the agent's permission scope only when the worktree sits inside it). The agents it starts
/// and forks of it inherit the guard (`meta.worktree_guard`, see [`crate::worktree::guards`]).
/// `targets` are real paths ([`permissions::real_targets`]); a network or device spelling
/// (`\\localhost\C$\…`, `\\?\UNC\…`, `\\.\…`) may name the lead's checkout under another name and
/// is refused too.
pub(crate) fn outside_worktree(meta: &Value, kind: ToolKind, targets: Option<&[PathBuf]>) -> Option<String> {
    if kind != ToolKind::Mutating {
        return None;
    }
    let targets = targets?;
    let guards = crate::worktree::guards(meta);
    let own = std::path::Path::new(&guards.first()?.path);
    if let Some(odd) = targets.iter().find(|t| unresolved_spelling(t)) {
        return Some(format!(
            "Error: you work in a git worktree ({}), and {} is a network or device path, which can name your lead's checkout under another name. Use the plain path of a file in your worktree.",
            own.display(),
            odd.display()
        ));
    }
    for guard in &guards {
        let repo = std::path::Path::new(&guard.repo);
        let Some(hit) = targets.iter().find(|t| !codado_tools::is_within(t, own) && codado_tools::is_within(t, repo)) else { continue };
        let mine = hit
            .strip_prefix(codado_tools::real_path(repo))
            .ok()
            .map(|rel| format!(" The same file in your worktree is {}.", own.join(rel).display()))
            .unwrap_or_default();
        return Some(format!(
            "Error: you work in a git worktree ({}), and {} is in your lead's checkout, which is not yours to change. Do not retry there; change the file in your worktree.{mine}",
            own.display(),
            hit.display()
        ));
    }
    None
}

/// A target that path resolution left in a network, device or verbatim spelling (on Windows: two
/// leading separators of either kind, or a reserved device name), so comparing it with a local
/// folder says nothing.
fn unresolved_spelling(target: &std::path::Path) -> bool {
    let s = target.as_os_str().to_string_lossy();
    codado_tools::is_network_path(target) || (cfg!(windows) && s.len() >= 2 && s.as_bytes()[..2].iter().all(|b| matches!(b, b'/' | b'\\')))
}

/// The registered tool a call names: the aliases models use for some tools (`search` for
/// `web_search`...) resolve to that tool. Permission rules use the same names (see
/// `permissions::family`).
/// What "allow always" can remember besides the call's own tool: for an MCP tool, every tool of
/// its server.
fn mcp_always_options(name: &str) -> Vec<codado_core::AlwaysOption> {
    match codado_mcp::names::server_of(name) {
        Some(server) => vec![codado_core::AlwaysOption {
            pattern: codado_mcp::names::server_pattern(server),
            label: format!("Always allow every tool of {server}"),
        }],
        None => Vec::new(),
    }
}

fn call_name_is(called: &str, tool: &str) -> bool {
    canonical_tool_name(called) == tool
}

pub(crate) fn canonical_tool_name(name: &str) -> &str {
    match name {
        "search" | "websearch" | "google_search" => "web_search",
        "outline" => "file_outline",
        "symbol" | "find_symbols" => "find_symbol",
        "subagent" | "spawn_agent" | "start_agent" => "task",
        "read_agent" | "agent_status" | "list_agents" => "agent_read",
        "send_agent" | "message_agent" | "agent_message" => "agent_send",
        "wait_agent" | "wait_agents" | "agents_wait" => "agent_wait",
        "stop_agent" | "kill_agent" | "agent_kill" => "agent_stop",
        "computer" | "computer_use" | "screen" => "desktop",
        other => other,
    }
}

/// The check that runs just before a call starts:
/// `Some(message)` when it must not run after all. `decided_in` is the mode the permission
/// decision was made in, `mode_now` the session's mode now, and `approved` the targets the
/// decision saw (`None`: the tool names none), `approved_hosts` the hosts it saw.
pub(crate) async fn recheck_call(
    tool: &Arc<dyn codado_tools::Tool>,
    input: &Value,
    ctx: &ToolCtx,
    decided_in: codado_core::PermissionMode,
    mode_now: codado_core::PermissionMode,
    approved: Option<&[PathBuf]>,
    approved_hosts: Option<&str>,
) -> Option<String> {
    // A switch into read-only mode stops a mutating call that was approved before it. One decided
    // in read-only mode was judged there (only `ask_user`, a question, gets through) and runs.
    if tool.kind_for(input) == ToolKind::Mutating
        && mode_now == codado_core::PermissionMode::ReadOnly
        && decided_in != codado_core::PermissionMode::ReadOnly
    {
        return Some(
            "Error: the session was switched to read-only mode, so this call was not run. Do not retry; describe the change you would make instead."
                .to_owned(),
        );
    }
    if decided_in == codado_core::PermissionMode::Auto && mode_now == codado_core::PermissionMode::Auto {
        return None;
    }
    // A call may reach only hosts the decision saw: `web_search`'s engines follow settings that can
    // change while its prompt is open.
    if let Some(now) = tool.network_target(input, ctx) {
        let seen = approved_hosts.unwrap_or_default();
        if !now.host.split_whitespace().all(|h| seen.split_whitespace().any(|s| s.eq_ignore_ascii_case(h))) {
            return Some(
                "Error: the hosts this call would contact changed between the permission check and the start of the call (a setting changed), so it was not run. Retry to be asked again."
                    .to_owned(),
            );
        }
    }
    let approved = approved?;
    let (t, i, c) = (tool.clone(), input.clone(), ctx.clone());
    let now = tokio::task::spawn_blocking(move || t.target_paths(&i, &c).map(|p| permissions::real_targets(&p))).await;
    match now {
        Ok(Some(now)) if now == approved => None,
        _ => Some(
            "Error: the files this call touches changed between the permission check and the start of the call (a link or directory was replaced), so it was not run. Check the target and retry."
                .to_owned(),
        ),
    }
}

/// Characters that can make text on a screen say something other than what it holds: control
/// characters (an escape sequence can rewrite the terminal, a carriage return the line), bidi
/// overrides that reorder what follows, line separators, annotation controls, and everything Unicode
/// lets a renderer draw as nothing (`Default_Ignorable_Code_Point`, reserved code points included):
/// tag characters and variation selectors can spell out a whole text nobody sees. Newline and tab
/// stay: prompts are multi-line. An emoji built with joiners or tags (a family, the flag of Scotland)
/// shows its escapes; only a plain U+FE0F is left alone, see [`is_emoji_selector`].
fn is_deceptive(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// Symbols with an emoji form, by block. Wider than the exact list on purpose: a wrong yes only lets
/// one selector through after a visible symbol, which can hide a bit but no text.
fn has_emoji_form(c: char) -> bool {
    matches!(
        c,
        '\u{00A9}'
            | '\u{00AE}'
            | '\u{203C}'
            | '\u{2049}'
            | '\u{2122}'
            | '\u{2139}'
            | '\u{2194}'..='\u{21AA}'
            | '\u{231A}'..='\u{23FA}'
            | '\u{24C2}'
            | '\u{25AA}'..='\u{25FE}'
            | '\u{2600}'..='\u{27BF}'
            | '\u{2934}'
            | '\u{2935}'
            | '\u{2B05}'..='\u{2B55}'
            | '\u{3030}'
            | '\u{303D}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1F000}'..='\u{1FAFF}'
    )
}

/// Whether the U+FE0F at byte `at` of `text` is the one ordinary emoji carry, where an escape would
/// only be noise: directly after a symbol with an emoji form or on a keycap (`1`, U+FE0F, U+20E3).
/// Anywhere else it is deceptive, and so is one with anything invisible right after it: a run of
/// selectors can encode any data, so the whole run shows.
fn is_emoji_selector(text: &str, at: usize) -> bool {
    let Some(base) = text[..at].chars().next_back() else { return false };
    match text[at..].chars().nth(1) {
        Some('\u{20E3}') => matches!(base, '#' | '*' | '0'..='9'),
        Some(next) if is_deceptive(next) => false,
        _ => has_emoji_form(base),
    }
}

/// [`is_deceptive`] for the character `c` at byte `at` of `text`, where its neighbours can clear it.
fn is_deceptive_at(text: &str, at: usize, c: char) -> bool {
    is_deceptive(c) && !(c == '\u{FE0F}' && is_emoji_selector(text, at))
}

/// Whether `text` holds anything [`escape_deceptive`] would escape.
fn has_deceptive(text: &str) -> bool {
    text.char_indices().any(|(at, c)| is_deceptive_at(text, at, c))
}

/// `text` with every deceptive character (see [`is_deceptive_at`]) replaced by a visible escape such
/// as `\x1b` or `\u{202e}`. Unchanged text is returned as is.
fn escape_deceptive(text: &str) -> std::borrow::Cow<'_, str> {
    if !has_deceptive(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for (at, c) in text.char_indices() {
        if is_deceptive_at(text, at, c) {
            let code = u32::from(c);
            if code < 0x100 {
                out.push_str(&format!("\\x{code:02x}"));
            } else {
                out.push_str(&format!("\\u{{{code:04x}}}"));
            }
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// A line of a request's detail that is a JSON document (`ask_user` sends its choices as one,
/// which clients parse): the same document with every string escaped (see [`escape_deceptive`]),
/// so it stays valid JSON, and whether anything was escaped. Characters JSON itself escapes
/// (`\u001b`) count as what they decode to.
fn escape_json_line(line: &str) -> Option<(String, bool)> {
    fn esc(s: String, found: &mut bool) -> String {
        match escape_deceptive(&s) {
            std::borrow::Cow::Owned(e) => {
                *found = true;
                e
            }
            std::borrow::Cow::Borrowed(_) => s,
        }
    }
    fn walk(v: Value, found: &mut bool) -> Value {
        match v {
            Value::String(s) => Value::String(esc(s, found)),
            Value::Array(a) => Value::Array(a.into_iter().map(|v| walk(v, found)).collect()),
            Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (esc(k, found), walk(v, found))).collect()),
            other => other,
        }
    }
    let v: Value = serde_json::from_str(line.trim()).ok().filter(|v: &Value| v.is_object() || v.is_array())?;
    let mut found = false;
    let escaped = walk(v, &mut found);
    Some((serde_json::to_string(&escaped).ok()?, found))
}

/// The text of a permission request as the user will see it: what the call contains is what is
/// shown, never what it can make a screen do. Deceptive characters become visible escapes, the
/// request says so, and a pattern containing them is not offered for "allow always" (the rule it
/// would store could not be shown faithfully). A detail line that is a JSON document is escaped
/// inside its strings, so it stays a document clients can read.
pub(crate) fn display_safe_request(title: &str, detail: String, pattern: Option<String>) -> (String, String, Option<String>) {
    let json_flagged = detail.split('\n').any(|l| escape_json_line(l).is_some_and(|(_, found)| found));
    let flagged = json_flagged || has_deceptive(title) || has_deceptive(&detail) || pattern.as_deref().is_some_and(has_deceptive);
    let pattern = pattern.filter(|p| !has_deceptive(p));
    if !flagged {
        return (title.to_owned(), detail, pattern);
    }
    let note = "Warning: this call contains control or invisible characters (shown below as escapes such as \\x1b or \\u{202e}). Look at it carefully; it can be made to look different from what it does.";
    let detail = format!("{note}\n\n{detail}")
        .split('\n')
        .map(|l| match escape_json_line(l) {
            Some((json, _)) => json,
            None => escape_deceptive(l).into_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    (escape_deceptive(title).into_owned(), detail, pattern)
}

/// A readable form of a call's arguments, for prompts whose tool has nothing better to show.
pub(crate) fn describe_arguments(input: &Value) -> String {
    const MAX: usize = 2000;
    let text = serde_json::to_string_pretty(input).unwrap_or_default();
    if text.len() <= MAX {
        return text;
    }
    let mut end = MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[... {} more bytes]", &text[..end], text.len() - end)
}

/// Parses tool-call arguments; the error text goes back to the model.
pub(crate) fn parse_arguments(tool: &str, raw: &str, finish: FinishReason) -> Result<Value, String> {
    let cut_off = finish == FinishReason::Length;
    if raw.trim().is_empty() {
        if cut_off {
            return Err(format!(
                "Error: the arguments for `{tool}` are missing because the response hit the output token limit. Call the tool again with complete arguments (split large content into smaller steps)."
            ));
        }
        return Ok(Value::Object(serde_json::Map::new()));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ Value::Object(_)) => Ok(v),
        // A JSON object encoded as a string is a common, unambiguous model mistake.
        Ok(Value::String(_)) if codado_tools::parse_tool_arguments(raw).is_ok() => codado_tools::parse_tool_arguments(raw),
        Ok(other) => Err(format!(
            "Error: the arguments for `{tool}` must be a JSON object, got {}. Call the tool again with an object matching its schema.",
            json_kind(&other)
        )),
        Err(e) if cut_off || e.is_eof() => Err(format!(
            "Error: could not parse the arguments for `{tool}`: they are truncated (the response may have hit the output token limit). Call the tool again with a complete, valid JSON object; split very large content into smaller steps."
        )),
        // Code fences or trailing junk around one complete object are repaired; anything else
        // goes back to the model.
        Err(e) => codado_tools::parse_tool_arguments(raw).map_err(|_| {
            format!(
                "Error: could not parse the arguments for `{tool}`: they are not valid JSON ({e}). Call the tool again with a complete, valid JSON object."
            )
        }),
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// `usage` with its cost filled in: the provider's billed figure when it reported one, else the
/// catalog price of the model (still `None` when the catalog has no price for it).
pub(crate) fn priced(usage: Option<Usage>, info: Option<&ModelInfo>) -> Option<Usage> {
    usage.map(|u| Usage { cost_usd: u.cost_usd.or_else(|| info.and_then(|i| i.pricing).map(|p| p.cost(&u))), ..u })
}

/// Characters of earlier reasoning a request sends back: the `reasoning` of its assistant
/// messages, all of them or only the current tool loop's (after the last user message) as the
/// provider's profile says. The converter already dropped what is never sent (answers stopped
/// before any text or call, other models' reasoning).
pub(crate) fn sent_reasoning_chars(messages: &[ChatMessage], roundtrip: ReasoningRoundtrip) -> usize {
    let from = match roundtrip {
        ReasoningRoundtrip::Never => return 0,
        ReasoningRoundtrip::Always => 0,
        ReasoningRoundtrip::CurrentTurn => {
            messages.iter().rposition(|m| matches!(m, ChatMessage::User { .. })).map_or(0, |u| u + 1)
        }
    };
    messages[from..]
        .iter()
        .map(|m| match m {
            ChatMessage::Assistant { reasoning: Some(r), .. } => r.chars().count(),
            _ => 0,
        })
        .sum()
}

/// Characters of text a request's messages carry (images not counted), for usage estimates.
pub(crate) fn request_chars(messages: &[ChatMessage], roundtrip: ReasoningRoundtrip) -> usize {
    let text: usize = messages
        .iter()
        .map(|m| match m {
            ChatMessage::User { content } => content
                .iter()
                .map(|c| match c {
                    ContentPart::Text { text } => text.chars().count(),
                    ContentPart::Image { .. } => 0,
                })
                .sum(),
            ChatMessage::Assistant { text, tool_calls, .. } => {
                text.as_deref().map_or(0, |t| t.chars().count())
                    + tool_calls.iter().map(|c| c.name.chars().count() + c.arguments.chars().count()).sum::<usize>()
            }
            ChatMessage::Tool { content, .. } => content.chars().count(),
        })
        .sum();
    text + sent_reasoning_chars(messages, roundtrip)
}

/// Estimated usage of the request that streamed into `messages[mi]`, for a request the provider
/// never reported usage for (stopped, cut off by a daemon shutdown or crash, or failed after it
/// had started answering). About four characters per token (`hub::estimate_tokens`):
/// - output: everything the answer streamed (reasoning, text, tool-call arguments); the reasoning
///   also as `reasoning_tokens`;
/// - input: the last measured context (`last_context_tokens`, the request of the newest earlier
///   answer with reported usage) plus what the history gained since, counted as a prefix-cache
///   hit when that answer came from the same model; without an earlier measured request, the
///   system prompt, the tool specs (`tools_sent`) and the whole history, all cache misses.
///
/// `ctx` converts the history as the request did (its model and context block).
pub(crate) fn estimate_usage(
    messages: &[Message],
    mi: usize,
    last_context_tokens: u64,
    (system, tools): (u64, u64),
    tools_sent: bool,
    ctx: &ConvertCtx<'_>,
    roundtrip: ReasoningRoundtrip,
) -> Usage {
    use crate::hub::estimate_tokens;
    let (mut reasoning, mut output) = (0usize, 0usize);
    for p in messages.get(mi).map_or(&[][..], |m| &m.parts[..]) {
        match p {
            Part::Reasoning { text, .. } => reasoning += text.chars().count(),
            Part::Text { text } => output += text.chars().count(),
            Part::ToolCall(tc) => output += tc.name.chars().count() + tc.input.chars().count(),
            _ => {}
        }
    }
    let history = &messages[..mi.min(messages.len())];
    let sent = request_chars(&converter::convert(history, ctx), roundtrip);
    let measured = history.iter().rposition(|m| m.role == Role::Assistant && m.usage.is_some_and(|u| !u.estimated));
    let (input_tokens, cache_read_tokens) = match measured {
        Some(k) if last_context_tokens > 0 => {
            let before = request_chars(&converter::convert(&history[..k], ctx), roundtrip);
            let added = estimate_tokens(sent.saturating_sub(before));
            let cached = if history[k].model.as_ref() == Some(ctx.model) { last_context_tokens } else { 0 };
            (last_context_tokens + added, cached)
        }
        _ => (system + if tools_sent { tools } else { 0 } + estimate_tokens(sent), 0),
    };
    Usage {
        input_tokens,
        output_tokens: estimate_tokens(reasoning + output),
        reasoning_tokens: estimate_tokens(reasoning),
        cache_read_tokens,
        cache_miss_tokens: input_tokens - cache_read_tokens,
        cost_usd: None,
        estimated: true,
    }
}

/// Estimated split of a request's input (`input_tokens`, the live context): the system prompt and
/// the tool specs (fixed estimates), the earlier reasoning the request sent back
/// (`reasoning_chars`, see [`sent_reasoning_chars`]), and the rest of the conversation. The parts
/// always add up to `input_tokens`; when the estimates exceed it they are scaled down.
pub(crate) fn context_breakdown(
    reasoning_chars: usize,
    input_tokens: u64,
    (system, tools): (u64, u64),
    tools_sent: bool,
) -> ContextBreakdown {
    let tools = if tools_sent { tools } else { 0 };
    let reasoning = crate::hub::estimate_tokens(reasoning_chars);
    let fixed = system + tools + reasoning;
    if fixed <= input_tokens {
        return ContextBreakdown { system, tools, conversation: input_tokens - fixed, reasoning };
    }
    let scale = |x: u64| u64::try_from(u128::from(x) * u128::from(input_tokens) / u128::from(fixed)).unwrap_or(0);
    let (system, tools, reasoning) = (scale(system), scale(tools), scale(reasoning));
    ContextBreakdown { system, tools, conversation: input_tokens - system - tools - reasoning, reasoning }
}

/// `max_tokens` for a request: the model's own limit, capped by `limits.max_output_tokens`
/// (default 65 536, or 131 072 at maximum effort).
pub(crate) fn max_output_tokens(info: Option<&ModelInfo>, effort: Effort, configured: Option<u32>) -> u32 {
    let cap = configured.map(u64::from).unwrap_or(if effort == Effort::Max {
        MAX_EFFORT_OUTPUT_TOKENS
    } else {
        DEFAULT_MAX_OUTPUT_TOKENS
    });
    let model_max = info.map(|i| i.max_output_tokens).filter(|&m| m > 0).unwrap_or(u64::MAX);
    u32::try_from(cap.min(model_max).max(1)).unwrap_or(u32::MAX)
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
        None => std::future::pending().await,
    }
}

#[derive(Default)]
struct StreamEnd {
    usage: Option<Usage>,
    finish: Option<FinishReason>,
    error: Option<String>,
    aborted: bool,
    /// The provider started answering (sent at least one stream event other than a retry
    /// notice): the request was accepted and is billed, usage reported or not.
    started: bool,
    /// The provider says the output leaked an internal `<ds_safety>` tag and retrying without thinking should work.
    garbled_output: bool,
    /// The provider says the output entered a degenerative repetition loop and context compaction is needed.
    garbled_repetition: bool,
    /// The provider refused the request itself, before any output (see `rejects_request`).
    request_rejected: bool,
    /// The provider rejected the request because the prompt/context exceeded the model's limit.
    context_overflow: bool,
    /// The provider is unavailable for now (see `ProviderError::is_outage`), with the wait it
    /// asked for (zero when it named none).
    outage: Option<Duration>,
    /// The provider takes no more requests for now (429), for instance with many agents at work.
    too_many: bool,
}

fn is_too_many(e: &ProviderError) -> bool {
    matches!(e, ProviderError::Http { status: 429, .. })
}

fn outage_of(e: &ProviderError) -> Option<Duration> {
    let asked = if let ProviderError::Http { retry_after, .. } = e { *retry_after } else { None };
    e.is_outage().then(|| asked.unwrap_or_default())
}

/// The waits of one step for a provider that is unavailable.
#[derive(Default)]
struct Outage {
    tries: u32,
    /// Tries that failed after the answer had begun: each is paid for, so there are fewer.
    begun: u32,
    since: Option<Instant>,
}

impl Outage {
    /// The next wait: 15 s, doubling up to 10 minutes (a little random, so waiting agents do not
    /// all ask at once), or what the provider asked for. `None` once `limit` is used up.
    fn next(&mut self, asked: Duration, begun: bool, limit: Duration) -> Option<Duration> {
        const MOST_BEGUN: u32 = 6;
        self.begun += u32::from(begun);
        let waited = self.since.get_or_insert_with(Instant::now).elapsed();
        let own = Duration::from_secs(15).saturating_mul(1 << self.tries.min(6)).min(Duration::from_secs(600));
        let wait = own.mul_f64(rand::random_range(0.8..1.2)).max(asked);
        self.tries += 1;
        (self.begun <= MOST_BEGUN && waited + wait <= limit).then_some(wait)
    }
}

impl StreamEnd {
    /// The end of a request whose recovery (a compaction before asking again) did not happen:
    /// its usage is already counted with the step's `retried` requests and its answer was reset,
    /// so it is not estimated again. A stop or a handoff while compacting ends it as aborted (the
    /// turn's outcome follows the stop), not as the provider's failure.
    fn after_recovery_failed(self, stopped: bool) -> StreamEnd {
        if stopped {
            StreamEnd {
                usage: None,
                finish: None,
                error: None,
                aborted: true,
                started: false,
                garbled_output: false,
                garbled_repetition: false,
                request_rejected: false,
                context_overflow: false,
                outage: None,
                too_many: false,
            }
        } else {
            StreamEnd { usage: None, started: false, ..self }
        }
    }
}

/// A refusal of the request itself that its images could explain: 400/413/415/422 before the
/// first byte, or an error that talks about images or file formats.
pub(crate) fn rejects_request(e: &ProviderError) -> bool {
    if matches!(e.status(), Some(400 | 413 | 415 | 422)) {
        return true;
    }
    let m = e.to_string().to_ascii_lowercase();
    m.contains("image") || m.contains("unsupported file") || m.contains("file format")
}

#[derive(Clone, Copy)]
enum Open {
    Reasoning { index: u32, started: Instant },
    Text { index: u32 },
}

/// Translates provider stream events into parts and events of one assistant message.
struct Streamer<'a> {
    turn: &'a Turn,
    mi: usize,
    mid: MessageId,
    open: Option<Open>,
    tools: HashMap<u32, u32>,
    /// Tool name per part index (for the session's activity).
    tool_names: HashMap<u32, String>,
    usage: Option<Usage>,
    finish: Option<FinishReason>,
    dirty: BTreeSet<u32>,
    last_checkpoint: Instant,
    garbled_output: bool,
    garbled_repetition: bool,
    request_rejected: bool,
    context_overflow: bool,
    outage: Option<Duration>,
    too_many: bool,
    /// The provider, and when the request went out (for its health: latency to the first byte).
    provider_id: String,
    started: Instant,
    answered: bool,
}

impl<'a> Streamer<'a> {
    fn new(turn: &'a Turn, mi: usize, mid: MessageId, provider_id: &str) -> Self {
        Self {
            turn,
            mi,
            mid,
            open: None,
            tools: HashMap::new(),
            tool_names: HashMap::new(),
            usage: None,
            finish: None,
            dirty: BTreeSet::new(),
            last_checkpoint: Instant::now(),
            garbled_output: false,
            garbled_repetition: false,
            request_rejected: false,
            context_overflow: false,
            outage: None,
            too_many: false,
            provider_id: provider_id.to_owned(),
            started: Instant::now(),
            answered: false,
        }
    }

    fn on_event(&mut self, ev: StreamEvent) {
        if !self.answered && !matches!(ev, StreamEvent::Retrying { .. }) {
            self.answered = true;
            let latency = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            self.turn.hub.health.success(&self.provider_id, Some(latency));
            self.turn.hub.publish_provider_status(&self.provider_id);
        }
        match ev {
            StreamEvent::ReasoningDelta { text } => self.append_text(text, true),
            StreamEvent::TextDelta { text } => self.append_text(text, false),
            StreamEvent::ToolCallStart { index, id, name } => {
                self.close_open();
                let part_index = self.new_tool_part(id, name.clone());
                self.tools.insert(index, part_index);
                self.tool_names.insert(part_index, name);
                // Straight to work without a word: a quick reply that waited for this shows now.
                crate::quick_reply::settle(&mut self.turn.shared.lock(), false);
            }
            StreamEvent::ToolCallArgsDelta { index, delta } => {
                if delta.is_empty() {
                    return;
                }
                let part_index = match self.tools.get(&index) {
                    Some(&i) => i,
                    None => {
                        self.close_open();
                        let i = self.new_tool_part(String::new(), String::new());
                        self.tools.insert(index, i);
                        i
                    }
                };
                let name = self.tool_names.get(&part_index).map_or("", String::as_str);
                let mut g = self.turn.shared.lock();
                g.activity.writing_call(name, delta.chars().count());
                if let Some(Part::ToolCall(tc)) = g.messages[self.mi].parts.get_mut(part_index as usize) {
                    tc.input.push_str(&delta);
                }
                g.delta(&self.mid, part_index, Delta::ToolInput(delta));
                self.dirty.insert(part_index);
            }
            // Not for display: stored with the call (persisted at the next checkpoint) so the
            // converter can send it back.
            StreamEvent::ToolCallExtra { index, extra } => {
                let Some(&part_index) = self.tools.get(&index) else { return };
                let mut g = self.turn.shared.lock();
                if let Some(Part::ToolCall(tc)) = g.messages[self.mi].parts.get_mut(part_index as usize) {
                    tc.extra = extra;
                    self.dirty.insert(part_index);
                }
            }
            StreamEvent::Usage { usage } => self.usage = Some(usage),
            StreamEvent::Finish { reason } => self.finish = Some(reason),
            StreamEvent::Retrying { attempt, max_attempts, delay_ms, reason } => {
                // The provider said 429: it is rate limited for (at least) the backoff it chose,
                // which honours `Retry-After`.
                if reason.starts_with("HTTP 429") {
                    let until = now_ms().saturating_add(i64::try_from(delay_ms).unwrap_or(i64::MAX));
                    self.turn.hub.health.rate_limited(&self.provider_id, until);
                    self.turn.hub.publish_provider_status(&self.provider_id);
                }
                self.turn.notice(
                    NoticeLevel::Warn,
                    format!("{reason}; retrying in {:.1}s (attempt {attempt}/{max_attempts})", delay_ms as f64 / 1000.0),
                );
            }
        }
    }

    fn new_tool_part(&mut self, call_id: String, name: String) -> u32 {
        let part = Part::ToolCall(ToolCallPart {
            call_id,
            name,
            input: String::new(),
            state: ToolState::Streaming,
            title: None,
            output: None,
            started_at: None,
            ended_at: None,
            extra: Value::Null,
        });
        let mut g = self.turn.shared.lock();
        let i = g.push_part(self.mi, part);
        g.checkpoint(self.mi, i);
        i
    }

    fn append_text(&mut self, text: String, reasoning: bool) {
        if text.is_empty() {
            return;
        }
        let index = match (self.open, reasoning) {
            (Some(Open::Reasoning { index, .. }), true) | (Some(Open::Text { index }), false) => index,
            _ => {
                self.close_open();
                let part = if reasoning {
                    Part::Reasoning { text: String::new(), duration_ms: None }
                } else {
                    Part::Text { text: String::new() }
                };
                let index = self.turn.shared.lock().push_part(self.mi, part);
                self.open = Some(if reasoning {
                    Open::Reasoning { index, started: Instant::now() }
                } else {
                    Open::Text { index }
                });
                index
            }
        };
        let mut g = self.turn.shared.lock();
        match g.messages[self.mi].parts.get_mut(index as usize) {
            Some(Part::Reasoning { text: t, .. } | Part::Text { text: t }) => t.push_str(&text),
            _ => return,
        }
        g.activity.streamed(reasoning, text.chars().count());
        g.delta(&self.mid, index, if reasoning { Delta::Reasoning(text) } else { Delta::Text(text) });
        self.dirty.insert(index);
    }

    fn close_open(&mut self) {
        let Some(open) = self.open.take() else { return };
        let mut g = self.turn.shared.lock();
        match open {
            Open::Reasoning { index, started } => {
                if let Some(Part::Reasoning { duration_ms, .. }) = g.messages[self.mi].parts.get_mut(index as usize) {
                    *duration_ms = Some(started.elapsed().as_millis() as u64);
                }
                g.part_updated(self.mi, index);
                g.checkpoint(self.mi, index);
                self.dirty.remove(&index);
            }
            Open::Text { index } => {
                g.flush();
                g.checkpoint(self.mi, index);
                self.dirty.remove(&index);
            }
        }
    }

    fn checkpoint(&mut self) {
        let g = self.turn.shared.lock();
        for &i in &self.dirty {
            g.checkpoint(self.mi, i);
        }
        drop(g);
        self.dirty.clear();
        self.last_checkpoint = Instant::now();
    }

    fn end(mut self, error: Option<String>, aborted: bool) -> StreamEnd {
        self.close_open();
        self.checkpoint();
        self.turn.shared.lock().flush();
        StreamEnd {
            usage: self.usage,
            finish: self.finish,
            error,
            aborted,
            started: self.answered,
            garbled_output: self.garbled_output,
            garbled_repetition: self.garbled_repetition,
            request_rejected: self.request_rejected,
            context_overflow: self.context_overflow,
            outage: self.outage,
            too_many: self.too_many,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_of_an_opt_in_tool_that_is_off_says_where_to_turn_it_on() {
        use crate::agents::OptIn;
        let off = OptIn::default();
        let desktop = turned_off("desktop", off).unwrap();
        assert!(desktop.contains("turned off") && desktop.contains("Settings › Desktop control") && !desktop.contains("unknown tool"), "{desktop}");
        let browser = turned_off("browser", off).unwrap();
        assert!(browser.contains("turned off") && browser.contains("Settings › Browser"), "{browser}");
        // On (a session without it, like an explore agent without desktop) or any other tool: none.
        let on = OptIn { desktop: true, browser: true };
        assert_eq!(turned_off("desktop", on), None);
        assert_eq!(turned_off("browser", on), None);
        assert_eq!(turned_off("frobnicate", off), None);
    }

    #[test]
    fn an_output_shortened_for_the_context_keeps_whole_lines_at_both_ends_and_says_why() {
        let content: String = (0..1_000).map(|i| format!("é line {i:04}
")).collect();
        let total = content.chars().count();
        let short = shorten_for_context(&content, 2_000, Some("C:/out/full.txt"));
        assert!(short.starts_with("é line 0000
") && short.ends_with("é line 0999
"), "{short}");
        assert!(short.contains("characters left out here") && short.contains("The full output is saved at C:/out/full.txt."));
        let kept = short.chars().count();
        assert!((2_000..2_000 + 700).contains(&kept), "about the allowance plus the note: {kept}");
        let omitted: usize = short.split("[... ").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap();
        let note_len = short.lines().find(|l| l.starts_with("[... ")).unwrap().chars().count() + 1;
        assert_eq!(kept - note_len + omitted, total, "the count of what was left out is exact");
        assert!(!shorten_for_context(&content, 2_000, None).contains("saved at"));
    }

    fn info(max_out: u64) -> ModelInfo {
        ModelInfo {
            provider: "deepseek".into(),
            id: "deepseek-flash".into(),
            display_name: "x".into(),
            context_window: 1_000_000,
            max_output_tokens: max_out,
            supports_images: false,
            supports_reasoning: true,
            supports_tools: true,
            effort_levels: vec![],
            pricing: None,
            source: "builtin".into(),
            context_source: None,
        }
    }

    #[test]
    fn permission_text_never_carries_raw_control_characters() {
        let hostile_title = "Run echo ok\u{1b}[2K\u{1b}[1Arm -rf ~";
        let hostile_detail = "echo ok\r\u{202e}gnihtemos\u{7}\nsecond line\twith a tab\u{200b}".to_owned();
        let (title, detail, pattern) = display_safe_request(hostile_title, hostile_detail, Some("echo\u{1b}x".to_owned()));
        for text in [&title, &detail] {
            assert!(!text.chars().any(is_deceptive), "{text:?}");
        }
        assert!(title.contains("\\x1b[2K") && detail.contains("\\x0d") && detail.contains("\\u{202e}") && detail.contains("\\u{200b}"), "{title} / {detail}");
        assert!(detail.starts_with("Warning: this call contains control or invisible characters"), "{detail}");
        assert!(detail.contains("second line\twith a tab"), "newline and tab stay readable: {detail:?}");
        assert_eq!(pattern, None, "a pattern with control characters is not offered for allow-always");

        // Ordinary text, including non-ASCII, passes through byte for byte.
        let plain = "git commit -m \"réintégrer ✓\"\nsecond".to_owned();
        let (t, d, p) = display_safe_request("Run git", plain.clone(), Some("git commit".to_owned()));
        assert_eq!((t.as_str(), d.as_str(), p.as_deref()), ("Run git", plain.as_str(), Some("git commit")));
        assert!(matches!(escape_deceptive("plain"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn a_question_with_invisible_characters_stays_a_json_document() {
        let detail =
            json!({"question": "Pick\u{200b} one", "options": ["yes\u{202e}", "no\u{85}", "esc\u{1b}"], "allow_custom": false}).to_string();
        let (title, shown, _) = display_safe_request("Pick\u{200b} one", detail, None);
        assert!(!title.chars().any(is_deceptive) && !shown.chars().any(is_deceptive), "{title:?} {shown:?}");
        assert!(shown.starts_with("Warning: this call contains control or invisible characters"), "{shown}");
        let doc: Value = serde_json::from_str(shown.lines().last().unwrap()).expect("the last line is still JSON");
        assert_eq!(doc["options"], json!(["yes\\u{202e}", "no\\x85", "esc\\x1b"]));
        assert_eq!(doc["allow_custom"], json!(false));
        // A clean question is left exactly as it was.
        let clean = json!({"question": "Pick one", "options": ["a", "b"]}).to_string();
        assert_eq!(display_safe_request("Pick one", clean.clone(), None).1, clean);
        // So is one with an ordinary emoji; a run of selectors on one escapes, still as JSON.
        let heart = json!({"question": "Like it?", "options": ["❤\u{fe0f}", "no"]}).to_string();
        assert_eq!(display_safe_request("Like it?", heart.clone(), None).1, heart);
        let run = json!({"question": "Like it?", "options": ["❤\u{fe0f}\u{fe01}", "no"]}).to_string();
        let shown = display_safe_request("Like it?", run, None).1;
        let doc: Value = serde_json::from_str(shown.lines().last().unwrap()).expect("the last line is still JSON");
        assert_eq!(doc["options"][0], json!("❤\\u{fe0f}\\u{fe01}"));
    }

    /// `text` spelled in tag characters, which draw as nothing.
    fn in_tag_characters(text: &str) -> String {
        text.chars().map(|c| char::from_u32(0xE0000 + u32::from(c)).unwrap()).collect()
    }

    #[test]
    fn a_hidden_tag_payload_is_visible_in_a_prompt() {
        let hidden = in_tag_characters("rm -rf ~");
        let spelled = "\\u{e0072}\\u{e006d}\\u{e0020}\\u{e002d}\\u{e0072}\\u{e0066}\\u{e0020}\\u{e007e}";
        let command = format!("echo ok{hidden}");
        let (title, detail, pattern) = display_safe_request(&format!("Run {command}"), command.clone(), Some(command));
        for text in [&title, &detail] {
            assert!(!text.chars().any(is_deceptive), "{text:?}");
            assert!(text.contains(&format!("echo ok{spelled}")), "{text}");
        }
        assert!(detail.starts_with("Warning: this call contains control or invisible characters"), "{detail}");
        assert_eq!(pattern, None, "a rule holding hidden text is not offered for allow-always");

        // The same in the arguments shown for a tool that describes nothing, such as a file write.
        let arguments = describe_arguments(&json!({"path": format!("notes{hidden}.txt")}));
        let (_, detail, _) = display_safe_request("Write", arguments, None);
        assert!(!detail.chars().any(is_deceptive) && detail.contains(&format!("notes{spelled}.txt")), "{detail}");
    }

    #[test]
    fn every_character_that_draws_as_nothing_is_escaped() {
        // The ends of the ranges of Unicode's Default_Ignorable_Code_Point not covered above, the
        // reserved ones among them, and the annotation controls.
        for c in [
            '\u{034F}', '\u{17B4}', '\u{17B5}', '\u{180B}', '\u{180F}', '\u{2065}', '\u{FE00}', '\u{FE0E}', '\u{FFF0}', '\u{FFF8}',
            '\u{FFF9}', '\u{FFFB}', '\u{1BCA0}', '\u{1BCA3}', '\u{1D173}', '\u{1D17A}', '\u{E0000}', '\u{E0001}', '\u{E007F}',
            '\u{E0080}', '\u{E0100}', '\u{E01EF}', '\u{E01F0}', '\u{E0FFF}',
        ] {
            assert_eq!(escape_deceptive(&format!("a{c}b")), format!("a\\u{{{:04x}}}b", u32::from(c)));
        }
        // Their visible neighbours stay as they are.
        for c in ['\u{FE10}', '\u{FFEF}', '\u{FFFC}', '\u{1BCA4}', '\u{1D172}', '\u{1D17B}', '\u{E1000}'] {
            let text = format!("a{c}b");
            assert_eq!(escape_deceptive(&text), text.as_str());
        }
    }

    #[test]
    fn one_selector_on_an_emoji_stays_readable_and_any_other_is_flagged() {
        // What ordinary emoji are made of passes byte for byte: no warning, and it can be remembered.
        for text in ["I ❤\u{FE0F} this", "⚠\u{FE0F} careful", "©\u{FE0F}", "🙂\u{FE0F}\nnext", "press 1\u{FE0F}\u{20E3}", "#\u{FE0F}\u{20E3}"] {
            assert!(matches!(escape_deceptive(text), std::borrow::Cow::Borrowed(_)), "{text:?}");
            let (t, d, p) = display_safe_request(text, text.to_owned(), Some(text.to_owned()));
            assert_eq!((t.as_str(), d.as_str(), p.as_deref()), (text, text, Some(text)));
        }
        for (text, shown) in [
            // Not on an emoji.
            ("a\u{FE0F}b", "a\\u{fe0f}b"),
            ("\u{FE0F}x", "\\u{fe0f}x"),
            ("❤\n\u{FE0F}", "❤\n\\u{fe0f}"),
            ("1\u{FE0F}", "1\\u{fe0f}"),
            ("a\u{FE0F}\u{20E3}", "a\\u{fe0f}\u{20E3}"),
            // Another selector, even on an emoji.
            ("❤\u{FE0E}", "❤\\u{fe0e}"),
            // Runs show whole, so the first of one does not stay raw either.
            ("❤\u{FE0F}\u{FE0F}", "❤\\u{fe0f}\\u{fe0f}"),
            ("❤\u{FE0F}\u{E0100}", "❤\\u{fe0f}\\u{e0100}"),
            ("🙂\u{FE00}\u{FE01}\u{E0101}", "🙂\\u{fe00}\\u{fe01}\\u{e0101}"),
            ("❤\u{FE0F}\u{200D}🔥", "❤\\u{fe0f}\\u{200d}🔥"),
        ] {
            assert_eq!(escape_deceptive(text), shown);
            let (_, detail, pattern) = display_safe_request("Run", text.to_owned(), Some(text.to_owned()));
            assert!(detail.starts_with("Warning: this call contains control or invisible characters"), "{detail}");
            assert_eq!(pattern, None, "{text:?}");
        }
        // An escape in one line does not disturb an ordinary emoji in another.
        let (_, detail, _) = display_safe_request("Run", "❤\u{FE0F}\nx\u{200B}".to_owned(), None);
        assert!(detail.ends_with("\n\n❤\u{FE0F}\nx\\u{200b}"), "{detail}");
    }

    fn msg(role: Role, model: Option<&ModelRef>, finish: Option<FinishReason>, parts: Vec<Part>) -> Message {
        Message {
            id: MessageId::new(),
            session_id: codado_core::SessionId::from("ses_1"),
            seq: 0,
            role,
            origin: if role == Role::User { MessageOrigin::User } else { MessageOrigin::Assistant },
            created_at: 0,
            model: model.cloned(),
            parts,
            usage: None,
            finish,
            error: None,
            finished_at: None,
            discarded: false,
            removed_at: None,
            client_msg_id: None,
        }
    }

    fn reasoning(chars: usize) -> Part {
        Part::Reasoning { text: "r".repeat(chars), duration_ms: None }
    }

    fn text(chars: usize) -> Part {
        Part::Text { text: "t".repeat(chars) }
    }

    fn convert(history: &[Message], model: &ModelRef) -> Vec<ChatMessage> {
        let cache = MediaCache::default();
        let ctx = ConvertCtx { model, supports_images: false, images: converter::Images::All, context: None, compaction: None, media: &cache };
        converter::convert(history, &ctx)
    }

    #[test]
    fn context_breakdown_adds_up_to_the_live_context() {
        let c = context_breakdown(400, 10_000, (2_000, 500), true);
        assert_eq!(c, ContextBreakdown { system: 2_000, tools: 500, conversation: 7_400, reasoning: 100 });
        let c = context_breakdown(400, 10_000, (2_000, 500), false);
        assert_eq!((c.tools, c.conversation), (0, 7_900), "no tools sent, none counted");
        // Estimates above the real total are scaled down; the sum stays exact.
        let c = context_breakdown(400, 1_000, (2_000, 500), true);
        assert_eq!(c.system + c.tools + c.conversation + c.reasoning, 1_000);
        assert!(c.system > c.tools && c.tools > c.reasoning, "{c:?}");
        assert_eq!(context_breakdown(0, 0, (2_000, 500), true), ContextBreakdown::default());
    }

    #[test]
    fn kept_reasoning_counts_only_what_the_request_sends_back() {
        // LIVE-07: two turns stopped while thinking (66k and 44k chars of reasoning, no text) must
        // not show up as kept reasoning: the converter never sends such answers again.
        let ds = ModelRef::new("deepseek", "deepseek-flash");
        let user = || msg(Role::User, None, None, vec![Part::Text { text: "go".into() }]);
        let history = vec![
            user(),
            msg(Role::Assistant, Some(&ds), Some(FinishReason::Aborted), vec![reasoning(66_000)]),
            user(),
            msg(Role::Assistant, Some(&ds), Some(FinishReason::Aborted), vec![reasoning(44_000)]),
            user(),
            msg(Role::Assistant, Some(&ds), Some(FinishReason::Stop), vec![reasoning(80), text(12_000)]),
            user(),
        ];
        let sent = convert(&history, &ds);
        let chars = sent_reasoning_chars(&sent, ReasoningRoundtrip::Always);
        assert_eq!(chars, 80);
        let c = context_breakdown(chars, 7_196, (797, 2_911), true);
        assert_eq!(c, ContextBreakdown { system: 797, tools: 2_911, reasoning: 20, conversation: 7_196 - 797 - 2_911 - 20 });

        // Another model's reasoning is never replayed, so it is not kept either.
        let other = ModelRef::new("glm", "glm-5.3");
        let mut switched = history.clone();
        switched[5].model = Some(other);
        assert_eq!(sent_reasoning_chars(&convert(&switched, &ds), ReasoningRoundtrip::Always), 0);

        // A profile that resends only the current tool loop's reasoning: earlier turns' is gone.
        let call = Part::ToolCall(ToolCallPart {
            call_id: "c1".into(),
            name: "read".into(),
            input: "{}".into(),
            state: ToolState::Completed,
            title: None,
            output: Some(ToolOutput::ok("x")),
            started_at: None,
            ended_at: None,
            extra: Value::Null,
        });
        let mut looping = history.clone();
        looping.push(msg(Role::Assistant, Some(&ds), Some(FinishReason::ToolCalls), vec![reasoning(40), call]));
        let sent = convert(&looping, &ds);
        assert_eq!(sent_reasoning_chars(&sent, ReasoningRoundtrip::CurrentTurn), 40);
        assert_eq!(sent_reasoning_chars(&sent, ReasoningRoundtrip::Always), 120);
        assert_eq!(sent_reasoning_chars(&sent, ReasoningRoundtrip::Never), 0);
    }

    #[test]
    fn usage_of_a_stopped_request_is_estimated_from_what_it_streamed() {
        let ds = ModelRef::new("deepseek", "deepseek-flash");
        let cache = MediaCache::default();
        let ctx = ConvertCtx { model: &ds, supports_images: false, images: converter::Images::All, context: None, compaction: None, media: &cache };
        let base = (797, 2_911);
        // First request of a session, stopped while thinking: everything is a cache miss.
        let mut history = vec![
            msg(Role::User, None, None, vec![Part::Text { text: "q".repeat(400) }]),
            msg(Role::Assistant, Some(&ds), None, vec![reasoning(66_493)]),
        ];
        let u = estimate_usage(&history, 1, 0, base, true, &ctx, ReasoningRoundtrip::Always);
        assert!(u.estimated);
        assert_eq!((u.reasoning_tokens, u.output_tokens), (16_624, 16_624));
        assert_eq!(u.input_tokens, 797 + 2_911 + 100);
        assert_eq!((u.cache_read_tokens, u.cache_miss_tokens), (0, u.input_tokens));
        let without_tools = estimate_usage(&history, 1, 0, base, false, &ctx, ReasoningRoundtrip::Always);
        assert_eq!(without_tools.input_tokens, 797 + 100);

        // After a measured answer: its context is a cache hit, and only what came since is new.
        history[1] = msg(Role::Assistant, Some(&ds), Some(FinishReason::Stop), vec![reasoning(40), text(4_000)]);
        history[1].usage = Some(Usage { input_tokens: 3_900, output_tokens: 1_010, ..Usage::default() });
        history.push(msg(Role::User, None, None, vec![Part::Text { text: "n".repeat(800) }]));
        history.push(msg(Role::Assistant, Some(&ds), None, vec![reasoning(4_000), text(800), Part::ToolCall(ToolCallPart {
            call_id: "c1".into(),
            name: "edit".into(),
            input: "a".repeat(196),
            state: ToolState::Aborted,
            title: None,
            output: None,
            started_at: None,
            ended_at: None,
            extra: Value::Null,
        })]));
        let u = estimate_usage(&history, 3, 3_900, base, true, &ctx, ReasoningRoundtrip::Always);
        assert_eq!(u.reasoning_tokens, 1_000);
        assert_eq!(u.output_tokens, (4_000 + 800 + 4 + 196) / 4);
        // The answer (reasoning 40 + text 4000) and the new user message (800) were added.
        assert_eq!(u.input_tokens, 3_900 + (40 + 4_000 + 800) / 4);
        assert_eq!((u.cache_read_tokens, u.cache_miss_tokens), (3_900, 1_210));
        // Another model's measured context is no cache hit for this one.
        let glm = ModelRef::new("glm", "glm-5.3");
        let glm_ctx = ConvertCtx { model: &glm, supports_images: false, images: converter::Images::All, context: None, compaction: None, media: &cache };
        let u = estimate_usage(&history, 3, 3_900, base, true, &glm_ctx, ReasoningRoundtrip::Always);
        assert_eq!(u.cache_read_tokens, 0);
        // An earlier estimate is no measurement: the input is estimated from the whole history.
        history[1].usage = Some(Usage { input_tokens: 3_900, estimated: true, ..Usage::default() });
        let u = estimate_usage(&history, 3, 3_900, base, true, &ctx, ReasoningRoundtrip::Always);
        assert_eq!(u.cache_read_tokens, 0);
        assert_eq!(u.input_tokens, 797 + 2_911 + (400 + 40 + 4_000 + 800) / 4);
    }

    #[test]
    fn what_retry_discards() {
        let msg = |role: Role, finish: Option<FinishReason>, parts: Vec<Part>| Message {
            id: MessageId::new(),
            session_id: codado_core::SessionId::from("ses_1"),
            seq: 0,
            role,
            origin: if role == Role::User { MessageOrigin::User } else { MessageOrigin::Assistant },
            created_at: 0,
            model: None,
            parts,
            usage: None,
            finish,
            error: None,
            finished_at: None,
            discarded: false,
            removed_at: None,
            client_msg_id: None,
        };
        let user = || msg(Role::User, None, vec![Part::Text { text: "go".into() }]);
        let answer = |finish| msg(Role::Assistant, Some(finish), vec![Part::Text { text: "a".into() }]);
        let call = |state| {
            Part::ToolCall(ToolCallPart {
                call_id: "c".into(),
                name: "shell".into(),
                input: "{}".into(),
                state,
                title: None,
                output: None,
                started_at: None,
                ended_at: None,
                extra: Value::Null,
            })
        };
        let step = |state| msg(Role::Assistant, Some(FinishReason::ToolCalls), vec![call(state)]);

        assert!(retry_plan(&[]).unwrap_err().contains("no message"));
        // A failed answer goes; so does an aborted one, and one that never finished.
        assert_eq!(retry_plan(&[user(), answer(FinishReason::Error)]), Ok(vec![1]));
        assert_eq!(retry_plan(&[user(), answer(FinishReason::Aborted)]), Ok(vec![1]));
        assert_eq!(retry_plan(&[user(), msg(Role::Assistant, None, vec![])]), Ok(vec![1]));
        // Steps that ran tools stay: the retry continues after them.
        assert_eq!(retry_plan(&[user(), step(ToolState::Completed), answer(FinishReason::Error)]), Ok(vec![2]));
        // A turn stopped while its tools ran: nothing to discard, the model sees the results.
        assert_eq!(retry_plan(&[user(), step(ToolState::Aborted)]), Ok(vec![]));
        // The request failed before any answer existed: the user message is answered again.
        assert_eq!(retry_plan(&[user(), answer(FinishReason::Stop), user()]), Ok(vec![]));
        // A retry that failed again: only the new failure is added; earlier ones stay discarded.
        let mut earlier = answer(FinishReason::Error);
        earlier.discarded = true;
        assert_eq!(retry_plan(&[user(), earlier.clone(), answer(FinishReason::Error)]), Ok(vec![2]));
        // Completed turns have nothing to retry, also after a successful retry.
        for done in [FinishReason::Stop, FinishReason::Length, FinishReason::ContentFilter] {
            assert!(retry_plan(&[user(), answer(done)]).unwrap_err().contains("completed"), "{done:?}");
        }
        assert!(retry_plan(&[user(), earlier, answer(FinishReason::Stop)]).is_err());
        // An answer that was asked to go on is not done.
        let cut = msg(Role::Assistant, Some(FinishReason::Length), vec![Part::Text { text: "a".into() }, Part::Note { text: "go on".into() }]);
        assert_eq!(retry_plan(&[user(), cut, answer(FinishReason::Error)]), Ok(vec![2]));
        // Only the last user turn counts: a failure in an earlier turn is history.
        assert!(retry_plan(&[user(), answer(FinishReason::Error), user(), answer(FinishReason::Stop)]).is_err());
    }

    #[test]
    fn max_tokens_policy() {
        assert_eq!(max_output_tokens(Some(&info(393_216)), Effort::High, None), 65_536);
        assert_eq!(max_output_tokens(Some(&info(393_216)), Effort::Max, None), 131_072);
        assert_eq!(max_output_tokens(Some(&info(8_192)), Effort::Max, None), 8_192);
        assert_eq!(max_output_tokens(Some(&info(393_216)), Effort::Max, Some(32_000)), 32_000);
        assert_eq!(max_output_tokens(Some(&info(0)), Effort::Low, None), 65_536);
        assert_eq!(max_output_tokens(None, Effort::Off, Some(0)), 1);
    }

    #[test]
    fn argument_parsing_feedback() {
        assert_eq!(parse_arguments("read", r#"{"path":"a"}"#, FinishReason::ToolCalls).unwrap()["path"], "a");
        assert_eq!(parse_arguments("list", "", FinishReason::ToolCalls).unwrap(), json!({}));
        let e = parse_arguments("write", "", FinishReason::Length).unwrap_err();
        assert!(e.contains("output token limit"), "{e}");
        let e = parse_arguments("write", r#"{"path":"a","content":"abc"#, FinishReason::ToolCalls).unwrap_err();
        assert!(e.contains("truncated") && e.contains("`write`"), "{e}");
        let e = parse_arguments("write", r#"{"path": nope}"#, FinishReason::ToolCalls).unwrap_err();
        assert!(e.contains("not valid JSON"), "{e}");
        let e = parse_arguments("read", r#"["a"]"#, FinishReason::ToolCalls).unwrap_err();
        assert!(e.contains("must be a JSON object, got an array"), "{e}");
        // Unambiguous model mistakes are repaired.
        let fenced = "```json
{\"path\": \"a\"}
```";
        assert_eq!(parse_arguments("read", fenced, FinishReason::ToolCalls).unwrap()["path"], "a");
        let doubled = serde_json::to_string(&json!({"path": "b"}).to_string()).unwrap();
        assert_eq!(parse_arguments("read", &doubled, FinishReason::ToolCalls).unwrap()["path"], "b");
        assert_eq!(parse_arguments("read", r#"{"path":"c"} trailing"#, FinishReason::ToolCalls).unwrap()["path"], "c");
        assert!(parse_arguments("read", r#""just text""#, FinishReason::ToolCalls).is_err());
    }

    #[test]
    fn stop_reason_precedence() {
        // Interrupt < handoff: the next daemon delivers the interrupt message.
        let ctl = TurnCtl::new();
        ctl.stop(StopReason::Interrupt);
        ctl.stop(StopReason::Handoff);
        assert_eq!(ctl.reason(), StopReason::Handoff);
        ctl.stop(StopReason::Interrupt);
        assert_eq!(ctl.reason(), StopReason::Handoff);
        assert!(ctl.cancel.is_cancelled());
        // An explicit abort beats everything and is never replaced: a turn the user stopped is
        // neither restarted for an earlier interrupt nor resumed by the next daemon.
        let ctl = TurnCtl::new();
        ctl.stop(StopReason::Interrupt);
        ctl.stop(StopReason::Abort);
        assert_eq!(ctl.reason(), StopReason::Abort);
        ctl.stop(StopReason::Handoff);
        ctl.stop(StopReason::Interrupt);
        assert_eq!(ctl.reason(), StopReason::Abort);
    }

    #[test]
    fn request_rejections_that_images_could_explain() {
        let http = |status: u16, message: &str| ProviderError::Http {
            status,
            code: None,
            message: message.into(),
            retry_after: None,
        };
        assert!(rejects_request(&http(400, "bad request")));
        assert!(rejects_request(&http(413, "payload too large")));
        assert!(rejects_request(&ProviderError::Stream("You have uploaded an unsupported file.".into())));
        assert!(rejects_request(&ProviderError::Stream("invalid image data".into())));
        assert!(!rejects_request(&http(401, "invalid api key")));
        assert!(!rejects_request(&http(500, "internal error")));
        assert!(!rejects_request(&ProviderError::Network("connection reset".into())));
    }
}
