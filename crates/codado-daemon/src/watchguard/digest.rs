//! What the watchguard knows about a session at check time: a few facts (status, waiting
//! permission requests, whether the user stopped the last turn) and a compact digest of the most
//! recent messages. The judging model never gets the whole history: the digest keeps the newest
//! messages that fit [`DIGEST_MAX_CHARS`], each one shortened (long text keeps its end, tool calls
//! become one line each, reasoning is left out).

use super::verdict::one_line;
use codado_core::{FinishReason, Message, MessageOrigin, Part, Role, Session, SessionStatus, TodoStatus, ToolState};

/// The digest of recent messages stays below this many characters.
pub(crate) const DIGEST_MAX_CHARS: usize = 6_000;
/// The newest messages considered (older ones never make it into a digest).
const MAX_MESSAGES: usize = 24;
const USER_MAX_CHARS: usize = 500;
const ASSISTANT_MAX_CHARS: usize = 700;
const TOOL_LINES_MAX: usize = 8;
const TOOL_LINE_MAX_CHARS: usize = 160;
const PLAN_MAX_ITEMS: usize = 12;

/// The session as one check sees it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Facts {
    pub status: SessionStatus,
    pub pending_permissions: usize,
    pub message_count: usize,
    /// The newest assistant message was stopped by the user (abort): the user is driving.
    pub last_turn_aborted: bool,
    /// At least one answer exists (a session that never ran has nothing to judge).
    pub has_answer: bool,
    pub plan: String,
    pub digest: String,
    /// Messages that reached the agent (user or watchguard) since the user set the current
    /// objective; `None` when unknown.
    pub messages_since_objective: Option<usize>,
}

impl Facts {
    /// A turn runs or waits for a permission answer.
    pub fn busy(&self) -> bool {
        matches!(self.status, SessionStatus::Running | SessionStatus::AwaitingPermission) || self.pending_permissions > 0
    }

    /// Nothing has reached the agent since the user set the objective: the agent does not know it
    /// (the watchguard is the only one that passes it on).
    pub fn objective_unseen(&self) -> bool {
        self.messages_since_objective == Some(0)
    }
}

/// The marker the digest carries where the user set the current objective.
pub(crate) const OBJECTIVE_MARKER: &str = "--- the user set the objective here; messages above came before it ---";

/// [`facts`] for a watch whose objective was set at `objective_since` (ms): the digest marks that
/// point and the facts count what reached the agent after it.
pub(crate) fn facts_for(session: &Session, messages: &[Message], pending_permissions: usize, objective_since: i64) -> Facts {
    let mut f = facts(session, messages, pending_permissions);
    let live: Vec<&Message> = messages.iter().filter(|m| !m.discarded).collect();
    let first_after = live.iter().position(|m| m.created_at >= objective_since).unwrap_or(live.len());
    f.messages_since_objective = Some(live[first_after..].iter().filter(|m| m.role == Role::User).count());
    f.digest = digest_marked(&live, Some(first_after));
    f
}

pub(crate) fn facts(session: &Session, messages: &[Message], pending_permissions: usize) -> Facts {
    let live: Vec<&Message> = messages.iter().filter(|m| !m.discarded).collect();
    let last_assistant = live.iter().rev().find(|m| m.role == Role::Assistant);
    Facts {
        status: session.status,
        pending_permissions,
        message_count: messages.len(),
        last_turn_aborted: last_assistant.is_some_and(|m| m.finish == Some(FinishReason::Aborted)),
        has_answer: last_assistant.is_some(),
        plan: plan(session),
        digest: digest_marked(&live, None),
        messages_since_objective: None,
    }
}

fn plan(session: &Session) -> String {
    let mut out = String::new();
    for t in session.todos.iter().take(PLAN_MAX_ITEMS) {
        let mark = match t.status {
            TodoStatus::Completed => "[x]",
            TodoStatus::InProgress => "[~]",
            _ => "[ ]",
        };
        out.push_str(&format!("- {mark} {}\n", one_line(&t.content, 120)));
    }
    if session.todos.len() > PLAN_MAX_ITEMS {
        out.push_str(&format!("- … and {} more\n", session.todos.len() - PLAN_MAX_ITEMS));
    }
    out
}

/// The newest messages, oldest first, as many as fit [`DIGEST_MAX_CHARS`]; with `marker`, the
/// [`OBJECTIVE_MARKER`] goes before message `marker` (after the last one when it equals the count).
fn digest_marked(messages: &[&Message], marker: Option<usize>) -> String {
    let mut blocks: Vec<String> = Vec::new();
    let mut shown = 0;
    let mut used = 0;
    if marker == Some(messages.len()) {
        blocks.push(OBJECTIVE_MARKER.to_owned());
        used += OBJECTIVE_MARKER.len() + 1;
    }
    let skipped_before = messages.len().saturating_sub(MAX_MESSAGES);
    for (i, m) in messages.iter().enumerate().skip(skipped_before).rev() {
        let block = summarize(m);
        if block.is_empty() {
            continue;
        }
        let len = block.chars().count() + 1;
        if used + len > DIGEST_MAX_CHARS {
            if shown == 0 {
                // The newest message alone is too long: keep its end.
                blocks.push(tail(&block, DIGEST_MAX_CHARS));
                shown += 1;
            }
            break;
        }
        used += len;
        blocks.push(block);
        shown += 1;
        if marker == Some(i) {
            blocks.push(OBJECTIVE_MARKER.to_owned());
            used += OBJECTIVE_MARKER.len() + 1;
        }
    }
    let omitted = messages.len() - shown;
    blocks.reverse();
    let mut out = String::new();
    if omitted > 0 {
        out.push_str(&format!("({omitted} earlier messages not shown)\n"));
    }
    out.push_str(&blocks.join("\n"));
    out
}

fn who(m: &Message) -> String {
    match (&m.role, &m.origin) {
        (Role::Assistant, _) => "agent".to_owned(),
        (_, MessageOrigin::User) => "user".to_owned(),
        (_, MessageOrigin::Watchguard) => "watchguard".to_owned(),
        (_, MessageOrigin::Orchestrator) => "orchestrator".to_owned(),
        (_, MessageOrigin::System) => "codado note".to_owned(),
        (_, MessageOrigin::Session(id)) => format!("session {}", one_line(id.as_str(), 40)),
        (_, MessageOrigin::Other(s)) => one_line(s, 40),
        (_, MessageOrigin::Assistant) => "agent".to_owned(),
    }
}

fn text_of(m: &Message) -> String {
    let texts: Vec<&str> = m.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.as_str()) } else { None }).collect();
    texts.join("\n")
}

fn summarize(m: &Message) -> String {
    let mut out = format!("[{}]", who(m));
    let text = text_of(m).split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if m.role == Role::User { head(&text, USER_MAX_CHARS) } else { tail(&text, ASSISTANT_MAX_CHARS) };
    let attachments: Vec<String> = m
        .parts
        .iter()
        .filter_map(|p| if let Part::Attachment { attachment } = p { Some(one_line(&attachment.name, 60)) } else { None })
        .collect();
    if !text.is_empty() {
        out.push(' ');
        out.push_str(&one_line(&text, usize::MAX));
    }
    if !attachments.is_empty() {
        out.push_str(&format!(" (attached: {})", attachments.join(", ")));
    }
    let calls: Vec<String> = m.parts.iter().filter_map(|p| if let Part::ToolCall(tc) = p { Some(tool_line(tc)) } else { None }).collect();
    for line in calls.iter().take(TOOL_LINES_MAX) {
        out.push_str("\n  ");
        out.push_str(line);
    }
    if calls.len() > TOOL_LINES_MAX {
        out.push_str(&format!("\n  … and {} more tool calls", calls.len() - TOOL_LINES_MAX));
    }
    match (m.finish, &m.error) {
        (_, Some(e)) => out.push_str(&format!("\n  (failed: {})", one_line(e, 160))),
        (Some(FinishReason::Aborted), _) => out.push_str("\n  (stopped by the user)"),
        (Some(FinishReason::Length), _) => out.push_str("\n  (cut off: output limit)"),
        _ => {}
    }
    if out == format!("[{}]", who(m)) { String::new() } else { out }
}

fn tool_line(tc: &codado_core::ToolCallPart) -> String {
    let target = tc.title.as_deref().map(|t| format!(" {}", one_line(t, 80))).unwrap_or_default();
    let outcome = match tc.state {
        ToolState::Completed => match &tc.output {
            Some(o) if o.is_error => format!("error: {}", first_line(&o.content)),
            _ => "ok".to_owned(),
        },
        ToolState::Error => format!("error: {}", tc.output.as_ref().map(|o| first_line(&o.content)).unwrap_or_default()),
        ToolState::Denied => "denied by the user".to_owned(),
        ToolState::Aborted => "stopped".to_owned(),
        ToolState::AwaitingPermission => "waiting for permission".to_owned(),
        ToolState::Running => "running".to_owned(),
        _ => "not run".to_owned(),
    };
    one_line(&format!("{}{target} → {outcome}", tc.name), TOOL_LINE_MAX_CHARS)
}

fn first_line(text: &str) -> String {
    one_line(text.lines().find(|l| !l.trim().is_empty()).unwrap_or(""), 100)
}

fn head(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    format!("{}…", text.chars().take(max.saturating_sub(1)).collect::<String>().trim_end())
}

fn tail(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        return text.to_owned();
    }
    format!("…{}", text.chars().skip(n - max + 1).collect::<String>().trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::{MessageId, SessionId, TodoItem, ToolCallPart, ToolOutput};

    fn msg(role: Role, origin: MessageOrigin, parts: Vec<Part>) -> Message {
        Message {
            id: MessageId::new(),
            session_id: SessionId::from("ses_1"),
            seq: 0,
            role,
            origin,
            created_at: 0,
            model: None,
            parts,
            usage: None,
            finish: None,
            error: None,
            finished_at: None,
            discarded: false,
            removed_at: None,
            client_msg_id: None,
        }
    }

    fn user(text: &str) -> Message {
        msg(Role::User, MessageOrigin::User, vec![Part::Text { text: text.into() }])
    }

    fn agent(text: &str) -> Message {
        let mut m = msg(Role::Assistant, MessageOrigin::Assistant, vec![Part::Text { text: text.into() }]);
        m.finish = Some(FinishReason::Stop);
        m
    }

    fn call(name: &str, title: &str, state: ToolState, output: Option<(&str, bool)>) -> Part {
        Part::ToolCall(ToolCallPart {
            call_id: "c".into(),
            name: name.into(),
            input: "{}".into(),
            state,
            title: Some(title.into()),
            output: output.map(|(c, e)| ToolOutput { is_error: e, ..ToolOutput::ok(c) }),
            started_at: None,
            ended_at: None,
            extra: serde_json::Value::Null,
        })
    }

    fn session() -> Session {
        serde_json::from_value(serde_json::json!({ "id": "ses_1", "title": "t", "cwd": "/x", "model": "fake/m", "status": "idle", "created_at": 0, "updated_at": 0 })).unwrap()
    }

    fn at(mut m: Message, ms: i64) -> Message {
        m.created_at = ms;
        m
    }

    #[test]
    fn the_digest_marks_where_the_objective_was_set_and_counts_what_followed() {
        let history = [at(user("look into the retry bug"), 10), at(agent("Found it. Option A or option B?"), 20)];
        // Set after everything: nothing reached the agent since, the marker closes the digest.
        let f = facts_for(&session(), &history, 0, 30);
        assert_eq!(f.messages_since_objective, Some(0));
        assert!(f.objective_unseen());
        assert!(f.digest.ends_with(OBJECTIVE_MARKER), "{}", f.digest);
        // Set before the user's message: the user wrote since, so the agent is not in the dark.
        let f = facts_for(&session(), &history, 0, 5);
        assert_eq!(f.messages_since_objective, Some(1));
        assert!(!f.objective_unseen());
        assert!(f.digest.starts_with(OBJECTIVE_MARKER), "{}", f.digest);
        // A watchguard message after it counts too; the marker sits right before it.
        let nudge = at(msg(Role::User, MessageOrigin::Watchguard, vec![Part::Text { text: "do X".into() }]), 40);
        let f = facts_for(&session(), &[history[0].clone(), history[1].clone(), nudge], 0, 30);
        assert_eq!(f.messages_since_objective, Some(1));
        let lines: Vec<&str> = f.digest.lines().collect();
        assert_eq!(lines[lines.len() - 2], OBJECTIVE_MARKER, "{}", f.digest);
        // Without a watch start nothing is known.
        assert_eq!(facts(&session(), &history, 0).messages_since_objective, None);
        assert!(!facts(&session(), &history, 0).digest.contains(OBJECTIVE_MARKER));
    }

    #[test]
    fn facts_of_a_session() {
        let mut s = session();
        s.todos = vec![
            TodoItem { content: "Read the module".into(), status: TodoStatus::Completed },
            TodoItem { content: "Fix the bug".into(), status: TodoStatus::InProgress },
            TodoItem { content: "Add a test".into(), status: TodoStatus::Pending },
        ];
        let mut tools = agent("Running the tests.");
        tools.parts.push(call("shell", "cargo test", ToolState::Completed, Some(("\n3 tests failed\nmore", true))));
        tools.parts.push(call("write", "notes.md", ToolState::Denied, None));
        tools.parts.push(Part::Reasoning { text: "secret thoughts".into(), duration_ms: None });
        let mut nudge = msg(Role::User, MessageOrigin::Watchguard, vec![Part::Text { text: "Keep going.".into() }]);
        nudge.created_at = 1;
        let messages = vec![user("Make the tests pass"), tools, nudge, agent("Done for now.")];
        let f = facts(&s, &messages, 0);
        assert_eq!((f.message_count, f.has_answer, f.last_turn_aborted), (4, true, false));
        assert_eq!(f.plan, "- [x] Read the module\n- [~] Fix the bug\n- [ ] Add a test\n");
        assert_eq!(
            f.digest,
            "[user] Make the tests pass\n[agent] Running the tests.\n  shell cargo test → error: 3 tests failed\n  write notes.md → denied by the user\n[watchguard] Keep going.\n[agent] Done for now."
        );
        assert!(!f.digest.contains("secret thoughts"), "reasoning stays out");
        assert!(!f.busy());
    }

    #[test]
    fn aborted_turns_errors_and_waiting_permissions() {
        let mut stopped = agent("Half");
        stopped.finish = Some(FinishReason::Aborted);
        let f = facts(&session(), &[user("go"), stopped], 1);
        assert!(f.last_turn_aborted && f.busy());
        assert!(f.digest.ends_with("(stopped by the user)"), "{}", f.digest);
        let mut failed = agent("");
        failed.error = Some("HTTP 500\nupstream".into());
        failed.finish = Some(FinishReason::Error);
        let f = facts(&session(), &[user("go"), failed], 0);
        assert!(!f.last_turn_aborted);
        assert!(f.digest.ends_with("[agent]\n  (failed: HTTP 500 upstream)"), "{}", f.digest);
        // Discarded answers are not part of the story.
        let mut gone = agent("discarded words");
        gone.discarded = true;
        let f = facts(&session(), &[user("go"), gone], 0);
        assert!(!f.has_answer && !f.digest.contains("discarded words"));
        // A session that never ran.
        let f = facts(&session(), &[], 0);
        assert!(!f.has_answer && f.digest.is_empty());
    }

    #[test]
    fn the_digest_is_bounded_and_keeps_the_newest() {
        let mut messages = Vec::new();
        for i in 0..200 {
            messages.push(user(&format!("question {i} {}", "q".repeat(900))));
            messages.push(agent(&format!("{} answer {i}", "a".repeat(2_000))));
        }
        let f = facts(&session(), &messages, 0);
        assert!(f.digest.chars().count() <= DIGEST_MAX_CHARS + 40, "{}", f.digest.chars().count());
        assert!(f.digest.ends_with("answer 199"), "long answers keep their end");
        assert!(f.digest.starts_with('(') && f.digest.contains("earlier messages not shown"));
        assert!(f.digest.contains("[user] question 199 qqq") && f.digest.contains("q…"), "long questions keep their start");
        assert!(!f.digest.contains("question 150 "), "older messages are dropped");
        // One enormous message is cut, not dropped.
        let f = facts(&session(), &[user("go"), agent(&"x".repeat(50_000))], 0);
        assert!(f.digest.contains("[agent] …xxx"));
        assert!(f.digest.chars().count() <= DIGEST_MAX_CHARS + 40);
        // Many tool calls in one message stay a few lines.
        let mut busy = agent("");
        for i in 0..30 {
            busy.parts.push(call("read", &format!("src/f{i}.rs"), ToolState::Completed, Some(("ok", false))));
        }
        let f = facts(&session(), &[user("go"), busy], 0);
        assert_eq!(f.digest.matches("\n  read ").count(), TOOL_LINES_MAX);
        assert!(f.digest.ends_with("… and 22 more tool calls"));
    }
}
