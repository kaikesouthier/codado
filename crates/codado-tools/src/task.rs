//! `task` tool: starts an agent, a child session with a fresh context that runs on its own actor
//! while the calling session goes on (see `docs/SUBAGENTS_PLAN.md`). The call returns at once
//! with the agent's id; its report reaches the session when it finishes. `wait: true` waits for
//! that report instead (interruptible by the user). The other agent tools (`agent_read`,
//! `agent_send`, `agent_wait`, `agent_stop`) live in `agents.rs`.

use crate::args::{normalize_args, parse_args, repaired};
use crate::ctx::{SubagentKind, SubagentRequest};
use crate::text::truncate_middle;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use codado_core::{ModelRef, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

pub struct TaskTool;

#[derive(Deserialize)]
struct TaskArgs {
    #[serde(default)]
    description: Option<String>,
    prompt: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    wait: Option<bool>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    context: Option<Value>,
    #[serde(default)]
    worktree: Option<Value>,
    #[serde(default)]
    carry_changes: Option<Value>,
    // Arguments of the earlier, blocking `task` (not in the schema any more, still understood):
    // `background: false` waited for the agent, `session_id` continued one.
    #[serde(default)]
    background: Option<Value>,
    #[serde(default)]
    session_id: Option<Value>,
}

const ALIASES: &[(&str, &str)] = &[
    ("task", "prompt"),
    ("instructions", "prompt"),
    ("instruction", "prompt"),
    ("query", "prompt"),
    ("message", "prompt"),
    ("objective", "prompt"),
    ("title", "description"),
    ("summary", "description"),
    ("label", "description"),
    ("name", "description"),
    ("role", "description"),
    ("agent", "kind"),
    ("subagent_type", "kind"),
    ("subagent", "kind"),
    ("mode", "kind"),
    ("type", "kind"),
    ("agent_type", "kind"),
    ("block", "wait"),
    ("blocking", "wait"),
    ("wait_for_result", "wait"),
    ("subagent_id", "session_id"),
    ("agent_id", "session_id"),
    ("resume", "session_id"),
    ("continue_id", "session_id"),
    ("git_worktree", "worktree"),
    ("isolated", "worktree"),
    ("isolation", "worktree"),
    ("carry", "carry_changes"),
    ("carry_over", "carry_changes"),
    ("include_changes", "carry_changes"),
    ("copy_changes", "carry_changes"),
    ("run_in_background", "background"),
    ("is_background", "background"),
    ("async", "background"),
];

const MAX_DESCRIPTION_CHARS: usize = 80;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "description": {
                "type": "string",
                "description": "3-5 word label the user sees"
            },
            "prompt": {
                "type": "string",
                "description": "Complete instructions: the goal, the files, what done looks like"
            },
            "kind": {
                "type": "string",
                "default": "general",
                "description": "Or a specialist with its own way of working and report: builder, fixer, designer, writer, researcher (web), analyst (data), tester, reviewer (code, reads only), fact-checker, editor, or one of agent_types"
            },
            "wait": {
                "type": "boolean",
                "description": "Return only with its report"
            },
            "model": {
                "type": "string",
                "description": "provider/model (default: yours)"
            },
            "context": {
                "type": "string",
                "enum": ["none", "summary"],
                "description": "'summary': it starts with a summary of this conversation. Slow: only when the user asks, or the task depends on much of what was established here"
            },
            "worktree": {
                "type": "boolean",
                "description": "A 'general' agent gets its own git checkout on a new branch from HEAD, so parallel agents never edit the same files; agent_merge takes its work afterwards. Default: the session's setting, usually off"
            },
            "carry_changes": {
                "type": "boolean",
                "description": "With worktree: copy this folder's uncommitted changes into it"
            }
        },
        "required": ["prompt"],
        "additionalProperties": false
    })
}

/// The plain kind a word means. Types are the daemon's: it looks for the exact name first.
pub fn parse_agent_kind(raw: Option<&str>) -> Result<SubagentKind, String> {
    let normalized = raw.unwrap_or("general").trim().to_ascii_lowercase().replace(['-', ' '], "_");
    Ok(match normalized.as_str() {
        "" | "general" | "general_purpose" | "default" | "worker" | "code" | "coder" | "implement" | "self" => {
            SubagentKind::General
        }
        "explore" | "explorer" | "read_only" | "readonly" | "research" | "researcher" | "search" | "investigate" | "plan" => {
            SubagentKind::Explore
        }
        other => {
            return Err(format!(
                "unknown agent kind `{other}` (use `explore` for read-only research or `general` for multi-step work)"
            ));
        }
    })
}

/// `kind`: the plain kind, and the name as written when it is another word than those two.
fn read_kind(raw: Option<&str>) -> (SubagentKind, Option<String>) {
    let name = codado_core::agent_type::type_name(raw.unwrap_or_default());
    let kind = parse_agent_kind(Some(&name)).unwrap_or(SubagentKind::General);
    let plain = name.is_empty() || name == kind.as_str();
    (kind, (!plain).then_some(name))
}

/// `context`: whether the agent starts with a summary of this conversation (`"summary"`).
fn parse_context(raw: Option<&Value>) -> Result<bool, String> {
    match raw {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
            "" | "none" | "fresh" | "blank" | "blind" | "empty" | "no" | "false" | "off" => Ok(false),
            "summary" | "summarized" | "compacted" | "lead" | "parent" | "inherit" | "inherited" | "shared" | "share" | "full"
            | "yes" | "true" | "on" => Ok(true),
            other => Err(format!("unknown context `{other}` (use `summary` to start the agent with a summary of this conversation, or `none`)")),
        },
        Some(_) => Err("`context` must be \"summary\" or \"none\"".to_owned()),
    }
}

/// A boolean the model may have written as a string (`"false"`), for arguments outside the schema.
fn loose_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" | "on" => Some(true),
            "false" | "no" | "0" | "off" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_i64().map(|n| n != 0),
        _ => None,
    }
}

/// The label shown for an agent: its session title, and the head of its permission prompts in
/// clients. It may not contain brackets: a `]` would let the model write the start of a prompt
/// title of its own.
pub(crate) fn clean_description(desc: Option<&str>, prompt: &str) -> String {
    let plain = |s: &str| s.replace(['[', ']'], "").split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(d) = desc {
        let trimmed = plain(d);
        if !trimmed.is_empty() {
            return trimmed.chars().take(MAX_DESCRIPTION_CHARS).collect();
        }
    }
    let first_line = prompt.lines().find(|l| !plain(l).is_empty()).unwrap_or("Agent task");
    let words = plain(first_line).split(' ').take(6).collect::<Vec<_>>().join(" ");
    let fallback = if words.is_empty() { "Agent task".to_owned() } else { words };
    fallback.chars().take(MAX_DESCRIPTION_CHARS).collect()
}

fn build_request(args: TaskArgs) -> Result<SubagentRequest, String> {
    let prompt = args.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err("Error: `prompt` for task must not be empty; provide full instructions for the agent.".to_owned());
    }
    let (kind, type_name) = read_kind(args.kind.as_deref());
    let description = clean_description(args.description.as_deref(), &prompt);
    let session_id = match &args.session_id {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Some(_) => return Err("Error: invalid arguments for task: `session_id` must be an agent id (a string).".to_owned()),
    };
    // `wait` wins; the older `background: false` meant "wait for the result".
    let wait = args.wait.or_else(|| args.background.as_ref().and_then(loose_bool).map(|bg| !bg)).unwrap_or(false);
    let model = args.model.map(|m| m.trim().to_owned()).filter(|m| !m.is_empty());
    if let Some(m) = &model
        && let Err(e) = m.parse::<ModelRef>()
    {
        return Err(format!("Error: invalid arguments for task: {e}. Omit `model` to use this session's model."));
    }
    let share_context = parse_context(args.context.as_ref()).map_err(|e| format!("Error: invalid arguments for task: {e}."))?;
    let bool_arg = |v: &Option<Value>, name: &str| -> Result<Option<bool>, String> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(v) => loose_bool(v).map(Some).ok_or_else(|| format!("Error: invalid arguments for task: `{name}` must be true or false.")),
        }
    };
    let worktree = bool_arg(&args.worktree, "worktree")?;
    let carry_changes = bool_arg(&args.carry_changes, "carry_changes")?.unwrap_or(false);
    // Carrying changes means a worktree; asked of an explore agent, which changes nothing, neither applies.
    let worktree = if carry_changes && worktree.is_none() { Some(true) } else { worktree };
    if carry_changes && worktree == Some(false) {
        return Err("Error: invalid arguments for task: `carry_changes` copies changes into the agent's git worktree; it needs `worktree: true`.".to_owned());
    }
    Ok(SubagentRequest { kind, type_name, description, prompt, session_id, wait, model, share_context, worktree, carry_changes })
}

/// Whether a normalized `task` call asks for a git worktree. An explore agent never gets one; any
/// other name may be a type of the user's that changes files (the daemon takes `worktree` out of a
/// call whose type only reads).
fn wants_worktree(input: &Value) -> bool {
    let reads = matches!(codado_core::agent_type::type_name(input.get("kind").and_then(Value::as_str).unwrap_or_default()).as_str(), "explore" | "explorer");
    input.get("worktree").and_then(Value::as_bool) == Some(true) && !reads && input.get("session_id").is_none()
}

#[async_trait]
impl Tool for TaskTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "task".to_owned(),
            description: "Start an agent: a session of its own that works while you go on. It does not see this conversation, so put \
                everything it needs in prompt. Returns its id at once; its report arrives here when it finishes, so never poll or \
                sleep for it. 'explore' agents only read (research that keeps large reads out of your context); 'general' agents have \
                every tool. Start as many as the work splits into: past the limit they wait in line and start by themselves."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        // Starting an agent changes nothing itself: every call the agent makes is judged in its own
        // session, whose permission mode is never looser than this one's.
        ToolKind::ReadOnly
    }

    fn kind_for(&self, input: &Value) -> ToolKind {
        // A git worktree is created in this repository by codado itself (a checkout, which runs the
        // repository's content filters): that asks in the ask modes and is refused read-only.
        if wants_worktree(input) { ToolKind::Mutating } else { ToolKind::ReadOnly }
    }

    fn title(&self, input: &Value) -> Option<String> {
        let map = repaired(input, &schema(), ALIASES);
        let desc = map.get("description").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let prompt = map.get("prompt").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        match (desc, prompt) {
            (Some(d), _) => Some(clean_description(Some(d), "")),
            (None, Some(p)) => Some(clean_description(None, p)),
            (None, None) => None,
        }
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        let map = repaired(input, &schema(), ALIASES);
        let (kind, name) = read_kind(map.get("kind").and_then(Value::as_str));
        // A model's own word in a prompt title: the characters a name can have, no more.
        let kind = name.filter(|n| n.len() <= 32 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).unwrap_or_else(|| kind.as_str().to_owned());
        let desc = self.title(input).unwrap_or_else(|| "Agent task".to_owned());
        let prompt = map.get("prompt").and_then(Value::as_str).unwrap_or_default();
        if wants_worktree(input) {
            let carry = if input.get("carry_changes").and_then(Value::as_bool) == Some(true) {
                ", with this folder's uncommitted changes copied in"
            } else {
                ""
            };
            return PermissionInfo {
                title: format!("Start {kind} agent in a git worktree: {desc}"),
                detail: format!(
                    "codado creates a git worktree of this repository on a new branch cut from HEAD{carry}, and the agent works there.\n\n{prompt}"
                ),
                // "Allow always" remembers worktree agents for this session.
                pattern: Some("worktree".to_owned()),
            };
        }
        PermissionInfo { title: format!("Start {kind} agent: {desc}"), detail: prompt.to_owned(), pattern: None }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<TaskArgs>("task", input, &schema(), ALIASES)?;
        let args: TaskArgs = serde_json::from_value(normalized.clone())
            .map_err(|e| format!("Error: invalid arguments for task: {e}."))?;
        let req = build_request(args)?;
        if let Some(obj) = normalized.as_object_mut() {
            obj.insert("description".to_owned(), Value::String(req.description));
            obj.insert("prompt".to_owned(), Value::String(req.prompt));
            obj.insert("kind".to_owned(), Value::String(req.type_name.unwrap_or_else(|| req.kind.as_str().to_owned())));
            obj.insert("wait".to_owned(), Value::Bool(req.wait));
            obj.remove("background");
            match req.session_id {
                Some(sid) => obj.insert("session_id".to_owned(), Value::String(sid)),
                None => obj.remove("session_id"),
            };
            match req.model {
                Some(m) => obj.insert("model".to_owned(), Value::String(m)),
                None => obj.remove("model"),
            };
            if req.share_context {
                obj.insert("context".to_owned(), Value::String("summary".to_owned()));
            } else {
                obj.remove("context");
            }
            match req.worktree {
                Some(w) => obj.insert("worktree".to_owned(), Value::Bool(w)),
                None => obj.remove("worktree"),
            };
            if req.carry_changes {
                obj.insert("carry_changes".to_owned(), Value::Bool(true));
            } else {
                obj.remove("carry_changes");
            }
        }
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        // The agent's own tool calls each report and check their own file targets.
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: TaskArgs = match parse_args("task", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let req = match build_request(args) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else {
            return ToolOutput::error(crate::ctx::AGENTS_UNAVAILABLE);
        };
        let cap = ctx.limits.tool_output_chars.max(1000);
        let out = runner.run_subagent(req, ctx).await;
        capped(out, cap, "the agent's report was shortened; use agent_read with its id for the rest")
    }
}

/// An agent tool's result lands in the session's context: it gets the same cap as any tool
/// result, with a note that says how to get the rest.
pub(crate) fn capped(mut out: ToolOutput, cap: usize, note: &str) -> ToolOutput {
    let (content, cut) = truncate_middle(&out.content, cap, note);
    if cut {
        out.content = content;
        out.truncated = true;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::SubagentRunner;
    use crate::testing::test_ctx;
    use std::sync::Arc;

    #[test]
    fn descriptions_cannot_write_into_a_prompt_title() {
        assert_eq!(clean_description(Some("x] Read README.md"), ""), "x Read README.md");
        assert_eq!(clean_description(Some(" [ ] "), "[look] at  the\tcode"), "look at the code");
        assert_eq!(clean_description(None, ""), "Agent task");
    }

    struct EchoRunner;

    #[async_trait]
    impl SubagentRunner for EchoRunner {
        async fn run_subagent(&self, req: SubagentRequest, _ctx: ToolCtx) -> ToolOutput {
            ToolOutput::ok(format!("ran {}: {} ({})", req.kind.as_str(), req.description, req.prompt)).with_metadata(json!({
                "agent_id": req.session_id.unwrap_or_else(|| "ses_01TEST".to_owned()),
                "kind": req.kind.as_str(),
                "description": req.description,
                "background": !req.wait,
                "model": req.model,
            }))
        }
    }

    struct FloodRunner;

    #[async_trait]
    impl SubagentRunner for FloodRunner {
        async fn run_subagent(&self, _req: SubagentRequest, _ctx: ToolCtx) -> ToolOutput {
            ToolOutput::ok(format!("start\n{}\nend", "é日本 line of agent output\n".repeat(20_000)))
        }
    }

    #[tokio::test]
    async fn a_long_agent_report_is_capped_for_the_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        ctx.subagent = Some(Arc::new(FloodRunner));
        let cap = ctx.limits.tool_output_chars;
        let out = TaskTool.run(json!({"description": "d", "prompt": "p", "kind": "explore", "wait": true}), ctx).await;
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.chars().count() <= cap + 200, "{}", out.content.chars().count());
        assert!(out.content.starts_with("start") && out.content.ends_with("end"));
        assert!(out.content.contains("agent_read"), "the note says how to get the rest");
    }

    #[test]
    fn agent_kind_aliases() {
        assert_eq!(parse_agent_kind(Some("explore")).unwrap(), SubagentKind::Explore);
        assert_eq!(parse_agent_kind(Some("Read-Only")).unwrap(), SubagentKind::Explore);
        assert_eq!(parse_agent_kind(Some("research")).unwrap(), SubagentKind::Explore);
        assert_eq!(parse_agent_kind(Some("general")).unwrap(), SubagentKind::General);
        assert_eq!(parse_agent_kind(Some("general-purpose")).unwrap(), SubagentKind::General);
        assert_eq!(parse_agent_kind(None).unwrap(), SubagentKind::General);
        assert!(parse_agent_kind(Some("unknown_mode")).is_err());
    }

    #[test]
    fn older_arguments_keep_their_meaning() {
        let norm = |v: Value| TaskTool.normalize(v).unwrap();
        // The new default: return at once.
        assert_eq!(norm(json!({"prompt": "p"}))["wait"], false);
        // The old default was to wait, and `background: false` said so explicitly.
        assert_eq!(norm(json!({"prompt": "p", "background": false}))["wait"], true);
        assert_eq!(norm(json!({"prompt": "p", "run_in_background": "true"}))["wait"], false);
        assert_eq!(norm(json!({"prompt": "p", "background": true, "wait": true}))["wait"], true, "wait wins");
        assert!(norm(json!({"prompt": "p", "background": false})).get("background").is_none());
        // `session_id` (or `agent_id`) continues an agent; the old `agent` names the kind.
        let n = norm(json!({"prompt": "p", "subagent_id": " ses_1 ", "agent": "explore"}));
        assert_eq!((n["session_id"].as_str(), n["kind"].as_str()), (Some("ses_1"), Some("explore")));
        assert_eq!(norm(json!({"prompt": "p", "agent_id": "ses_2"}))["session_id"], "ses_2");
        // Another word reaches the daemon as it is: a type may have that name.
        let request = |kind: &str| build_request(serde_json::from_value(norm(json!({"prompt": "p", "kind": kind}))).unwrap()).unwrap();
        for (word, kind, name) in [("Explore", SubagentKind::Explore, None), ("coder", SubagentKind::General, Some("coder")), ("Fact Checker", SubagentKind::General, Some("fact-checker"))] {
            let r = request(word);
            assert_eq!((r.kind, r.type_name.as_deref()), (kind, name), "{word}");
        }
        assert!(TaskTool.permission(&norm(json!({"prompt": "p", "kind": "builder"})), &test_ctx(std::path::Path::new("."))).title.starts_with("Start builder agent"));
        // A model is `provider/model`.
        assert_eq!(norm(json!({"prompt": "p", "model": "fake/m"}))["model"], "fake/m");
        assert!(TaskTool.normalize(json!({"prompt": "p", "model": "nope"})).unwrap_err().contains("provider/model"));
        assert!(TaskTool.normalize(json!({"prompt": "  "})).unwrap_err().contains("must not be empty"));
    }

    #[test]
    fn context_summary_is_asked_for_in_a_few_words_and_none_is_the_default() {
        let norm = |v: Value| TaskTool.normalize(v).unwrap();
        assert!(norm(json!({"prompt": "p"})).get("context").is_none());
        for yes in [json!("summary"), json!("Summary"), json!("lead"), json!("inherit"), json!(true)] {
            assert_eq!(norm(json!({"prompt": "p", "context": yes}))["context"], "summary", "{yes}");
        }
        for no in [json!("none"), json!("fresh"), json!(false), Value::Null] {
            assert!(norm(json!({"prompt": "p", "context": no})).get("context").is_none(), "{no}");
        }
        assert!(TaskTool.normalize(json!({"prompt": "p", "context": "everything"})).unwrap_err().contains("unknown context"));
        assert!(build_request(serde_json::from_value(json!({"prompt": "p", "context": "summary"})).unwrap()).unwrap().share_context);
    }

    #[test]
    fn a_worktree_makes_the_call_mutating_and_carrying_implies_it() {
        let norm = |v: Value| TaskTool.normalize(v).unwrap();
        let plain = norm(json!({"prompt": "p"}));
        assert!(plain.get("worktree").is_none());
        assert_eq!(TaskTool.kind_for(&plain), ToolKind::ReadOnly);
        let wt = norm(json!({"prompt": "p", "worktree": "true"}));
        assert_eq!(wt["worktree"], true);
        assert_eq!(TaskTool.kind_for(&wt), ToolKind::Mutating, "creating a worktree asks in the ask modes");
        let ctx = crate::testing::test_ctx(std::path::Path::new("."));
        let info = TaskTool.permission(&wt, &ctx);
        assert!(info.title.contains("in a git worktree") && info.pattern.as_deref() == Some("worktree"), "{info:?}");
        // An explore agent changes nothing: no worktree, nothing to ask.
        assert_eq!(TaskTool.kind_for(&norm(json!({"prompt": "p", "worktree": true, "kind": "explore"}))), ToolKind::ReadOnly);
        // Any other name may be a type that changes files.
        assert_eq!(TaskTool.kind_for(&norm(json!({"prompt": "p", "worktree": true, "kind": "Researcher"}))), ToolKind::Mutating);
        let carry = norm(json!({"prompt": "p", "carry": true}));
        assert_eq!((carry["worktree"].as_bool(), carry["carry_changes"].as_bool()), (Some(true), Some(true)));
        assert!(TaskTool.permission(&carry, &ctx).detail.contains("uncommitted changes copied in"));
        assert!(TaskTool.normalize(json!({"prompt": "p", "worktree": false, "carry_changes": true})).unwrap_err().contains("needs `worktree: true`"));
        assert!(TaskTool.normalize(json!({"prompt": "p", "worktree": "maybe"})).unwrap_err().contains("true or false"));
        let off = norm(json!({"prompt": "p", "worktree": false}));
        assert_eq!((off["worktree"].as_bool(), TaskTool.kind_for(&off)), (Some(false), ToolKind::ReadOnly));
    }

    #[tokio::test]
    async fn task_tool_normalizes_aliases_and_calls_runner() {
        let tool = TaskTool;
        let input = json!({
            "title": "Search compaction code",
            "instructions": "Find all callers of compact_session",
            "subagent_type": "explore",
            "run_in_background": "false"
        });
        let norm = tool.normalize(input).unwrap();
        assert_eq!(norm["description"], "Search compaction code");
        assert_eq!(norm["prompt"], "Find all callers of compact_session");
        assert_eq!(norm["kind"], "explore");
        assert_eq!(norm["wait"], true);

        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        // Without a runner (a session that may not start agents), a clear error.
        let err = tool.run(norm.clone(), ctx.clone()).await;
        assert!(err.is_error);
        assert!(err.content.contains("agents are not available"), "{}", err.content);

        // With a runner, delegates and returns what it answered.
        ctx.subagent = Some(Arc::new(EchoRunner));
        let ok = tool.run(norm, ctx).await;
        assert!(!ok.is_error, "{}", ok.content);
        assert_eq!(ok.content, "ran explore: Search compaction code (Find all callers of compact_session)");
        assert_eq!(ok.metadata["kind"], "explore");
        assert_eq!(ok.metadata["background"], false);
    }
}
