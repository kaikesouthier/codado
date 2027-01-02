//! Scripted UI scenarios rendered headlessly (TestBackend) for golden tests and PNG/vision review.

use crate::app::{ActionResult, App, AppConfig, StartupOptions};
use codado_client::ClientEvent;
use codado_core::protocol::{Delta, Event, NoticeLevel, SessionSnapshot};
use codado_core::{
    AttachmentId, AttachmentKind, AttachmentMeta, Delivery, Effort, FinishReason, Message, MessageId, MessageOrigin,
    ModelInfo, ModelRef, Part, PermissionMode, PermissionRequest, Pricing, QueuedMessage, RequestId, Role, Session,
    SessionId, SessionStatus, TodoItem, TodoStatus, ToolCallPart, ToolOutput, ToolState, Usage, UsageTotals,
};
use crossterm::event::{Event as CEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use serde_json::json;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Scenario {
    pub name: &'static str,
    pub width: u16,
    pub height: u16,
    pub description: &'static str,
}

/// Every built-in scenario (empty app, live thinking mid-stream, finished markdown+code answer,
/// tool calls with diff and shell output, permission prompt, sidebar with many sessions,
/// attachments in the composer, narrow terminal, huge scrolled session, error notice...).
pub fn scenarios() -> Vec<Scenario> {
    let s = |name, width, height, description| Scenario { name, width, height, description };
    vec![
        s("empty", 120, 32, "freshly connected, no session content: welcome screen and empty sidebar"),
        s("thinking_live", 120, 32, "reasoning streaming live (dim) while the session runs"),
        s("markdown_answer", 120, 40, "finished answer with headings, lists, a code block and a table"),
        s("tool_calls", 120, 40, "tool calls: read, edit with a diff, shell with output, todo list pinned"),
        s("permission", 120, 36, "permission prompt for an edit with a diff preview"),
        s("sidebar_many", 130, 34, "sidebar with 12 sessions: running, awaiting permission, unread, error, idle"),
        s("composer_attachments", 120, 30, "composer with image and file chips, multi-line text and a paste chip"),
        s("narrow", 60, 30, "60-column terminal: sidebar hidden, compact header and status bar"),
        s("huge_scrolled", 120, 34, "2,000-message session scrolled up while new output arrives (↓ new)"),
        s("error_notice", 120, 30, "failed turn with error notices from the daemon and the client"),
        s("model_picker", 120, 34, "model picker overlay grouped by provider with prices and badges"),
        s("slash_popup", 110, 28, "slash-command completion popup above the composer"),
        s("queued_steer", 120, 32, "running session with queued and steering messages"),
        s("image_viewer", 110, 34, "image viewer overlay (halfblocks) for an attached screenshot"),
        s("help", 110, 40, "help overlay with keys and commands"),
    ]
}

/// Renders a scenario to a buffer by driving `App` with synthetic events (no daemon).
pub fn render_scenario(name: &str) -> Option<Buffer> {
    let sc = scenarios().into_iter().find(|s| s.name == name)?;
    let mut app = build(name)?;
    let backend = TestBackend::new(sc.width, sc.height);
    let mut term = Terminal::new(backend).ok()?;
    // Two passes: the first lays out (scroll math needs widths), the second is the final frame.
    term.draw(|f| app.draw(f)).ok()?;
    post_layout(name, &mut app);
    term.draw(|f| app.draw(f)).ok()?;
    Some(term.backend().buffer().clone())
}

// -------------------------------------------------------------------------------------------------
// Fixtures

const NOW: i64 = 1_790_000_000_000;
const CWD: &str = r"C:\Users\dev\code\codado";

fn sid(n: &str) -> SessionId {
    SessionId::from(format!("ses_{n}"))
}

fn session(id: &str, title: &str, status: SessionStatus, age_min: i64) -> Session {
    Session {
        id: sid(id),
        title: title.into(),
        cwd: CWD.into(),
        model: ModelRef::new("deepseek", "deepseek-flash"),
        effort: Effort::High,
        permission_mode: PermissionMode::AskWrites,
        status,
        created_at: NOW - age_min * 60_000 - 3_600_000,
        updated_at: NOW - age_min * 60_000,
        parent_id: None,
        group_id: None,
        tags: vec![],
        meta: serde_json::Value::Null,
        usage: UsageTotals {
            input_tokens: 182_400,
            output_tokens: 9_870,
            reasoning_tokens: 4_100,
            cache_read_tokens: 158_000,
            cache_miss_tokens: 24_400,
            cost_usd: 0.0421,
            last_context_tokens: 23_900,
            requests: 7,
            estimated_cost_usd: 0.0,
        },
        message_count: 0,
        queued: vec![],
        todos: vec![],
        last_user_at: None,
        archived_at: None,
    }
}

fn msg(session: &SessionId, seq: u64, role: Role, parts: Vec<Part>) -> Message {
    Message {
        id: MessageId::from(format!("msg_{}_{seq:05}", session.as_str())),
        session_id: session.clone(),
        seq,
        role,
        origin: if role == Role::User { MessageOrigin::User } else { MessageOrigin::Assistant },
        created_at: NOW - 600_000 + seq as i64 * 1_000,
        model: (role == Role::Assistant).then(|| ModelRef::new("deepseek", "deepseek-flash")),
        parts,
        usage: (role == Role::Assistant).then(|| Usage { input_tokens: 12_000, output_tokens: 640, ..Usage::default() }),
        finish: (role == Role::Assistant).then_some(FinishReason::Stop),
        error: None,
        finished_at: None,
        discarded: false,
        removed_at: None,
        client_msg_id: None,
    }
}

fn text(t: &str) -> Part {
    Part::Text { text: t.into() }
}

fn reasoning(t: &str, ms: Option<u64>) -> Part {
    Part::Reasoning { text: t.into(), duration_ms: ms }
}

fn tool(call: &str, name: &str, input: serde_json::Value, title: &str, state: ToolState, output: Option<ToolOutput>) -> Part {
    Part::ToolCall(ToolCallPart {
        call_id: call.into(),
        name: name.into(),
        input: input.to_string(),
        state,
        title: Some(title.into()),
        output,
        started_at: Some(NOW - 20_000),
        ended_at: state.is_terminal().then_some(NOW - 18_000),
        extra: serde_json::Value::Null,
    })
}

fn image_meta(id: &str, name: &str, w: u32, h: u32, size: u64) -> AttachmentMeta {
    AttachmentMeta {
        id: AttachmentId::from(id),
        name: name.into(),
        mime: "image/png".into(),
        size,
        sha256: "0".repeat(64),
        kind: AttachmentKind::Image { width: w, height: h },
        source_path: None,
    }
}

fn file_meta(id: &str, name: &str, size: u64) -> AttachmentMeta {
    AttachmentMeta {
        id: AttachmentId::from(id),
        name: name.into(),
        mime: "text/plain".into(),
        size,
        sha256: "1".repeat(64),
        kind: AttachmentKind::Text,
        source_path: None,
    }
}

fn models() -> Vec<ModelInfo> {
    let m = |p: &str, id: &str, name: &str, ctx: u64, inp: f64, cache: f64, out: f64, img: bool, reason: bool| ModelInfo {
        provider: p.into(),
        id: id.into(),
        display_name: name.into(),
        context_window: ctx,
        max_output_tokens: 64_000,
        supports_images: img,
        supports_reasoning: reason,
        supports_tools: true,
        effort_levels: vec![Effort::Low, Effort::High, Effort::Max],
        pricing: Some(Pricing { input_per_mtok: inp, cache_hit_per_mtok: cache, output_per_mtok: out }),
        source: "builtin".into(),
        context_source: None,
    };
    vec![
        m("deepseek", "deepseek-flash", "DeepSeek V4.1 Flash", 1_000_000, 0.30, 0.006, 1.20, true, true),
        m("deepseek", "deepseek-v4-pro", "DeepSeek V4 Pro", 1_000_000, 1.10, 0.02, 4.40, true, true),
        m("glm", "glm-5.3", "GLM-5.3", 200_000, 0.60, 0.11, 2.20, false, true),
        m("glm", "glm-5.3-flash", "GLM-5.3 Flash", 200_000, 0.20, 0.03, 0.80, false, true),
        m("glm", "glm-4.6v", "GLM-4.6V", 128_000, 0.30, 0.05, 0.90, true, false),
        m("openrouter", "z-ai/glm-5", "Z.ai: GLM 5", 202_752, 0.55, 0.10, 2.00, false, true),
        m("openrouter", "deepseek/deepseek-v4", "DeepSeek: V4", 163_840, 0.27, 0.07, 1.10, false, true),
    ]
}

fn new_app() -> App {
    let mut app = App::new(AppConfig {
        cwd: CWD.into(),
        collapse_reasoning: true,
        mouse: true,
        inline_images: true,
        default_model: Some(ModelRef::new("deepseek", "deepseek-flash")),
    });
    app.set_wall_clock(NOW);
    app.set_fake_cursor(true);
    app
}

/// Connects `app`, lists `sessions`, opens `focus` with `messages`.
fn open(app: &mut App, sessions: Vec<Session>, focus: &Session, messages: Vec<Message>, pending: Vec<PermissionRequest>) {
    app.set_startup(StartupOptions { session: Some(focus.id.clone()), ..StartupOptions::default() });
    let _ = app.startup_actions();
    let _ = app.on_action_result(ActionResult::Models(models()));
    let _ = app.on_action_result(ActionResult::Sessions(sessions));
    let mut s = focus.clone();
    s.message_count = messages.len() as u64;
    let _ = app.on_action_result(ActionResult::Snapshot(SessionSnapshot { session: s, messages, pending_permissions: pending, context: None }));
}

fn ev(app: &mut App, e: Event) {
    let _ = app.on_client_event(ClientEvent::Event(e));
}

fn key(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    let _ = app.on_terminal_event(CEvent::Key(KeyEvent::new(code, mods)));
}

fn type_str(app: &mut App, s: &str) {
    // Paced like a human so the paste-burst detector stays out of the way.
    let mut t = std::time::Instant::now();
    for c in s.chars() {
        t += std::time::Duration::from_millis(40);
        let code = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
        let mods = if c == '\n' { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
        let _ = app.on_terminal_event_at(CEvent::Key(KeyEvent::new(code, mods)), t);
    }
}

const ANSWER: &str = "The flaky test comes from `parse_duration` treating `m` and `ms` ambiguously. Here is the fix.\n\n## What changed\n\n- Units are matched **longest first**, so `250ms` no longer parses as `250m` + `s`.\n- Bare numbers stay *seconds*, matching the config loader.\n- Overflow returns an error instead of panicking.\n\n```rust\npub fn parse_duration(input: &str) -> Result<Duration, ParseError> {\n    let s = input.trim();\n    if s.is_empty() {\n        return Err(ParseError::Empty);\n    }\n    let mut total_ms: u128 = 0;\n    for (value, unit) in pairs(s)? {\n        let factor = match unit {\n            \"ms\" => 1,\n            \"s\" => 1_000,\n            \"m\" => 60_000,\n            \"h\" => 3_600_000,\n            other => return Err(ParseError::UnknownUnit(other.into())),\n        };\n        total_ms = total_ms.checked_add(value as u128 * factor).ok_or(ParseError::Overflow)?;\n    }\n    Ok(Duration::from_millis(total_ms as u64))\n}\n```\n\n| input | before | after |\n|---|---|---|\n| `1h30m` | 5400 s | 5400 s |\n| `250ms` | 15000 s | 0.25 s |\n| `-5s` | panic | error: negative |\n\n> Run `cargo test -p codado-config duration` to confirm: all 14 cases pass.";

const THINKING: &str = "The user wants the flaky duration test fixed. Let me look at how units are matched: the parser reads letters greedily, so \"250ms\" should be fine… unless the unit table is checked in insertion order and `m` wins before `ms`. That would explain 15000 s. I should confirm by reading pairs() and then";

fn build(name: &str) -> Option<App> {
    let mut app = new_app();
    match name {
        "empty" => {
            let _ = app.startup_actions();
            let _ = app.on_action_result(ActionResult::Models(models()));
            let s = session("empty", "", SessionStatus::Idle, 0);
            open(&mut app, vec![s.clone()], &s, vec![], vec![]);
        }
        "thinking_live" => {
            let mut s = session("think", "Fix flaky duration test", SessionStatus::Running, 1);
            s.usage.cost_usd = 0.0031;
            let id = s.id.clone();
            let msgs = vec![msg(&id, 0, Role::User, vec![text("The duration parser test is flaky on CI, can you find out why and fix it?")])];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
            let mid = MessageId::from("msg_live");
            let mut m = msg(&id, 1, Role::Assistant, vec![]);
            m.id = mid.clone();
            m.finish = None;
            m.usage = None;
            ev(&mut app, Event::MessageStarted { session_id: id.clone(), message: m });
            ev(&mut app, Event::PartStarted { session_id: id.clone(), message_id: mid.clone(), index: 0, part: reasoning("", None) });
            for chunk in THINKING.split_inclusive(' ') {
                ev(&mut app, Event::PartDelta { session_id: id.clone(), message_id: mid.clone(), index: 0, delta: Delta::Reasoning(chunk.into()) });
            }
        }
        "markdown_answer" => {
            let s = session("md", "Fix flaky duration test", SessionStatus::Idle, 2);
            let id = s.id.clone();
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("The duration parser test is flaky on CI, can you find out why and fix it?")]),
                msg(&id, 1, Role::Assistant, vec![reasoning(THINKING, Some(8_200)), text(ANSWER)]),
            ];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
        }
        "tool_calls" => {
            let mut s = session("tools", "Refactor the store writer", SessionStatus::Running, 1);
            s.todos = vec![
                TodoItem { content: "Read the writer thread loop".into(), status: TodoStatus::Completed },
                TodoItem { content: "Batch checkpoints per transaction".into(), status: TodoStatus::InProgress },
                TodoItem { content: "Run the store test-suite".into(), status: TodoStatus::Pending },
            ];
            let id = s.id.clone();
            let diff = "--- a/crates/codado-store/src/writer.rs\n+++ b/crates/codado-store/src/writer.rs\n@@ -41,9 +41,12 @@ impl Writer {\n     fn run(mut self) {\n-        while let Ok(cmd) = self.rx.recv() {\n-            self.apply(cmd);\n+        while let Ok(first) = self.rx.recv() {\n+            let tx = self.conn.transaction().expect(\"begin\");\n+            apply(&tx, first);\n+            for cmd in self.rx.try_iter().take(255) {\n+                apply(&tx, cmd);\n+            }\n+            tx.commit().expect(\"commit\");\n         }\n     }\n";
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("Batch the store writer so checkpoints share one transaction.")]),
                msg(&id, 1, Role::Assistant, vec![
                    text("I'll read the writer loop first."),
                    tool("c1", "read", json!({"path": "crates/codado-store/src/writer.rs"}), "crates/codado-store/src/writer.rs", ToolState::Completed,
                        Some(ToolOutput::ok("    41\t    fn run(mut self) {\n    42\t        while let Ok(cmd) = self.rx.recv() {\n    43\t            self.apply(cmd);\n    44\t        }\n    45\t    }").with_metadata(json!({"lines": 5})))),
                    tool("c2", "edit", json!({"path": "crates/codado-store/src/writer.rs"}), "crates/codado-store/src/writer.rs", ToolState::Completed,
                        Some(ToolOutput::ok("Edited crates/codado-store/src/writer.rs").with_metadata(json!({"diff": diff, "additions": 6, "deletions": 2})))),
                    tool("c3", "shell", json!({"command": "cargo test -p codado-store"}), "cargo test -p codado-store", ToolState::Running,
                        Some(ToolOutput::ok("   Compiling codado-store v0.1.0\n    Finished `test` profile in 4.21s\n     Running unittests src/lib.rs\nrunning 23 tests\ntest writer::tests::batches_commands ... ok\ntest writer::tests::survives_restart ... ok"))),
                ]),
            ];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
        }
        "permission" => {
            let s = session("perm", "Add GLM provider profile", SessionStatus::AwaitingPermission, 0);
            let id = s.id.clone();
            let detail = "--- a/crates/codado-provider/src/profile.rs\n+++ b/crates/codado-provider/src/profile.rs\n@@ -88,6 +88,11 @@ pub fn profile_for(kind: ProfileKind) -> Profile {\n         ProfileKind::Deepseek => Profile::deepseek(),\n+        ProfileKind::Glm => Profile {\n+            tool_stream: true,\n+            can_disable_thinking: false,\n+            ..Profile::openai_compat()\n+        },\n         ProfileKind::OpenaiCompat => Profile::openai_compat(),\n";
            let req = PermissionRequest {
                id: RequestId::from("req_1"),
                session_id: id.clone(),
                message_id: MessageId::from("msg_perm"),
                call_id: "c9".into(),
                tool: "edit".into(),
                title: "crates/codado-provider/src/profile.rs".into(),
                detail: detail.into(),
                pattern: Some("crates/codado-provider/src/profile.rs".into()),
                created_at: NOW - 5_000,
                always_options: Vec::new(),
            };
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("Add a GLM profile: tool_stream must be on and thinking cannot be disabled.")]),
                msg(&id, 1, Role::Assistant, vec![
                    reasoning("Need to add the Glm arm to profile_for.", Some(2_400)),
                    text("Adding the GLM arm to `profile_for`."),
                    tool("c9", "edit", json!({"path": "crates/codado-provider/src/profile.rs"}), "crates/codado-provider/src/profile.rs", ToolState::AwaitingPermission, None),
                ]),
            ];
            let mut other = session("other", "Investigate store latency", SessionStatus::AwaitingPermission, 3);
            other.created_at = NOW - 10 * 3_600_000;
            open(&mut app, vec![s.clone(), other], &s, msgs, vec![req]);
            let other_req = PermissionRequest {
                id: RequestId::from("req_2"),
                session_id: sid("other"),
                message_id: MessageId::from("msg_o"),
                call_id: "x".into(),
                tool: "shell".into(),
                title: "cargo bench -p codado-store".into(),
                detail: "cargo bench -p codado-store".into(),
                pattern: Some("cargo bench".into()),
                created_at: NOW - 60_000,
                always_options: Vec::new(),
            };
            ev(&mut app, Event::PermissionRequested { session_id: sid("other"), request: other_req });
        }
        "sidebar_many" => {
            let titles = [
                ("a", "Refactor the store writer", SessionStatus::Running, 0),
                ("b", "Add GLM provider profile", SessionStatus::AwaitingPermission, 2),
                ("c", "Fix flaky duration test", SessionStatus::Idle, 5),
                ("d", "Investigate SSE keep-alive drops on long reasoning", SessionStatus::Error, 12),
                ("e", "Write the TUI snapshot scenarios", SessionStatus::Running, 20),
                ("f", "Bench: 10k-message transcript", SessionStatus::Idle, 45),
                ("g", "Explain prefix caching costs", SessionStatus::Idle, 90),
                ("h", "Port tools to Windows job objects", SessionStatus::Interrupted, 200),
                ("i", "Daemon live upgrade handoff", SessionStatus::Idle, 600),
                ("j", "Image paste on Windows Terminal", SessionStatus::Idle, 1500),
                ("k", "Draft README", SessionStatus::Idle, 4000),
                ("l", "日本語のテストセッション", SessionStatus::Idle, 12000),
            ];
            let mut sessions: Vec<Session> = titles
                .iter()
                .enumerate()
                .map(|(i, (id, t, st, age))| {
                    let mut s = session(id, t, *st, *age);
                    s.created_at = NOW - (i as i64 + 1) * 3_600_000;
                    s
                })
                .collect();
            sessions[2].message_count = 4;
            let focus = sessions[0].clone();
            let id = focus.id.clone();
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("Batch the store writer so checkpoints share one transaction.")]),
                msg(&id, 1, Role::Assistant, vec![text("Reading the writer loop and the checkpoint scheduler first.")]),
            ];
            open(&mut app, sessions.clone(), &focus, msgs, vec![]);
            // Unread activity in "Fix flaky duration test", a pending request in "Add GLM".
            let mut c = sessions[2].clone();
            c.message_count = 6;
            ev(&mut app, Event::SessionUpserted { session: c });
            ev(&mut app, Event::PermissionRequested {
                session_id: sid("b"),
                request: PermissionRequest {
                    id: RequestId::from("req_b"),
                    session_id: sid("b"),
                    message_id: MessageId::from("m"),
                    call_id: "c".into(),
                    tool: "shell".into(),
                    title: "cargo test".into(),
                    detail: "cargo test".into(),
                    pattern: None,
                    created_at: NOW,
                    always_options: Vec::new(),
                },
            });
            let mut g = sessions[6].clone();
            g.message_count = 3;
            ev(&mut app, Event::SessionUpserted { session: g });
        }
        "composer_attachments" => {
            let s = session("att", "UI review", SessionStatus::Idle, 1);
            let id = s.id.clone();
            let msgs = vec![
                msg(&id, 0, Role::User, vec![
                    text("Here is the current layout."),
                    Part::Attachment { attachment: image_meta("att_old", "layout-v1.png", 1600, 900, 210_000) },
                ]),
                msg(&id, 1, Role::Assistant, vec![text("The status bar wraps at 80 columns; I'd drop the cache segment first.")]),
            ];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
            let _ = app.on_action_result(ActionResult::Attached(image_meta("att_1", "screenshot.png", 1920, 1080, 482_000)));
            let _ = app.on_action_result(ActionResult::Attached(file_meta("att_2", "theme.rs", 3_400)));
            type_str(&mut app, "Compare the new screenshot with theme.rs:\nare the chip colors consistent? Log below:\n");
            let log: String = (1..=42).map(|i| format!("frame {i}: draw 0.4ms flush 0.1ms\n")).collect();
            let _ = app.on_terminal_event(CEvent::Paste(log));
        }
        "narrow" => {
            let s = session("narrow", "Fix flaky duration test", SessionStatus::Idle, 2);
            let id = s.id.clone();
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("Why is the duration test flaky?")]),
                msg(&id, 1, Role::Assistant, vec![reasoning(THINKING, Some(8_200)), text(ANSWER)]),
            ];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
        }
        "huge_scrolled" => {
            let mut s = session("huge", "Long-running refactor", SessionStatus::Running, 0);
            s.usage.last_context_tokens = 742_000;
            s.usage.cost_usd = 3.87;
            let id = s.id.clone();
            let mut msgs = Vec::with_capacity(2000);
            for i in 0..2000u64 {
                if i % 2 == 0 {
                    msgs.push(msg(&id, i, Role::User, vec![text(&format!("Step {}: continue with the next module and keep the tests green.", i / 2))]));
                } else {
                    msgs.push(msg(&id, i, Role::Assistant, vec![text(&format!(
                        "Module **{}** done.\n\n- moved `Writer::apply` into `apply()`\n- {} tests pass\n\n```rust\nfn step_{}() -> usize {{ {} }}\n```",
                        i / 2,
                        20 + i % 7,
                        i / 2,
                        i
                    ))]));
                }
            }
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
        }
        "error_notice" => {
            let s = session("err", "Summarize the provider retry policy", SessionStatus::Error, 0);
            let id = s.id.clone();
            let mut failed = msg(&id, 1, Role::Assistant, vec![text("Retries happen before the first streamed byte; after that a failure ends")]);
            failed.finish = Some(FinishReason::Error);
            failed.error = Some("stream ended unexpectedly: connection reset by peer".into());
            let msgs = vec![msg(&id, 0, Role::User, vec![text("Summarize the provider retry policy.")]), failed];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
            ev(&mut app, Event::Notice { session_id: Some(id.clone()), level: NoticeLevel::Warn, message: "429 rate limited by deepseek — retrying in 2.0s (attempt 2/5)".into() });
            ev(&mut app, Event::Notice { session_id: Some(id.clone()), level: NoticeLevel::Error, message: "stream ended unexpectedly: connection reset by peer".into() });
            let _ = app.on_action_result(ActionResult::Error("cannot attach C:\\tmp\\huge.bin: too large (48 MB > 20 MB)".into()));
        }
        "model_picker" => {
            let s = session("mp", "Choose a model", SessionStatus::Idle, 0);
            open(&mut app, vec![s.clone()], &s, vec![], vec![]);
            type_str(&mut app, "/model");
            key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        }
        "slash_popup" => {
            let s = session("sp", "Slash commands", SessionStatus::Idle, 0);
            let id = s.id.clone();
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("hello")]),
                msg(&id, 1, Role::Assistant, vec![text("Hi! What should we work on?")]),
            ];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
            type_str(&mut app, "/m");
        }
        "queued_steer" => {
            let mut s = session("q", "Migrate config loading", SessionStatus::Running, 0);
            s.queued = vec![QueuedMessage {
                id: MessageId::from("msg_q1"),
                text: "after that, update the README examples".into(),
                attachments: vec![],
                delivery: Delivery::Queue,
                origin: MessageOrigin::User,
                created_at: NOW,
                client_msg_id: None,
                keep_tools: false,
                quick_reply: None,
            }];
            s.todos = vec![
                TodoItem { content: "Load .env from the config dir".into(), status: TodoStatus::Completed },
                TodoItem { content: "Merge CODADO_ENV_FILE".into(), status: TodoStatus::InProgress },
                TodoItem { content: "Document precedence".into(), status: TodoStatus::Pending },
            ];
            let id = s.id.clone();
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("Load .env files from the config dir and CODADO_ENV_FILE.")]),
                msg(&id, 1, Role::Assistant, vec![
                    reasoning("Plan: config dir first, then env file override.", Some(1_900)),
                    tool("c1", "shell", json!({"command": "cargo test -p codado-daemon config"}), "cargo test -p codado-daemon config", ToolState::Running,
                        Some(ToolOutput::ok("   Compiling codado-daemon v0.1.0\n"))),
                ]),
            ];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
            type_str(&mut app, "keep the old env var as a fallback");
            key(&mut app, KeyCode::Char('s'), KeyModifiers::ALT);
        }
        "image_viewer" => {
            let s = session("img", "UI review", SessionStatus::Idle, 1);
            let id = s.id.clone();
            let meta = image_meta("att_img", "screenshot.png", 320, 180, 48_000);
            let msgs = vec![
                msg(&id, 0, Role::User, vec![text("What do you think of this palette?"), Part::Attachment { attachment: meta.clone() }]),
                msg(&id, 1, Role::Assistant, vec![text("The gradient reads well; the blue end is a little saturated.")]),
            ];
            open(&mut app, vec![s.clone()], &s, msgs, vec![]);
            key(&mut app, KeyCode::Char('i'), KeyModifiers::CONTROL);
            let img = image::RgbaImage::from_fn(320, 180, |x, y| {
                let r = (x * 255 / 319) as u8;
                let g = (y * 255 / 179) as u8;
                let b = 255 - ((x + y) * 255 / 498) as u8;
                image::Rgba([r, g, b, 255])
            });
            let _ = app.on_action_result(ActionResult::ImageLoaded { id: meta.id, image: Arc::new(image::DynamicImage::ImageRgba8(img)) });
        }
        "help" => {
            let s = session("help", "Help", SessionStatus::Idle, 0);
            open(&mut app, vec![s.clone()], &s, vec![], vec![]);
            key(&mut app, KeyCode::F(1), KeyModifiers::NONE);
        }
        _ => return None,
    }
    Some(app)
}

/// Steps that need a laid-out frame first (scrolling depends on the transcript width).
fn post_layout(name: &str, app: &mut App) {
    if name == "huge_scrolled" {
        for _ in 0..3 {
            key(app, KeyCode::PageUp, KeyModifiers::NONE);
        }
        let id = sid("huge");
        let mid = MessageId::from("msg_new");
        let mut m = msg(&id, 2000, Role::Assistant, vec![]);
        m.id = mid.clone();
        m.finish = None;
        ev(app, Event::MessageStarted { session_id: id.clone(), message: m });
        ev(app, Event::PartStarted { session_id: id.clone(), message_id: mid.clone(), index: 0, part: text("") });
        for w in "Starting module 1000: moving the checkpoint scheduler into its own task.".split_inclusive(' ') {
            ev(app, Event::PartDelta { session_id: id.clone(), message_id: mid.clone(), index: 0, delta: Delta::Text(w.into()) });
        }
    }
}

/// Plain text of a buffer (symbols only), one line per row.
pub fn buffer_text(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in area.y..area.bottom() {
        let mut line = String::new();
        let mut x = area.x;
        while x < area.right() {
            let cell = &buf[(x, y)];
            line.push_str(cell.symbol());
            // A wide char covers the next cell, which only holds a placeholder.
            x += crate::editor::str_width(cell.symbol()).clamp(1, 2) as u16;
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scenario_renders() {
        for sc in scenarios() {
            let buf = render_scenario(sc.name).unwrap_or_else(|| panic!("scenario {} missing", sc.name));
            assert_eq!(buf.area.width, sc.width);
            assert_eq!(buf.area.height, sc.height);
            let text = buffer_text(&buf);
            assert!(!text.trim().is_empty(), "{} rendered nothing", sc.name);
        }
        assert!(render_scenario("nope").is_none());
    }

    #[test]
    fn scenario_contents() {
        let t = |n: &str| buffer_text(&render_scenario(n).unwrap());
        assert!(t("empty").contains("codado"));
        assert!(t("permission").contains("Permission required"));
        assert!(t("sidebar_many").contains("Sessions"));
        assert!(t("huge_scrolled").contains("↓ new"));
        assert!(t("model_picker").contains("Select model"));
        assert!(t("composer_attachments").contains("screenshot.png"));
        assert!(t("composer_attachments").contains("[Pasted 42 lines]"));
        assert!(t("error_notice").contains("connection reset"));
        assert!(t("slash_popup").contains("/model"));
        assert!(t("queued_steer").contains("steer"));
        let narrow = t("narrow");
        assert!(!narrow.contains("Sessions"), "sidebar must hide under 100 columns");
    }
}
