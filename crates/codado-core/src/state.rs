//! Client-side session state rebuilt from a snapshot plus the event stream. Shared by the TUI,
//! headless clients, future orchestrator modules and tests so they all agree on event semantics.

use crate::ids::*;
use crate::model::*;
use crate::protocol::{Delta, Event, SessionSnapshot};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub struct SessionView {
    pub session: Session,
    pub messages: Vec<Message>,
    pub pending_permissions: Vec<PermissionRequest>,
    index: HashMap<MessageId, usize>,
}

/// What an applied event changed, so renderers can invalidate precisely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Nothing,
    Session,
    /// Index into `messages`, and the part index when one part changed.
    Message { message: usize, part: Option<u32> },
    Permissions,
}

impl SessionView {
    pub fn new(session: Session) -> Self {
        Self { session, messages: Vec::new(), pending_permissions: Vec::new(), index: HashMap::new() }
    }

    pub fn from_snapshot(s: SessionSnapshot) -> Self {
        let index = s.messages.iter().enumerate().map(|(i, m)| (m.id.clone(), i)).collect();
        Self { session: s.session, messages: s.messages, pending_permissions: s.pending_permissions, index }
    }

    pub fn message_index(&self, id: &MessageId) -> Option<usize> {
        self.index.get(id).copied()
    }

    pub fn apply(&mut self, ev: &Event) -> Applied {
        if ev.session_id() != Some(&self.session.id) {
            return Applied::Nothing;
        }
        match ev {
            Event::SessionUpserted { session } => {
                self.session = session.clone();
                Applied::Session
            }
            Event::SessionStatus { status, .. } => {
                self.session.status = *status;
                Applied::Session
            }
            Event::UsageUpdated { totals, .. } => {
                self.session.usage = *totals;
                Applied::Session
            }
            Event::MessageStarted { message, .. } => {
                let i = match self.index.get(&message.id) {
                    Some(&i) => {
                        self.messages[i] = message.clone();
                        i
                    }
                    None => {
                        self.messages.push(message.clone());
                        let i = self.messages.len() - 1;
                        self.index.insert(message.id.clone(), i);
                        i
                    }
                };
                Applied::Message { message: i, part: None }
            }
            Event::PartStarted { message_id, index, part, .. }
            | Event::PartUpdated { message_id, index, part, .. } => {
                let Some(&mi) = self.index.get(message_id) else { return Applied::Nothing };
                let parts = &mut self.messages[mi].parts;
                let idx = *index as usize;
                while parts.len() < idx {
                    parts.push(Part::Unknown);
                }
                if idx == parts.len() {
                    parts.push(part.clone());
                } else {
                    parts[idx] = part.clone();
                }
                Applied::Message { message: mi, part: Some(*index) }
            }
            Event::PartDelta { message_id, index, delta, .. } => {
                let Some(&mi) = self.index.get(message_id) else { return Applied::Nothing };
                let Some(part) = self.messages[mi].parts.get_mut(*index as usize) else {
                    return Applied::Nothing;
                };
                if apply_delta(part, delta) {
                    Applied::Message { message: mi, part: Some(*index) }
                } else {
                    Applied::Nothing
                }
            }
            Event::MessageFinished { message_id, usage, finish, error, finished_at, .. } => {
                let Some(&mi) = self.index.get(message_id) else { return Applied::Nothing };
                let m = &mut self.messages[mi];
                if usage.is_some() {
                    m.usage = *usage;
                }
                m.finish = *finish;
                m.error = error.clone();
                if finished_at.is_some() {
                    m.finished_at = *finished_at;
                }
                Applied::Message { message: mi, part: None }
            }
            Event::MessagesDiscarded { message_ids, removed_at, .. } => {
                let changed: Vec<usize> = message_ids.iter().filter_map(|id| self.index.get(id).copied()).collect();
                for &mi in &changed {
                    self.messages[mi].discarded = true;
                    self.messages[mi].removed_at = *removed_at;
                }
                // The earliest one: everything from there may show differently.
                match changed.into_iter().min() {
                    Some(mi) => Applied::Message { message: mi, part: None },
                    None => Applied::Nothing,
                }
            }
            Event::MessagesRestored { message_ids, .. } => {
                let changed: Vec<usize> = message_ids.iter().filter_map(|id| self.index.get(id).copied()).collect();
                for &mi in &changed {
                    self.messages[mi].discarded = false;
                    self.messages[mi].removed_at = None;
                }
                match changed.into_iter().min() {
                    Some(mi) => Applied::Message { message: mi, part: None },
                    None => Applied::Nothing,
                }
            }
            Event::MessagesErased { message_ids, .. } => {
                let changed: Vec<usize> = message_ids.iter().filter_map(|id| self.index.get(id).copied()).collect();
                for &mi in &changed {
                    self.messages[mi].parts.clear();
                }
                match changed.into_iter().min() {
                    Some(mi) => Applied::Message { message: mi, part: None },
                    None => Applied::Nothing,
                }
            }
            Event::PermissionRequested { request, .. } => {
                self.pending_permissions.retain(|r| r.id != request.id);
                self.pending_permissions.push(request.clone());
                Applied::Permissions
            }
            Event::PermissionResolved { request_id, .. } => {
                self.pending_permissions.retain(|r| &r.id != request_id);
                Applied::Permissions
            }
            // The watch lives in the session's meta; the event carries its newest state.
            Event::WatchStatus { watch, .. } => {
                crate::protocol::WatchStatus::store_in(&mut self.session.meta, watch.as_ref());
                Applied::Session
            }
            // Live activity, jobs, provider health and configuration are not session state.
            Event::SessionDeleted { .. }
            | Event::Notice { .. }
            | Event::ModelsUpdated { .. }
            | Event::SessionActivity { .. }
            | Event::ProviderStatus { .. }
            | Event::JobStarted { .. }
            | Event::JobExited { .. }
            | Event::ConfigUpdated { .. }
            | Event::BrowserFrame { .. }
            | Event::BrowserViewState { .. }
            | Event::TerminalOutput { .. }
            | Event::TerminalState { .. }
            // A notification: the call's own output carries the report.
            | Event::SafetyHit { .. }
            | Event::McpStatus { .. }
            | Event::AgentLink { .. }
            | Event::Unknown => Applied::Nothing,
        }
    }
}

/// Appends a streamed delta to the matching part. Returns false when kinds do not match.
pub fn apply_delta(part: &mut Part, delta: &Delta) -> bool {
    match (part, delta) {
        (Part::Text { text }, Delta::Text(d)) | (Part::Reasoning { text, .. }, Delta::Reasoning(d)) => {
            text.push_str(d);
            true
        }
        (Part::ToolCall(tc), Delta::ToolInput(d)) => {
            tc.input.push_str(d);
            true
        }
        (Part::ToolCall(tc), Delta::ToolOutput(d)) => {
            tc.output.get_or_insert_with(ToolOutput::default).content.push_str(d);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::now_ms;

    fn session() -> Session {
        Session {
            id: SessionId::from("ses_t"),
            title: "t".into(),
            cwd: ".".into(),
            model: ModelRef::new("deepseek", "deepseek-flash"),
            effort: Effort::High,
            permission_mode: PermissionMode::AskWrites,
            status: SessionStatus::Idle,
            created_at: now_ms(),
            updated_at: now_ms(),
            parent_id: None,
            group_id: None,
            tags: vec![],
            meta: serde_json::Value::Null,
            usage: UsageTotals::default(),
            message_count: 0,
            queued: vec![],
            todos: vec![],
            last_user_at: None,
            archived_at: None,
        }
    }

    #[test]
    fn stream_builds_message() {
        let mut v = SessionView::new(session());
        let sid = v.session.id.clone();
        let mid = MessageId::from("msg_1");
        let msg = Message {
            id: mid.clone(),
            session_id: sid.clone(),
            seq: 0,
            role: Role::Assistant,
            origin: MessageOrigin::Assistant,
            created_at: 0,
            model: None,
            parts: vec![],
            usage: None,
            finish: None,
            error: None,
            finished_at: None,
            discarded: false,
            removed_at: None,
            client_msg_id: None,
        };
        v.apply(&Event::MessageStarted { session_id: sid.clone(), message: msg });
        v.apply(&Event::PartStarted {
            session_id: sid.clone(),
            message_id: mid.clone(),
            index: 0,
            part: Part::Reasoning { text: String::new(), duration_ms: None },
        });
        for t in ["We", " need", " primes"] {
            v.apply(&Event::PartDelta {
                session_id: sid.clone(),
                message_id: mid.clone(),
                index: 0,
                delta: Delta::Reasoning(t.into()),
            });
        }
        assert_eq!(v.messages[0].parts[0], Part::Reasoning { text: "We need primes".into(), duration_ms: None });
        let other = Event::SessionStatus { session_id: SessionId::from("ses_other"), status: SessionStatus::Running };
        assert_eq!(v.apply(&other), Applied::Nothing);

        // message_finished carries the end time; an older daemon's (None) keeps what is known.
        let finished = |finished_at| Event::MessageFinished {
            session_id: sid.clone(),
            message_id: mid.clone(),
            usage: None,
            finish: Some(FinishReason::Error),
            error: Some("boom".into()),
            finished_at,
        };
        v.apply(&finished(Some(42)));
        assert_eq!((v.messages[0].finished_at, v.messages[0].finish), (Some(42), Some(FinishReason::Error)));
        v.apply(&finished(None));
        assert_eq!(v.messages[0].finished_at, Some(42));

        // messages_discarded flags the known messages and ignores unknown ids.
        let discarded = Event::MessagesDiscarded { session_id: sid.clone(), removed_at: None, message_ids: vec![MessageId::from("msg_gone"), mid.clone()] };
        assert_eq!(v.apply(&discarded), Applied::Message { message: 0, part: None });
        assert!(v.messages[0].discarded);
        let unknown = Event::MessagesDiscarded { session_id: sid, removed_at: None, message_ids: vec![MessageId::from("msg_gone")] };
        assert_eq!(v.apply(&unknown), Applied::Nothing);
    }

    #[test]
    fn watch_status_lands_in_the_session_meta() {
        use crate::protocol::{WatchState, WatchStatus};
        let mut v = SessionView::new(session());
        let sid = v.session.id.clone();
        v.session.meta = serde_json::json!({ "permission_rules": [] });
        let w = WatchStatus { id: "wg_1".into(), objective: "Ship it".into(), state: WatchState::Nudged, nudges_used: 1, ..WatchStatus::default() };
        assert_eq!(v.apply(&Event::WatchStatus { session_id: sid.clone(), watch: Some(w.clone()), notify: false }), Applied::Session);
        assert_eq!(WatchStatus::from_meta(&v.session.meta), Some(w));
        assert!(v.session.meta.get("permission_rules").is_some(), "other keys stay");
        v.apply(&Event::WatchStatus { session_id: sid, watch: None, notify: false });
        assert_eq!(WatchStatus::from_meta(&v.session.meta), None);
        assert_eq!(v.session.meta, serde_json::json!({ "permission_rules": [] }));
    }
}
