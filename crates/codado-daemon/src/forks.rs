//! Forks, rewind and removing messages from the context (docs/FORKS_PLAN.md).
//!
//! A fork is a new session built from the stored rows of its source, so it works on sessions from
//! any older daemon. Removing marks messages `discarded` (the converter, compaction and resume
//! already skip those) and `removed_at`, which groups what one action removed and tells it apart
//! from `retry_turn`'s failed attempts.

use crate::compact::modified_paths;
use crate::converter::{MediaCache, starts_turn};
use crate::hub::{HubError, HubInner, HubResult};
use crate::session::{self, Guard};
use codado_core::protocol::{CompactionState, DiscardScope, Event, ForkMeta, ForkPosition, MessageDraft};
use codado_core::{
    AttachmentMeta, Effort, Message, MessageId, MessageOrigin, ModelRef, Part, QueuedMessage, Role, Session, SessionId,
    SessionStatus, TodoItem, UsageTotals,
};
use serde_json::Value;
use std::ops::Range;

/// The most changed files a fork's meta or a note names.
pub(crate) const MAX_CHANGED_FILES: usize = 50;
/// Prefix of the `client_msg_id` of the note about a removal, followed by its `removed_at`: a
/// restore withdraws the note while it is still queued.
pub(crate) const REMOVAL_NOTE_PREFIX: &str = "removal:";
/// What `discard_messages` and `restore_messages` answer when they would invalidate the summary.
pub(crate) const SUMMARY_RESET_NEEDED: &str =
    "this part of the chat is in the compaction summary; allow a summary reset to change it (the next send summarizes again)";
const FORK_SUFFIX: &str = " (fork)";

pub struct ForkRequest {
    pub message_id: MessageId,
    pub position: ForkPosition,
    pub title: Option<String>,
    pub model: Option<ModelRef>,
    pub effort: Option<Effort>,
}

pub(crate) struct ForkPlan {
    pub session: Session,
    pub messages: Vec<Message>,
    pub draft: Option<MessageDraft>,
    pub changed_files: Vec<String>,
    /// A note for the model's first turn in the fork.
    pub note: Option<String>,
}

/// What a user message said, for a composer. `None` for the daemon's own notes and empty messages.
pub(crate) fn draft_of(m: &Message) -> Option<MessageDraft> {
    if m.role != Role::User || session::is_daemon_note(&m.origin) {
        return None;
    }
    let mut text = String::new();
    let mut attachments: Vec<AttachmentMeta> = Vec::new();
    for part in &m.parts {
        match part {
            Part::Text { text: t } => {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(t);
            }
            Part::Attachment { attachment } => attachments.push(attachment.clone()),
            _ => {}
        }
    }
    (!text.is_empty() || !attachments.is_empty()).then_some(MessageDraft { text, attachments })
}

/// The files `messages` changed (capped), and whether they ran commands, which may have changed
/// others. Discarded messages do not count.
fn work_in(messages: &[Message]) -> (Vec<String>, bool) {
    let mut files = modified_paths(messages);
    files.truncate(MAX_CHANGED_FILES);
    let ran = messages.iter().filter(|m| !m.discarded).any(|m| {
        m.parts.iter().any(|p| matches!(p, Part::ToolCall(tc) if crate::turn::canonical_tool_name(&tc.name) == "shell"))
    });
    (files, ran)
}

fn file_list(files: &[String]) -> String {
    files.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n")
}

fn stale_memory_note(intro: &str, subject: &str, files: &[String], ran_commands: bool) -> Option<String> {
    if files.is_empty() && !ran_commands {
        return None;
    }
    let mut note = intro.to_owned();
    if !files.is_empty() {
        note.push_str(&format!(" {subject} changed these files, and they stay as they are now on disk:\n{}\n", file_list(files)));
    }
    if ran_commands {
        note.push_str(if files.is_empty() {
            " It also ran commands, which may have changed files."
        } else {
            "It also ran commands, which may have changed other files."
        });
    }
    note.push_str(" Read a file again before relying on what you remember of it.");
    Some(note)
}

/// The note for the model after messages were removed from its context.
fn removal_note(files: &[String], ran_commands: bool) -> Option<String> {
    stale_memory_note("The user removed earlier messages from this conversation, so you no longer see them. Their work was not undone.", "That work", files, ran_commands)
}

/// The note for the model's first turn in a fork.
fn fork_note(files: &[String], ran_commands: bool) -> Option<String> {
    stale_memory_note("This conversation was forked from another session at this point. The other session went on working.", "It", files, ran_commands)
}

/// The queued note about a removal, if the removed work calls for one.
pub(crate) fn queued_removal_note(removed: &[Message], removed_at: i64) -> Option<QueuedMessage> {
    let (files, ran) = work_in(removed);
    removal_note_message(removal_note(&files, ran)?, removed_at)
}

/// The queued note about a removal that came with a rewind of the files (docs/CHECKPOINTS_PLAN.md):
/// it names only the changed files the rewind did not cover (`covered` says which it did); the
/// rewind's own note names the rest, and the commands.
pub(crate) fn queued_rewound_removal_note(
    removed: &[Message],
    removed_at: i64,
    covered: &dyn Fn(&str) -> bool,
) -> Option<QueuedMessage> {
    let (mut files, _) = work_in(removed);
    files.retain(|f| !covered(f));
    removal_note_message(removal_note(&files, false)?, removed_at)
}

fn removal_note_message(text: String, removed_at: i64) -> Option<QueuedMessage> {
    Some(QueuedMessage {
        id: MessageId::new(),
        text,
        attachments: Vec::new(),
        delivery: codado_core::Delivery::Queue,
        origin: MessageOrigin::System,
        created_at: codado_core::now_ms(),
        client_msg_id: Some(format!("{REMOVAL_NOTE_PREFIX}{removed_at}")),
        keep_tools: false,
        quick_reply: None,
    })
}

/// The todos at the end of `messages`: the last `todo` call's result.
fn todos_at_end(messages: &[Message]) -> Vec<TodoItem> {
    for m in messages.iter().rev() {
        for part in m.parts.iter().rev() {
            let Part::ToolCall(tc) = part else { continue };
            let todos = tc.output.as_ref().and_then(|o| o.metadata.get("todos"));
            if let Some(items) = todos.and_then(|t| serde_json::from_value::<Vec<TodoItem>>(t.clone()).ok()) {
                return items;
            }
        }
    }
    Vec::new()
}

fn fork_title(source: &str) -> String {
    if source == session::DEFAULT_TITLE || source.ends_with(FORK_SUFFIX) {
        source.to_owned()
    } else {
        format!("{source}{FORK_SUFFIX}")
    }
}

/// Builds a fork of `source` at `req`'s message. Pure: nothing is stored.
pub(crate) fn plan_fork(source: &Session, messages: &[Message], req: &ForkRequest, now: i64) -> HubResult<ForkPlan> {
    let at = messages
        .iter()
        .position(|m| m.id == req.message_id)
        .ok_or_else(|| HubError::NotFound(format!("message {} not found in session {}", req.message_id, source.id)))?;
    let point = &messages[at];
    let being_written = point.role == Role::Assistant && point.finish.is_none() && session::was_running(source.status);
    let end = match req.position {
        ForkPosition::Before => at,
        ForkPosition::After if being_written => {
            return Err(HubError::Invalid("this answer is still being written; wait for it, or fork from before it".into()));
        }
        ForkPosition::After => at + 1,
    };
    let id = SessionId::new();
    let kept: Vec<&Message> =
        messages[..end].iter().filter(|m| !m.discarded && !(m.role == Role::Assistant && m.parts.is_empty())).collect();
    let mut copied: Vec<Message> = kept
        .iter()
        .enumerate()
        .map(|(seq, m)| Message {
            id: MessageId::new(),
            session_id: id.clone(),
            seq: seq as u64,
            // The spend summary sums every row: a copy would count the money twice.
            usage: None,
            discarded: false,
            removed_at: None,
            client_msg_id: None,
            ..(*m).clone()
        })
        .collect();
    // Tool calls that were still open stay open in the source; here they are over.
    crate::resume::fix_messages(&mut copied, false);

    let mut meta = Value::Object(serde_json::Map::new());
    if let Some(map) = meta.as_object_mut() {
        for key in [session::META_CONTEXT, session::META_RULES] {
            if let Some(v) = source.meta.get(key) {
                map.insert(key.to_owned(), v.clone());
            }
        }
    }
    // A fork of an agent in a git worktree works in that worktree (`meta.agent` is not copied):
    // the agent's write guard comes along.
    crate::worktree::inherit(&source.meta, &mut meta);
    // A fork point before the summary's end needs no summary: the raw messages exist, and
    // auto-compaction runs on the next send if they do not fit.
    if let Some(mut c) = CompactionState::from_meta(&source.meta) {
        let whole_chat = end >= messages.len();
        let first_kept = kept.iter().position(|m| m.seq >= c.first_kept_seq).or(whole_chat.then_some(kept.len()));
        if let Some(first_kept) = first_kept {
            c.first_kept_seq = first_kept as u64;
            CompactionState::store_in(&mut meta, Some(&c));
        }
    }
    let (changed_files, ran_commands) = work_in(&messages[end..]);
    ForkMeta {
        from_session: source.id.clone(),
        from_message: point.id.clone(),
        from_seq: point.seq,
        position: req.position,
        forked_at: now,
        changed_files: changed_files.clone(),
    }
    .store_in(&mut meta);
    let session = Session {
        id,
        title: req.title.clone().unwrap_or_else(|| fork_title(&source.title)),
        cwd: source.cwd.clone(),
        model: req.model.clone().unwrap_or_else(|| source.model.clone()),
        effort: req.effort.unwrap_or(source.effort),
        permission_mode: source.permission_mode,
        status: SessionStatus::Idle,
        created_at: now,
        updated_at: now,
        parent_id: Some(source.id.clone()),
        group_id: source.group_id.clone(),
        tags: source.tags.clone(),
        meta,
        usage: UsageTotals::default(),
        message_count: copied.len() as u64,
        queued: Vec::new(),
        todos: todos_at_end(&copied),
        // Forking is the user acting: it goes to the top of the list.
        last_user_at: Some(now),
        archived_at: None,
    };
    let draft = if req.position == ForkPosition::Before { draft_of(point) } else { None };
    let note = fork_note(&changed_files, ran_commands);
    Ok(ForkPlan { session, messages: copied, draft, changed_files, note })
}

/// The range of messages one removal covers. With `Turn`: the whole turn of the message; a user
/// message inside a turn (steering, a note) goes alone. With `FromHere`: to the end. With `Answer`:
/// the whole turn too, of which only the model's messages go (see [`removed_indices`]).
pub(crate) fn removal_range(messages: &[Message], id: &MessageId, scope: DiscardScope) -> HubResult<Range<usize>> {
    let at = messages
        .iter()
        .position(|m| &m.id == id)
        .ok_or_else(|| HubError::NotFound(format!("message {id} not found")))?;
    if messages[at].discarded {
        return Err(HubError::Invalid("this message was already removed".into()));
    }
    let turn_of = |at: usize| {
        let start = (0..=at).rev().find(|&i| starts_turn(messages, i)).unwrap_or(0);
        let end = (start + 1..messages.len()).find(|&i| starts_turn(messages, i)).unwrap_or(messages.len());
        start..end
    };
    Ok(match scope {
        DiscardScope::FromHere => at..messages.len(),
        DiscardScope::Turn => {
            let m = &messages[at];
            if m.role == Role::User && !starts_turn(messages, at) { at..at + 1 } else { turn_of(at) }
        }
        DiscardScope::Answer => {
            let turn = turn_of(at);
            if !messages[turn.clone()].iter().any(|m| m.role == Role::Assistant && !m.discarded) {
                return Err(HubError::Invalid("this turn has no answer to remove".into()));
            }
            turn
        }
    })
}

/// The messages of `range` a removal takes out: every one not removed yet, or with `Answer` only the
/// model's. A tool call carries its result in the same message, so call and result always go
/// together and the history stays valid; the user's messages of the turn stay.
pub(crate) fn removed_indices(messages: &[Message], range: Range<usize>, scope: DiscardScope) -> Vec<usize> {
    range.filter(|&i| !messages[i].discarded && (scope != DiscardScope::Answer || messages[i].role == Role::Assistant)).collect()
}

/// The `task` calls in `messages`: the agents they started.
pub(crate) fn task_calls(messages: &[Message]) -> std::collections::HashSet<String> {
    messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            Part::ToolCall(tc) if crate::turn::canonical_tool_name(&tc.name) == "task" => Some(tc.call_id.clone()),
            _ => None,
        })
        .collect()
}

/// Whether changing the messages at these `seq`s would contradict the compaction summary.
pub(crate) fn touches_summary(meta: &Value, mut seqs: impl Iterator<Item = u64>) -> bool {
    match CompactionState::from_meta(meta) {
        Some(c) => seqs.any(|s| s < c.first_kept_seq),
        None => false,
    }
}

/// Drops the compaction state: the raw messages are the context again.
pub(crate) fn reset_summary(g: &mut Guard<'_>) {
    CompactionState::store_in(&mut g.session.meta, None);
    g.checkpoint = None;
}

/// Measures the context again after the history changed, and announces it. The old number would
/// otherwise stay high and trigger a needless compaction.
pub(crate) fn refresh_context(hub: &HubInner, g: &mut Guard<'_>, media: &MediaCache) -> u64 {
    let registry = hub.providers();
    let info = registry.model_info(&g.session.model);
    let roundtrip =
        registry.get(&g.session.model.provider).map_or(codado_provider::profile::ReasoningRoundtrip::Always, |p| p.reasoning_roundtrip());
    let tools_sent = info.as_ref().is_none_or(|i| i.supports_tools);
    let base = hub.profile_for(&g.session).context_base;
    let (tokens, breakdown) = crate::compact::estimate_session_context(g, media, base, tools_sent, roundtrip, None);
    g.session.usage.last_context_tokens = tokens;
    g.context = Some(breakdown);
    let (session_id, totals) = (g.session.id.clone(), g.session.usage);
    g.emit(Event::UsageUpdated { session_id, totals, context: Some(breakdown) });
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::{FinishReason, ToolCallPart, ToolOutput, ToolState};
    use serde_json::json;

    fn text(t: &str) -> Part {
        Part::Text { text: t.to_owned() }
    }

    fn msg(seq: u64, role: Role, parts: Vec<Part>) -> Message {
        Message {
            id: MessageId::from(format!("m{seq}").as_str()),
            session_id: SessionId::from("src"),
            seq,
            role,
            origin: if role == Role::User { MessageOrigin::User } else { MessageOrigin::Assistant },
            created_at: 100 + seq as i64,
            model: None,
            parts,
            usage: (role == Role::Assistant).then(|| codado_core::Usage { cost_usd: Some(0.5), ..Default::default() }),
            finish: (role == Role::Assistant).then_some(FinishReason::Stop),
            error: None,
            finished_at: Some(100),
            discarded: false,
            removed_at: None,
            client_msg_id: (role == Role::User).then(|| format!("c{seq}")),
        }
    }

    fn call(id: &str, name: &str, input: &str, metadata: Value) -> Part {
        Part::ToolCall(ToolCallPart {
            call_id: id.to_owned(),
            name: name.to_owned(),
            input: input.to_owned(),
            state: ToolState::Completed,
            output: Some(ToolOutput { metadata, ..ToolOutput::ok("done") }),
            ..serde_json::from_value(json!({"call_id": id, "name": name, "input": input, "state": "completed"})).unwrap()
        })
    }

    fn source() -> Session {
        serde_json::from_value(json!({
            "id": "src", "title": "Build it", "cwd": "/w", "model": "p/m", "effort": "high",
            "permission_mode": "auto", "status": "idle", "created_at": 1, "updated_at": 2,
            "group_id": "g", "tags": ["t"], "meta": {
                "context": {"text": "env", "captured_at": 1},
                "permission_rules": [{"id": "r"}],
                "watch": {"objective": "x"},
                "agent_wakes": {"used": 2}
            }
        }))
        .unwrap()
    }

    fn chat() -> Vec<Message> {
        vec![
            msg(0, Role::User, vec![text("first")]),
            msg(1, Role::Assistant, vec![text("one")]),
            msg(2, Role::User, vec![text("second")]),
            msg(3, Role::Assistant, vec![call("c1", "edit", r#"{"path":"a.rs"}"#, json!({"path": "a.rs"}))]),
            msg(4, Role::Assistant, vec![text("two")]),
            msg(5, Role::User, vec![text("third")]),
            msg(6, Role::Assistant, vec![text("three")]),
        ]
    }

    fn req(id: &str, position: ForkPosition) -> ForkRequest {
        ForkRequest { message_id: MessageId::from(id), position, title: None, model: None, effort: None }
    }

    #[test]
    fn a_fork_before_a_message_copies_what_came_before_and_hands_the_message_back() {
        let p = plan_fork(&source(), &chat(), &req("m2", ForkPosition::Before), 50).unwrap();
        let texts: Vec<_> = p.messages.iter().map(|m| m.parts.clone()).collect();
        assert_eq!(texts, vec![vec![text("first")], vec![text("one")]]);
        assert_eq!(p.draft.unwrap().text, "second");
        assert_eq!(p.changed_files, vec!["a.rs"], "the source changed it later");
        assert!(p.note.unwrap().contains("- a.rs"));
        assert_eq!(p.session.title, "Build it (fork)");
        assert_eq!(p.session.message_count, 2);
    }

    #[test]
    fn a_fork_after_an_answer_keeps_it_and_later_work_is_all_that_is_listed() {
        let p = plan_fork(&source(), &chat(), &req("m4", ForkPosition::After), 50).unwrap();
        assert_eq!(p.messages.len(), 5);
        assert!(p.draft.is_none());
        assert!(p.changed_files.is_empty(), "the edit is inside the fork");
        assert!(p.note.is_none());
    }

    #[test]
    fn copies_get_new_identities_and_carry_no_spend() {
        let source = source();
        let src = chat();
        let p = plan_fork(&source, &src, &req("m6", ForkPosition::After), 50).unwrap();
        for (i, m) in p.messages.iter().enumerate() {
            assert_ne!(m.id, src[i].id);
            assert_eq!(m.seq, i as u64);
            assert_eq!(m.session_id, p.session.id);
            assert_eq!(m.usage, None, "the spend summary sums every row");
            assert_eq!(m.client_msg_id, None);
            assert_eq!(m.created_at, src[i].created_at, "the timeline stays true");
        }
        assert_eq!(p.session.usage, UsageTotals::default());
    }

    #[test]
    fn only_what_belongs_to_a_fork_is_copied_from_the_meta() {
        let p = plan_fork(&source(), &chat(), &req("m6", ForkPosition::After), 50).unwrap();
        let meta = p.session.meta.as_object().unwrap();
        assert!(meta.contains_key("context") && meta.contains_key("permission_rules") && meta.contains_key("fork"));
        assert!(!meta.contains_key("watch") && !meta.contains_key("agent_wakes"));
        assert_eq!(meta["context"]["text"], "env", "byte-identical: the provider's prefix cache still hits");
        let f = ForkMeta::from_meta(&p.session.meta).unwrap();
        assert_eq!((f.from_session.as_str(), f.from_message.as_str(), f.from_seq), ("src", "m6", 6));
        assert_eq!(p.session.parent_id.as_ref().unwrap().as_str(), "src");
        assert_eq!(p.session.group_id.as_deref(), Some("g"));
        assert_eq!(p.session.effort, Effort::High);
        assert!(!meta.contains_key(crate::worktree::GUARD_META_KEY));
    }

    #[test]
    fn a_fork_of_an_agent_in_a_worktree_keeps_its_write_guard() {
        let mut agent = source();
        agent.cwd = "/wt/1".into();
        codado_core::protocol::AgentMeta {
            worktree: Some(codado_core::protocol::AgentWorktree { path: "/wt/1".into(), repo: "/lead".into(), ..Default::default() }),
            ..Default::default()
        }
        .store_in(&mut agent.meta);
        let p = plan_fork(&agent, &chat(), &req("m6", ForkPosition::After), 50).unwrap();
        assert!(p.session.meta.get(codado_core::protocol::AGENT_META_KEY).is_none(), "a fork is not an agent");
        let guards = crate::worktree::guards(&p.session.meta);
        assert_eq!(guards, crate::worktree::guards(&agent.meta));
        assert_eq!((guards[0].path.as_str(), guards[0].repo.as_str()), ("/wt/1", "/lead"));
        // A fork of the fork too.
        let again = plan_fork(&p.session, &p.messages, &req(p.messages[0].id.as_str(), ForkPosition::After), 60).unwrap();
        assert_eq!(crate::worktree::guards(&again.session.meta), guards);
    }

    #[test]
    fn discarded_rows_stay_behind_and_seq_is_contiguous() {
        let mut src = chat();
        src[1].discarded = true;
        let p = plan_fork(&source(), &src, &req("m6", ForkPosition::After), 50).unwrap();
        assert_eq!(p.messages.len(), 6);
        assert_eq!(p.messages.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn the_summary_follows_the_fork_point() {
        let mut s = source();
        let state = CompactionState {
            first_kept_seq: 5,
            checkpoint: String::new(),
            checkpoint_blob: Some("ab".repeat(32)),
            count: 2,
            compacted_at: 9,
            tokens_before: 10,
            tokens_after: 5,
            focus: None,
        };
        CompactionState::store_in(&mut s.meta, Some(&state));
        let mut src = chat();
        src[1].discarded = true;
        // Inside the kept part: same summary, `first_kept_seq` follows the renumbering.
        let p = plan_fork(&s, &src, &req("m6", ForkPosition::After), 50).unwrap();
        let c = CompactionState::from_meta(&p.session.meta).unwrap();
        assert_eq!(c.first_kept_seq, 4);
        assert_eq!(c.checkpoint_blob, state.checkpoint_blob);
        assert_eq!(p.messages[4].parts, vec![text("third")]);
        // Before it: the raw messages are the context.
        let p = plan_fork(&s, &src, &req("m2", ForkPosition::Before), 50).unwrap();
        assert!(CompactionState::from_meta(&p.session.meta).is_none());
        // Every message summarized and the whole chat forked: still all summarized.
        let mut all = state.clone();
        all.first_kept_seq = 7;
        CompactionState::store_in(&mut s.meta, Some(&all));
        let p = plan_fork(&s, &src, &req("m6", ForkPosition::After), 50).unwrap();
        assert_eq!(CompactionState::from_meta(&p.session.meta).unwrap().first_kept_seq, 6);
    }

    #[test]
    fn todos_are_rebuilt_from_the_copied_part() {
        let item = json!([{"content": "do it", "status": "pending"}]);
        let mut src = chat();
        src[3].parts.push(call("c2", "todo", "{}", json!({"todos": item})));
        let later = json!([{"content": "later", "status": "completed"}]);
        src[6].parts.push(call("c3", "todo", "{}", json!({"todos": later})));
        let p = plan_fork(&source(), &src, &req("m5", ForkPosition::Before), 50).unwrap();
        assert_eq!(p.session.todos.len(), 1);
        assert_eq!(p.session.todos[0].content, "do it");
    }

    #[test]
    fn an_answer_being_written_is_no_fork_point_but_an_older_one_is() {
        let mut running = source();
        running.status = SessionStatus::Running;
        let mut src = chat();
        src[6].finish = None;
        assert!(matches!(plan_fork(&running, &src, &req("m6", ForkPosition::After), 50), Err(HubError::Invalid(_))));
        assert!(plan_fork(&running, &src, &req("m5", ForkPosition::Before), 50).is_ok());
        assert!(plan_fork(&running, &src, &req("m4", ForkPosition::After), 50).is_ok());
        // Cut off by a crash long ago, in a session that is not running: fine.
        assert!(plan_fork(&source(), &src, &req("m6", ForkPosition::After), 50).is_ok());
    }

    #[test]
    fn an_open_tool_call_is_closed_in_the_fork() {
        let mut src = chat();
        if let Part::ToolCall(tc) = &mut src[3].parts[0] {
            tc.state = ToolState::Running;
            tc.output = None;
        }
        src[3].finish = None;
        let p = plan_fork(&source(), &src[..4], &req("m3", ForkPosition::After), 50).unwrap();
        let Part::ToolCall(tc) = &p.messages[3].parts[0] else { panic!() };
        assert_eq!(tc.state, ToolState::Aborted);
    }

    #[test]
    fn an_unknown_message_is_not_found() {
        assert!(matches!(plan_fork(&source(), &chat(), &req("nope", ForkPosition::Before), 50), Err(HubError::NotFound(_))));
    }

    #[test]
    fn the_daemons_notes_are_no_draft() {
        let mut note = msg(0, Role::User, vec![text("note")]);
        note.origin = MessageOrigin::System;
        assert!(draft_of(&note).is_none());
        assert!(draft_of(&msg(1, Role::User, Vec::new())).is_none());
    }

    #[test]
    fn a_turn_goes_as_a_whole_and_a_steering_message_goes_alone() {
        let m = chat();
        let id = |s: &str| MessageId::from(s);
        assert_eq!(removal_range(&m, &id("m2"), DiscardScope::Turn).unwrap(), 2..5);
        assert_eq!(removal_range(&m, &id("m3"), DiscardScope::Turn).unwrap(), 2..5, "from a step of the turn");
        assert_eq!(removal_range(&m, &id("m4"), DiscardScope::Turn).unwrap(), 2..5, "from its answer");
        assert_eq!(removal_range(&m, &id("m6"), DiscardScope::Turn).unwrap(), 5..7);
        assert_eq!(removal_range(&m, &id("m2"), DiscardScope::FromHere).unwrap(), 2..7);
        // A steering message: the turn's step ran tools, then the user wrote, then it went on.
        let steered = vec![
            msg(0, Role::User, vec![text("go")]),
            msg(1, Role::Assistant, vec![call("c1", "read", "{}", Value::Null)]),
            msg(2, Role::User, vec![text("also this")]),
            msg(3, Role::Assistant, vec![text("done")]),
        ];
        assert_eq!(removal_range(&steered, &id("m2"), DiscardScope::Turn).unwrap(), 2..3);
        assert_eq!(removal_range(&steered, &id("m3"), DiscardScope::Turn).unwrap(), 0..4);
        let mut gone = chat();
        gone[2].discarded = true;
        assert!(matches!(removal_range(&gone, &id("m2"), DiscardScope::Turn), Err(HubError::Invalid(_))));
    }

    #[test]
    fn an_answer_goes_without_the_users_messages() {
        let m = chat();
        let id = |s: &str| MessageId::from(s);
        // From the answer, a step, or the request itself: the model's messages of that turn only.
        for from in ["m4", "m3", "m2"] {
            let range = removal_range(&m, &id(from), DiscardScope::Answer).unwrap();
            assert_eq!(range, 2..5, "{from}");
            assert_eq!(removed_indices(&m, range, DiscardScope::Answer), vec![3, 4], "{from}");
        }
        // The other scopes still take every message of their range.
        assert_eq!(removed_indices(&m, 2..5, DiscardScope::Turn), vec![2, 3, 4]);
        // A steering message stays with the request; both answers of the turn go.
        let steered = vec![
            msg(0, Role::User, vec![text("go")]),
            msg(1, Role::Assistant, vec![call("c1", "read", "{}", Value::Null)]),
            msg(2, Role::User, vec![text("also this")]),
            msg(3, Role::Assistant, vec![text("done")]),
        ];
        let range = removal_range(&steered, &id("m3"), DiscardScope::Answer).unwrap();
        assert_eq!(removed_indices(&steered, range, DiscardScope::Answer), vec![1, 3]);
        // A turn whose answer is already gone has nothing left to remove.
        let mut answered_once = chat();
        answered_once[6].discarded = true;
        assert!(matches!(removal_range(&answered_once, &id("m5"), DiscardScope::Answer), Err(HubError::Invalid(_))));
    }

    #[test]
    fn the_note_names_the_work_and_only_appears_when_there_is_some() {
        let m = chat();
        let note = queued_removal_note(&m[2..5], 77).unwrap();
        assert!(note.text.contains("- a.rs"));
        assert_eq!(note.client_msg_id.as_deref(), Some("removal:77"));
        assert_eq!(note.origin, MessageOrigin::System);
        assert!(queued_removal_note(&m[5..7], 77).is_none());
        let shell = vec![msg(0, Role::Assistant, vec![call("c", "shell", "{}", Value::Null)])];
        assert!(queued_removal_note(&shell, 77).unwrap().text.contains("ran commands"));
    }
}
