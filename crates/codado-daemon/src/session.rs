//! In-memory state of one live session, shared by its actor and its running turn.
//!
//! Every event of a session is emitted while holding that session's state lock, which makes the
//! per-session event order strict and lets snapshots record exactly which events they include.

use crate::activity::Activity;
use crate::events::{Coalescer, EventBus};
use crate::permissions::{self, PermissionRule};
use codado_core::protocol::{
    AGENT_META_KEY, COMPACTION_META_KEY, CompactionState, FORK_META_KEY, PROMPT_HELPER_META_KEY, ContextBreakdown, Delta, Event, SendResult, SessionSnapshot,
};
use codado_core::{
    Message, MessageId, Part, PermissionDecision, PermissionRequest, RequestId, Role, Session, SessionId, SessionStatus, Usage,
};
use codado_store::Store;
use serde_json::Value;
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, oneshot};

/// Default title until the first message names the session.
pub(crate) const DEFAULT_TITLE: &str = "New session";
const TITLE_MAX_CHARS: usize = 60;

/// Keys of `Session.meta` owned by the daemon (kept when modules replace the meta).
pub(crate) const META_CONTEXT: &str = "context";
pub(crate) const META_RULES: &str = "permission_rules";
/// How many turns agents' reports started in this session since its last user message
/// (`{"used": n}`, see `limits.agent_wakes`): stored, so a restart does not reset the budget.
pub(crate) const META_AGENT_WAKES: &str = "agent_wakes";

pub(crate) type PermissionAnswer = (PermissionDecision, Option<String>);

pub(crate) struct PendingPermission {
    pub request: PermissionRequest,
    pub reply: Option<oneshot::Sender<PermissionAnswer>>,
    /// The call as it was judged, to judge it again when another prompt adds a rule; `None` for
    /// requests no rule can answer (allow-once only).
    pub judged: Option<permissions::Judged>,
}

pub(crate) struct SessionState {
    pub session: Session,
    pub messages: Vec<Message>,
    pub pending: Vec<PendingPermission>,
    /// What the running turn is doing (`session_activity`).
    pub activity: Activity,
    /// The last context breakdown sent in `usage_updated` (part of the snapshot).
    pub context: Option<ContextBreakdown>,
    /// The compaction checkpoint's text. `Session.meta.compaction` only names the blob holding it
    /// (`checkpoint_blob`), so the text is not broadcast with every `session_upserted`; it is
    /// loaded with the session (see `HubInner::spawn_actor`) and set by `compact_session`.
    pub checkpoint: Option<String>,
    /// A quick reply that waits until it is clear whether the turn's step answers the message
    /// itself (see `quick_reply::settle`).
    pub held_reply: Option<crate::quick_reply::Held>,
    co: Coalescer,
}

impl SessionState {
    /// The session's compaction state with its checkpoint text (from the blob loaded with the
    /// session, or inline in the meta of sessions compacted by an older daemon).
    pub fn compaction(&self) -> Option<CompactionState> {
        let mut c = CompactionState::from_meta(&self.session.meta)?;
        if c.checkpoint.trim().is_empty() {
            c.checkpoint = match &self.checkpoint {
                Some(text) => text.clone(),
                None => MISSING_CHECKPOINT.to_owned(),
            };
        }
        Some(c)
    }
}

pub(crate) struct SessionShared {
    pub id: SessionId,
    pub bus: EventBus,
    pub store: Store,
    /// Signals the actor that `session` changed and must be persisted.
    pub persist: Notify,
    state: Mutex<SessionState>,
}

impl SessionShared {
    /// A session's state with nothing around it, for tests of what reads it.
    #[cfg(test)]
    pub fn test_state(session: Session, messages: Vec<Message>) -> SessionState {
        SessionState {
            session,
            messages,
            pending: Vec::new(),
            activity: Activity::default(),
            context: None,
            checkpoint: None,
            held_reply: None,
            co: Coalescer::new(Duration::from_millis(10)),
        }
    }

    pub fn new(session: Session, messages: Vec<Message>, bus: EventBus, store: Store, flush_every: Duration) -> Self {
        Self {
            id: session.id.clone(),
            bus,
            store,
            persist: Notify::new(),
            state: Mutex::new(SessionState {
                session,
                messages,
                pending: Vec::new(),
                activity: Activity::default(),
                context: None,
                checkpoint: None,
                held_reply: None,
                co: Coalescer::new(flush_every),
            }),
        }
    }

    /// Sends the session's activity if it changed and the last one is a second old.
    pub fn activity_tick(&self) {
        let mut g = self.lock();
        if let Some(ev) = g.st.activity.tick(&self.id, Instant::now()) {
            g.emit(ev);
        }
    }

    pub fn lock(&self) -> Guard<'_> {
        Guard { st: self.state.lock().unwrap_or_else(|e| e.into_inner()), shared: self }
    }

    /// Deadline of the pending coalesced delta, if any.
    pub fn flush_deadline(&self) -> Option<Instant> {
        self.lock().st.co.deadline()
    }

    pub fn flush_due(&self) {
        let mut g = self.lock();
        if let Some(ev) = g.st.co.flush_due(Instant::now()) {
            self.bus.emit(ev);
        }
    }

    /// Snapshot plus the sequence number of the last event it reflects.
    pub fn snapshot(&self) -> (SessionSnapshot, u64) {
        let mut g = self.lock();
        g.flush();
        let seq = self.bus.current_seq();
        let snap = SessionSnapshot {
            session: g.session.clone(),
            messages: g.messages.clone(),
            pending_permissions: g.pending.iter().map(|p| p.request.clone()).collect(),
            context: g.context,
        };
        (snap, seq)
    }

    /// Answers a pending permission request. `AllowAlways` stores a session rule and also
    /// answers other pending requests the rules now allow, judged by the permission layer's own
    /// matcher on each waiting call (never by comparing what the prompts would remember: a
    /// `git log` rule does not answer a waiting `git log --output=...`).
    pub fn resolve_permission(
        &self,
        request_id: &RequestId,
        decision: PermissionDecision,
        note: Option<String>,
        chosen: Option<String>,
    ) -> Result<Vec<RequestId>, ()> {
        let mut g = self.lock();
        let Some(pos) = g.pending.iter().position(|p| &p.request.id == request_id) else { return Err(()) };
        let mut entry = g.pending.remove(pos);
        let mut resolved = vec![entry.request.id.clone()];
        g.emit(Event::PermissionResolved {
            session_id: self.id.clone(),
            request_id: entry.request.id.clone(),
            decision,
        });
        // A wider grant only when the request offered it; anything else remembers the request's own.
        let chosen = chosen.filter(|c| entry.request.always_options.iter().any(|o| &o.pattern == c));
        if decision == PermissionDecision::AllowAlways
            && let Some(pattern) = chosen.or_else(|| entry.request.pattern.clone())
            && permissions::rememberable(&entry.request.tool, &pattern)
        {
            let cwd = std::path::PathBuf::from(&g.session.cwd);
            let rule = permissions::rule_for(&entry.request.tool, &pattern, &cwd);
            g.add_rule(rule);
            let rules = g.rules();
            let mut i = 0;
            while i < g.pending.len() {
                let other = &g.pending[i];
                let covered = other.request.pattern.is_some() && other.judged.as_ref().is_some_and(|j| j.allowed_by(&rules));
                if covered {
                    let mut o = g.pending.remove(i);
                    resolved.push(o.request.id.clone());
                    g.emit(Event::PermissionResolved {
                        session_id: self.id.clone(),
                        request_id: o.request.id.clone(),
                        decision: PermissionDecision::AllowAlways,
                    });
                    if let Some(tx) = o.reply.take() {
                        let _ = tx.send((PermissionDecision::AllowAlways, None));
                    }
                } else {
                    i += 1;
                }
            }
        }
        if g.pending.is_empty() && g.session.status == SessionStatus::AwaitingPermission {
            g.set_status(SessionStatus::Running);
        }
        if let Some(tx) = entry.reply.take() {
            let _ = tx.send((decision, note));
        }
        Ok(resolved)
    }
}

pub(crate) struct Guard<'a> {
    st: MutexGuard<'a, SessionState>,
    shared: &'a SessionShared,
}

impl Deref for Guard<'_> {
    type Target = SessionState;
    fn deref(&self) -> &SessionState {
        &self.st
    }
}

impl DerefMut for Guard<'_> {
    fn deref_mut(&mut self) -> &mut SessionState {
        &mut self.st
    }
}

impl Guard<'_> {
    /// Emits an event after any pending coalesced delta (strict order).
    pub fn emit(&mut self, ev: Event) {
        self.flush();
        self.shared.bus.emit(ev);
    }

    pub fn flush(&mut self) {
        if let Some(d) = self.st.co.flush() {
            self.shared.bus.emit(d);
        }
    }

    pub fn delta(&mut self, message_id: &MessageId, index: u32, delta: Delta) {
        let sid = self.shared.id.clone();
        for ev in self.st.co.push(&sid, message_id, index, delta, Instant::now()) {
            self.shared.bus.emit(ev);
        }
    }

    pub fn end_message(&mut self, message_id: &MessageId) {
        self.flush();
        self.st.co.end_message(message_id);
    }

    /// Flushes and forgets a finished part's delta bookkeeping.
    pub fn end_part(&mut self, mi: usize, index: u32) {
        self.flush();
        let id = self.st.messages[mi].id.clone();
        self.st.co.end_part(&id, index);
    }

    pub fn mark_dirty(&self) {
        self.shared.persist.notify_one();
    }

    pub fn touch(&mut self) {
        self.st.session.updated_at = codado_core::now_ms();
    }

    pub fn set_status(&mut self, status: SessionStatus) {
        if self.st.session.status == status {
            return;
        }
        self.st.session.status = status;
        self.touch();
        let ev = Event::SessionStatus { session_id: self.shared.id.clone(), status };
        self.emit(ev);
        self.mark_dirty();
        // The turn is over: one last activity event says so.
        if !matches!(status, SessionStatus::Running | SessionStatus::AwaitingPermission)
            && let Some(idle) = self.st.activity.end_turn(&self.shared.id)
        {
            self.emit(idle);
        }
    }

    /// Broadcasts the whole session (after title/queue/model/meta changes) and persists it.
    pub fn upserted(&mut self) {
        let ev = Event::SessionUpserted { session: self.st.session.clone() };
        self.emit(ev);
        self.mark_dirty();
    }

    pub fn next_seq(&self) -> u64 {
        self.st.messages.last().map_or(0, |m| m.seq + 1)
    }

    /// Appends a message and announces it: `message_started`, then `session_upserted` with the
    /// new `message_count` (session-level, so clients that are not subscribed see it too).
    pub fn push_message(&mut self, message: Message) -> usize {
        self.st.session.message_count += 1;
        self.touch();
        let ev = Event::MessageStarted { session_id: self.shared.id.clone(), message: message.clone() };
        self.st.messages.push(message);
        self.emit(ev);
        self.upserted();
        self.st.messages.len() - 1
    }

    /// Appends a part to message `mi` and announces it; returns its index.
    pub fn push_part(&mut self, mi: usize, part: Part) -> u32 {
        let m = &mut self.st.messages[mi];
        m.parts.push(part.clone());
        let index = (m.parts.len() - 1) as u32;
        let ev = Event::PartStarted { session_id: self.shared.id.clone(), message_id: m.id.clone(), index, part };
        self.emit(ev);
        index
    }

    /// Announces the current content of a part (state change / finalization).
    pub fn part_updated(&mut self, mi: usize, index: u32) {
        let m = &self.st.messages[mi];
        let Some(part) = m.parts.get(index as usize) else { return };
        let ev = Event::PartUpdated {
            session_id: self.shared.id.clone(),
            message_id: m.id.clone(),
            index,
            part: part.clone(),
        };
        self.emit(ev);
    }

    /// Fire-and-forget store checkpoint of one part.
    pub fn checkpoint(&self, mi: usize, index: u32) {
        let m = &self.st.messages[mi];
        if let Some(part) = m.parts.get(index as usize) {
            self.shared.store.upsert_part_nowait(&m.id, index, part);
        }
    }

    pub fn rules(&self) -> Vec<PermissionRule> {
        permissions::rules_from_meta(&self.st.session.meta)
    }

    pub fn add_rule(&mut self, mut rule: PermissionRule) {
        let mut rules = self.rules();
        if rules.iter().any(|r| r.same_grant(&rule)) {
            return;
        }
        if rule.created_at == 0 {
            rule.created_at = codado_core::now_ms();
        }
        rules.push(rule);
        self.store_rules(&rules);
    }

    /// Forgets the rule with this id (see `PermissionRule::id`); false when there is none.
    pub fn remove_rule(&mut self, rule_id: &str) -> bool {
        let mut rules = self.rules();
        let before = rules.len();
        rules.retain(|r| r.id() != rule_id);
        if rules.len() == before {
            return false;
        }
        self.store_rules(&rules);
        self.touch();
        true
    }

    fn store_rules(&mut self, rules: &[PermissionRule]) {
        let meta = ensure_object(&mut self.st.session.meta);
        meta.insert(META_RULES.to_owned(), serde_json::to_value(rules).unwrap_or(Value::Null));
        self.upserted();
    }

    pub fn context_text(&self) -> Option<String> {
        self.st.session.meta.get(META_CONTEXT)?.get("text")?.as_str().map(str::to_owned)
    }

    pub fn set_title_from_first_message(&mut self, text: &str, fallback: Option<&str>) {
        if self.st.session.title != DEFAULT_TITLE {
            return;
        }
        let title = title_from(text).or_else(|| fallback.map(str::to_owned));
        if let Some(t) = title {
            self.st.session.title = t;
        }
    }
}

pub(crate) fn ensure_object(v: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !v.is_object() {
        *v = Value::Object(serde_json::Map::new());
    }
    match v {
        Value::Object(m) => m,
        _ => unreachable!("just made an object"),
    }
}

/// Replaces module-owned meta while keeping the daemon's reserved keys. The agent keys are the
/// daemon's alone: a client can neither change them nor add them (an agent's tool profile and its
/// reports follow from `agent`, and a worktree agent's write guard, which its own agents and forks
/// inherit, from `worktree_guard`).
pub(crate) fn merge_meta(old: &Value, new: Value) -> Result<Value, String> {
    let mut new = match new {
        Value::Null => Value::Object(serde_json::Map::new()),
        v @ Value::Object(_) => v,
        _ => return Err("meta must be a JSON object or null".to_owned()),
    };
    let map = ensure_object(&mut new);
    for key in [META_CONTEXT, META_RULES, COMPACTION_META_KEY] {
        if let Some(v) = old.get(key) {
            map.insert(key.to_owned(), v.clone());
        }
    }
    for key in [
        AGENT_META_KEY,
        META_AGENT_WAKES,
        crate::situation::META_SITUATION,
        FORK_META_KEY,
        PROMPT_HELPER_META_KEY,
        codado_core::mcp::MCP_META_KEY,
        codado_core::protocol::AGENT_OPTIONS_META_KEY,
        crate::worktree::GUARD_META_KEY,
    ] {
        match old.get(key) {
            Some(v) => map.insert(key.to_owned(), v.clone()),
            None => map.remove(key),
        };
    }
    Ok(new)
}

/// Turns agents' reports started since the last user message (see [`META_AGENT_WAKES`]).
pub(crate) fn agent_wakes_used(meta: &Value) -> u32 {
    meta.get(META_AGENT_WAKES).and_then(|w| w.get("used")).and_then(Value::as_u64).map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

pub(crate) fn set_agent_wakes_used(meta: &mut Value, used: u32) {
    let map = ensure_object(meta);
    if used == 0 {
        map.remove(META_AGENT_WAKES);
    } else {
        map.insert(META_AGENT_WAKES.to_owned(), serde_json::json!({ "used": used }));
    }
}

/// Session title from the first user message: whitespace collapsed, about 60 chars, cut at a
/// word boundary when possible.
pub(crate) fn title_from(text: &str) -> Option<String> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= TITLE_MAX_CHARS {
        return Some(collapsed);
    }
    let cut = collapsed.char_indices().nth(TITLE_MAX_CHARS).map_or(collapsed.len(), |(i, _)| i);
    let head = &collapsed[..cut];
    let head = match head.rfind(' ') {
        Some(sp) if sp >= cut / 2 => &head[..sp],
        _ => head,
    };
    Some(format!("{}…", head.trim_end()))
}

/// Whether queued input should start (or keep) a turn. Daemon notes (see [`is_daemon_note`])
/// only ride along with the next turn; they never start one by themselves.
pub(crate) fn has_pending_input(session: &Session) -> bool {
    session.queued.iter().any(|q| !is_daemon_note(&q.origin))
}

/// Prefix of the origin of an agent's report to its parent (`subagent:<id>`). Clients cannot claim
/// it (see `hub::checked_origin`).
pub(crate) const SUBAGENT_ORIGIN_PREFIX: &str = "subagent:";

/// Messages the daemon queues itself: its own notes (`system`, shown to the model as a reminder)
/// and agents' reports (`subagent:<id>`, shown as data from another agent). Neither starts a turn
/// by itself (a report may wake its parent explicitly, see `actor::Actor::try_wake`), is handed
/// back by an abort, or can be edited by a client.
pub(crate) fn is_daemon_note(origin: &codado_core::MessageOrigin) -> bool {
    match origin {
        codado_core::MessageOrigin::System => true,
        codado_core::MessageOrigin::Other(s) => s.starts_with(SUBAGENT_ORIGIN_PREFIX),
        _ => false,
    }
}

/// What the model sees in place of a checkpoint whose blob could not be loaded.
pub(crate) const MISSING_CHECKPOINT: &str =
    "(The summary of the compacted messages could not be loaded, so their content is not available here. Ask the user or re-read the relevant files if earlier context is needed.)";

/// A message without its parts: what `Store::update_message_header` stores.
pub(crate) fn header(m: &Message) -> Message {
    Message {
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
        client_msg_id: m.client_msg_id.clone(),
    }
}

/// Counts requests made beside a step (a manual compaction's summary) on the session's totals and
/// on one assistant message: `message_id`, or the latest
/// assistant message when it is `None` or gone. Spend summaries computed from the stored messages
/// then match the totals. The live context is the session's own, so `last_context_tokens` stays.
/// Returns the header to store for the message that changed (the caller persists it).
pub(crate) fn add_side_usage(g: &mut Guard<'_>, message_id: Option<&MessageId>, usages: &[Usage]) -> Option<Message> {
    if usages.is_empty() {
        return None;
    }
    let keep = g.session.usage.last_context_tokens;
    for u in usages {
        g.session.usage.add(u, u.cost_usd.unwrap_or(0.0));
    }
    g.session.usage.last_context_tokens = keep;
    let index = message_id
        .and_then(|id| g.messages.iter().rposition(|m| &m.id == id))
        .or_else(|| g.messages.iter().rposition(|m| m.role == Role::Assistant && !m.discarded));
    let changed = index.map(|i| {
        let m = &mut g.messages[i];
        for u in usages {
            m.usage = Some(match m.usage {
                Some(mut sum) => {
                    sum.accumulate(u);
                    sum
                }
                None => *u,
            });
        }
        header(m)
    });
    let (session_id, totals, context) = (g.session.id.clone(), g.session.usage, g.context);
    g.emit(Event::UsageUpdated { session_id, totals, context });
    g.mark_dirty();
    changed
}

/// The answer for a re-send of `client_msg_id` that the session already has: still queued, or a
/// user message of the history (newest first). A message removed from the queue (abort,
/// `remove_queued`) no longer counts.
pub(crate) fn find_client_msg(st: &SessionState, client_msg_id: &str) -> Option<SendResult> {
    let mine = |c: &Option<String>| c.as_deref() == Some(client_msg_id);
    if let Some(q) = st.session.queued.iter().find(|q| mine(&q.client_msg_id)) {
        return Some(SendResult { message_id: q.id.clone(), queued: true, duplicate: true });
    }
    st.messages
        .iter()
        .rev()
        .find(|m| m.role == Role::User && mine(&m.client_msg_id))
        .map(|m| SendResult { message_id: m.id.clone(), queued: false, duplicate: true })
}

/// Sessions in these states had a turn running when the daemon stopped.
pub(crate) fn was_running(status: SessionStatus) -> bool {
    matches!(status, SessionStatus::Running | SessionStatus::AwaitingPermission | SessionStatus::Interrupted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn titles() {
        assert_eq!(title_from("  fix the\n\tbug  ").as_deref(), Some("fix the bug"));
        assert_eq!(title_from("   "), None);
        let long = "word ".repeat(30);
        let t = title_from(&long).unwrap();
        assert!(t.ends_with('…') && t.chars().count() <= 61, "{t}");
        assert!(!t.contains("wor…"), "cut at a word boundary: {t}");
        let cjk = "漢".repeat(100);
        let t = title_from(&cjk).unwrap();
        assert_eq!(t.chars().count(), 61);
    }

    #[test]
    fn meta_merge_keeps_reserved_keys() {
        let old = json!({"context": {"text": "env"}, "permission_rules": [], "objective": "old"});
        let merged = merge_meta(&old, json!({"objective": "new"})).unwrap();
        assert_eq!(merged, json!({"context": {"text": "env"}, "permission_rules": [], "objective": "new"}));
        assert_eq!(merge_meta(&json!(null), Value::Null).unwrap(), json!({}));
        assert!(merge_meta(&old, json!([1])).is_err());
    }

    #[test]
    fn clients_can_neither_change_nor_forge_the_agent_keys() {
        let agent = json!({"kind": "explore", "depth": 1, "reported_seq": 3});
        let old = json!({"agent": agent, "agent_wakes": {"used": 2}});
        let merged = merge_meta(&old, json!({"agent": {"kind": "general"}, "agent_wakes": null, "x": 1})).unwrap();
        assert_eq!(merged, json!({"agent": agent, "agent_wakes": {"used": 2}, "x": 1}));
        // A session that is not an agent cannot be made one.
        let forged = merge_meta(&json!({}), json!({"agent": {"kind": "general", "depth": 0}, "agent_wakes": {"used": 0}})).unwrap();
        assert_eq!(forged, json!({}));
        // A worktree agent's write guard can be neither dropped nor forged.
        let guard = json!([{"path": "C:/w/agent", "repo": "C:/repo"}]);
        let kept = merge_meta(&json!({"worktree_guard": guard}), json!({"x": 1})).unwrap();
        assert_eq!(kept, json!({"worktree_guard": guard, "x": 1}));
        let forged = merge_meta(&json!({}), json!({"worktree_guard": []})).unwrap();
        assert_eq!(forged, json!({}));
        let mut meta = json!({});
        set_agent_wakes_used(&mut meta, 4);
        assert_eq!(agent_wakes_used(&meta), 4);
        set_agent_wakes_used(&mut meta, 0);
        assert_eq!(meta, json!({}));
    }

    #[tokio::test]
    async fn allow_always_answers_only_the_waiting_calls_the_rules_now_allow() {
        use codado_core::PermissionMode;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let cwd = dir.path().join("work");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let session: Session = serde_json::from_value(json!({
            "id": "s", "title": "t", "cwd": cwd.to_string_lossy(), "model": "p/m", "effort": "off",
            "permission_mode": "ask_writes", "status": "awaiting_permission", "created_at": 1, "updated_at": 2, "meta": {}
        }))
        .unwrap();
        let shared = SessionShared::new(session, Vec::new(), EventBus::new(64), store, Duration::from_millis(10));
        let policy = std::sync::Arc::new(codado_tools::ToolPolicy::default());
        // A waiting shell call; `pattern` is what its prompt would remember.
        let wait = |id: &str, command: &str, pattern: &str, workdir: Option<&std::path::Path>| {
            let (tx, rx) = oneshot::channel();
            let request = PermissionRequest {
                id: RequestId::from(id),
                session_id: SessionId::from("s"),
                message_id: MessageId::from("m"),
                call_id: id.to_owned(),
                tool: "shell".to_owned(),
                title: command.to_owned(),
                detail: command.to_owned(),
                pattern: Some(pattern.to_owned()),
                created_at: 1,
                always_options: Vec::new(),
            };
            let judged = permissions::Judged {
                mode: PermissionMode::AskWrites,
                tool: "shell".to_owned(),
                kind: codado_tools::ToolKind::Mutating,
                input: json!({"command": command}),
                pattern: Some(pattern.to_owned()),
                cwd: cwd.clone(),
                targets: Some(workdir.map(|w| vec![w.to_path_buf()]).unwrap_or_default()),
                network: None,
                policy: policy.clone(),
                settings: codado_core::config::PermissionsConfig::default(),
            };
            (PendingPermission { request, reply: Some(tx), judged: Some(judged) }, rx)
        };
        let (approved, _a) = wait("a", "git log -1", "git log", None);
        // An older daemon's prompt for this one would have remembered `git log` too.
        let (output, mut output_rx) = wait("b", "git log -1 --output=.git/config", "git log", None);
        let (plain, mut plain_rx) = wait("c", "git log --oneline", "git log", None);
        let (moved, mut moved_rx) = wait("d", "git log -1", "git log", Some(&elsewhere));
        shared.lock().pending.extend([approved, output, plain, moved]);

        let resolved = shared.resolve_permission(&RequestId::from("a"), PermissionDecision::AllowAlways, None, None).unwrap();
        assert_eq!(resolved, vec![RequestId::from("a"), RequestId::from("c")]);
        assert!(matches!(plain_rx.try_recv(), Ok((PermissionDecision::AllowAlways, None))));
        // The rule does not cover the risky option or the call running outside the folder: they
        // still wait for the user.
        assert!(output_rx.try_recv().is_err() && moved_rx.try_recv().is_err());
        let left: Vec<String> = shared.lock().pending.iter().map(|p| p.request.id.to_string()).collect();
        assert_eq!(left, ["b", "d"]);
    }
}
