//! The tools a session uses on the agents it started with `task` (see `docs/SUBAGENTS_PLAN.md`):
//! `agent_read` (progress, transcript, report), `agent_send` (more instructions, or continue a
//! finished agent), `agent_wait` (wait for agents; a message from the user ends the wait early)
//! and `agent_stop`. Each one reaches the daemon through [`crate::SubagentRunner`]; the daemon
//! refuses an agent that is not the calling session's own.
//!
//! All four are read-only for the permission layer: they change no file themselves, and whatever
//! an agent does is judged in its own session, whose mode is never looser than its parent's.

use crate::args::{normalize_args, parse_args, repaired};
use crate::ctx::{
    AGENTS_UNAVAILABLE, AgentBoardRequest, AgentManageAction, AgentManageRequest, AgentMergeRequest, AgentReadRequest, AgentSendRequest,
    AgentTargets, AgentWaitRequest, WaitUntil,
};
use codado_core::protocol::WorktreeAction;
use crate::task::capped;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

/// Every tool that starts or manages agents, `task` included: sessions that may not start agents
/// (an `explore` agent, an agent at `limits.max_agent_depth`) get none of them.
pub const AGENT_TOOL_NAMES: [&str; 9] =
    ["task", "agent_read", "agent_send", "agent_wait", "agent_stop", "agent_manage", "agent_delete", "agent_merge", "agent_board"];

/// The agent tools other than `task`, in registration order.
pub(crate) fn agent_tools() -> Vec<std::sync::Arc<dyn Tool>> {
    vec![
        std::sync::Arc::new(AgentReadTool),
        std::sync::Arc::new(AgentSendTool),
        std::sync::Arc::new(AgentWaitTool),
        std::sync::Arc::new(AgentStopTool),
        std::sync::Arc::new(AgentManageTool),
        std::sync::Arc::new(AgentDeleteTool),
        std::sync::Arc::new(AgentMergeTool),
        std::sync::Arc::new(AgentBoardTool),
    ]
}

/// Messages `agent_read` shows by default, and at most.
pub(crate) const READ_DEFAULT_LIMIT: usize = 20;
const READ_MAX_LIMIT: usize = 100;
/// `agent_wait` timeout by default, and at most (seconds).
pub(crate) const WAIT_DEFAULT_SECS: u64 = 600;
pub(crate) const WAIT_MAX_SECS: u64 = 1800;

const ID_ALIASES: &[(&str, &str)] = &[("id", "agent_id"), ("agent", "agent_id"), ("session_id", "agent_id"), ("subagent_id", "agent_id")];

fn id_title(input: &Value, schema: &Value, aliases: &[(&str, &str)]) -> Option<String> {
    let map = repaired(input, schema, aliases);
    map.get("agent_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn permission(title: String) -> PermissionInfo {
    PermissionInfo { title, detail: String::new(), pattern: None }
}

/// The agent id as the daemon expects it: trimmed, and not empty.
fn agent_id(raw: &str, tool: &str) -> Result<String, String> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(format!("Error: `agent_id` for {tool} must not be empty; use the id `task` returned (agent_read lists them)."));
    }
    Ok(id.to_owned())
}

// ---- targets of agent_manage and agent_delete -----------------------------------------------

/// The most agents one `agent_manage` or `agent_delete` call may name (`all` has no limit).
const MAX_TARGETS: usize = 1_000;

/// The arguments naming agents: one, several, or every finished one.
#[derive(Deserialize)]
struct TargetArgs {
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    agent_ids: Option<Value>,
    #[serde(default)]
    all: Option<Value>,
}

const TARGET_ALIASES: &[(&str, &str)] = &[
    ("id", "agent_id"),
    ("agent", "agent_id"),
    ("session_id", "agent_id"),
    ("subagent_id", "agent_id"),
    ("ids", "agent_ids"),
    ("agents", "agent_ids"),
    ("session_ids", "agent_ids"),
    ("subagent_ids", "agent_ids"),
];

fn target_properties() -> serde_json::Map<String, Value> {
    let v = json!({
        "agent_id": { "type": "string", "description": "One of your own agents (its id from task)" },
        "agent_ids": { "type": "array", "items": { "type": "string" }, "description": "Several of your own agents at once" },
        "all": {
            "type": "string",
            "enum": ["finished"],
            "description": "'finished': every agent you (or your agents) started that has finished. Never this session itself; agents still running, or with a running agent below them, are left alone"
        }
    });
    v.as_object().cloned().unwrap_or_default()
}

/// `true`, `"finished"` and its spellings ask for every finished agent; `false`/`null` for none.
fn wants_all(v: &Value) -> Result<bool, String> {
    match v {
        Value::Null | Value::Bool(false) => Ok(false),
        Value::Bool(true) => Ok(true),
        Value::String(s) => match s.trim().to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
            "" | "none" | "false" | "no" => Ok(false),
            "finished" | "all" | "all_finished" | "done" | "idle" | "ended" | "true" | "yes" => Ok(true),
            other => Err(format!("unknown value `{other}` for all (use \"finished\")")),
        },
        _ => Err("`all` must be \"finished\"".to_owned()),
    }
}

/// The agents a call names, as the runner gets them. `agent_id` and `agent_ids` combine (in order,
/// without repeats); a list may also come as one comma-separated string.
fn targets_of(args: TargetArgs, tool: &str) -> Result<AgentTargets, String> {
    let invalid = |e: String| format!("Error: invalid arguments for {tool}: {e}.");
    let all = match &args.all {
        Some(v) => wants_all(v).map_err(invalid)?,
        None => false,
    };
    let mut ids: Vec<String> = Vec::new();
    let mut add = |raw: &str| {
        let id = raw.trim();
        if !id.is_empty() && !ids.iter().any(|x| x == id) {
            ids.push(id.to_owned());
        }
    };
    if let Some(id) = &args.agent_id {
        add(id);
    }
    match &args.agent_ids {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::String(s) => add(s),
                    _ => return Err(invalid("`agent_ids` must be a list of agent ids (strings)".to_owned())),
                }
            }
        }
        Some(Value::String(s)) => s.split([',', ' ', '\n', '\t']).for_each(&mut add),
        Some(_) => return Err(invalid("`agent_ids` must be a list of agent ids".to_owned())),
    }
    match (all, ids.is_empty()) {
        (true, false) => Err(invalid("give agent_ids or all, not both".to_owned())),
        (true, true) => Ok(AgentTargets::AllFinished),
        (false, true) => Err(format!(
            "Error: {tool} needs to know which agents: agent_id, agent_ids, or all: \"finished\" (agent_read lists them)."
        )),
        (false, false) if ids.len() > MAX_TARGETS => {
            Err(invalid(format!("{} agents named, at most {MAX_TARGETS} per call (all: \"finished\" has no limit)", ids.len())))
        }
        (false, false) => Ok(AgentTargets::Ids(ids)),
    }
}

/// The canonical spelling of `targets` in normalized arguments.
fn write_targets(obj: &mut serde_json::Map<String, Value>, targets: &AgentTargets) {
    for key in ["agent_id", "agent_ids", "all"] {
        obj.remove(key);
    }
    match targets {
        AgentTargets::AllFinished => {
            obj.insert("all".to_owned(), Value::String("finished".to_owned()));
        }
        AgentTargets::Ids(ids) if ids.len() == 1 => {
            obj.insert("agent_id".to_owned(), Value::String(ids[0].clone()));
        }
        AgentTargets::Ids(ids) => {
            obj.insert("agent_ids".to_owned(), Value::Array(ids.iter().cloned().map(Value::String).collect()));
        }
    }
}

/// How a call's targets read in its title: the id, "3 agents", or "all finished agents".
fn targets_title(targets: &AgentTargets) -> String {
    match targets {
        AgentTargets::AllFinished => "all finished agents".to_owned(),
        AgentTargets::Ids(ids) if ids.len() == 1 => ids[0].clone(),
        AgentTargets::Ids(ids) => format!("{} agents", ids.len()),
    }
}

fn parsed_targets(input: &Value, schema: &Value, aliases: &[(&str, &str)], tool: &str) -> Option<AgentTargets> {
    let map = repaired(input, schema, aliases);
    serde_json::from_value::<TargetArgs>(Value::Object(map)).ok().and_then(|a| targets_of(a, tool).ok())
}

// ---- agent_read ---------------------------------------------------------------------------

pub struct AgentReadTool;

#[derive(Deserialize)]
struct ReadArgs {
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    since: Option<u64>,
    #[serde(default)]
    limit: Option<u64>,
}

const READ_ALIASES: &[(&str, &str)] = &[
    ("id", "agent_id"),
    ("agent", "agent_id"),
    ("session_id", "agent_id"),
    ("subagent_id", "agent_id"),
    ("cursor", "since"),
    ("after", "since"),
    ("max", "limit"),
    ("count", "limit"),
];

fn read_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "agent_id": {
                "type": "string",
                "description": "The agent to read (its id from task). Omit to list every agent of this session"
            },
            "since": {
                "type": "integer",
                "description": "Only messages after this cursor: the `next` value of your previous read of this agent"
            },
            "limit": {
                "type": "integer",
                "default": READ_DEFAULT_LIMIT,
                "description": "At most this many messages (the newest ones)"
            }
        },
        "additionalProperties": false
    })
}

fn read_request(args: ReadArgs) -> Result<AgentReadRequest, String> {
    let agent_id = match args.agent_id.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(id) => Some(id.to_owned()),
    };
    let limit = args.limit.map_or(READ_DEFAULT_LIMIT, |l| usize::try_from(l).unwrap_or(usize::MAX)).clamp(1, READ_MAX_LIMIT);
    Ok(AgentReadRequest { agent_id, since: args.since, limit })
}

#[async_trait]
impl Tool for AgentReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_read".to_owned(),
            description: "Check on the agents in your group: the ones this session started with task and any they \
                started below them. Without agent_id: the whole group, one indented line per agent (status, current \
                tool, tokens, cost, age), yours and teammates' alike. With agent_id (any agent in the group, not only \
                your own): its status and activity, its messages since your last read (pass the `next` cursor as \
                since), and its final report once it has finished. Reading a finished agent's report counts as \
                receiving it."
                .to_owned(),
            parameters: read_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        id_title(input, &read_schema(), READ_ALIASES).or_else(|| Some("all agents".to_owned()))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        permission(format!("Read agent {}", self.title(input).unwrap_or_default()))
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        normalize_args::<ReadArgs>("agent_read", input, &read_schema(), READ_ALIASES)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let req = match parse_args::<ReadArgs>("agent_read", input, &read_schema(), READ_ALIASES).and_then(read_request) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        let cap = ctx.limits.tool_output_chars.max(1000);
        capped(runner.read_agent(req, ctx).await, cap, "shortened; read again with a smaller limit or a later since")
    }
}

// ---- agent_send ---------------------------------------------------------------------------

pub struct AgentSendTool;

#[derive(Deserialize)]
struct SendArgs {
    agent_id: String,
    message: String,
    #[serde(default)]
    delivery: Option<String>,
}

const SEND_ALIASES: &[(&str, &str)] = &[
    ("id", "agent_id"),
    ("agent", "agent_id"),
    ("session_id", "agent_id"),
    ("subagent_id", "agent_id"),
    ("text", "message"),
    ("prompt", "message"),
    ("content", "message"),
    ("instructions", "message"),
];

fn send_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "agent_id": { "type": "string", "description": "The agent (its id from task)" },
            "message": {
                "type": "string",
                "description": "What to tell it: complete instructions (it sees only its own conversation)"
            },
            "delivery": {
                "type": "string",
                "enum": ["steer", "queue"],
                "default": "steer",
                "description": "'steer': delivered into its running turn at the next step; 'queue': after its current turn. A finished agent starts a new turn either way"
            }
        },
        "required": ["agent_id", "message"],
        "additionalProperties": false
    })
}

fn send_request(args: SendArgs) -> Result<AgentSendRequest, String> {
    let agent_id = agent_id(&args.agent_id, "agent_send")?;
    if args.message.trim().is_empty() {
        return Err("Error: `message` for agent_send must not be empty.".to_owned());
    }
    let steer = match args.delivery.as_deref().map(|d| d.trim().to_ascii_lowercase()) {
        None => true,
        Some(d) if d.is_empty() || d == "steer" => true,
        Some(d) if d == "queue" => false,
        Some(d) => return Err(format!("Error: invalid arguments for agent_send: unknown delivery `{d}` (use `steer` or `queue`).")),
    };
    Ok(AgentSendRequest { agent_id, message: args.message, steer })
}

#[async_trait]
impl Tool for AgentSendTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_send".to_owned(),
            description: "Send a message to any agent in your group. To an agent you started (or one below it) it is \
                an instruction: steered into its running turn, or queued for after it; an idle one starts a turn. To \
                any other teammate (ask it for help, hand over work, share a finding) it is a note tagged with who \
                it is from: a running teammate gets it at its next step, an idle one is woken only within its own \
                wake budget, so do not rely on an immediate answer. A teammate's report still goes to its parent: \
                to get an answer back, ask it to message you, or read it with agent_read."
                .to_owned(),
            parameters: send_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        id_title(input, &send_schema(), SEND_ALIASES)
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        let map = repaired(input, &send_schema(), SEND_ALIASES);
        PermissionInfo {
            title: format!("Message agent {}", self.title(input).unwrap_or_default()),
            detail: map.get("message").and_then(Value::as_str).unwrap_or_default().to_owned(),
            pattern: None,
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<SendArgs>("agent_send", input, &send_schema(), SEND_ALIASES)?;
        let args: SendArgs = serde_json::from_value(normalized.clone())
            .map_err(|e| format!("Error: invalid arguments for agent_send: {e}."))?;
        let req = send_request(args)?;
        if let Some(obj) = normalized.as_object_mut() {
            obj.insert("agent_id".to_owned(), Value::String(req.agent_id));
            obj.insert("delivery".to_owned(), Value::String(if req.steer { "steer" } else { "queue" }.to_owned()));
        }
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let req = match parse_args::<SendArgs>("agent_send", input, &send_schema(), SEND_ALIASES).and_then(send_request) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        runner.send_agent(req, ctx).await
    }
}

// ---- agent_wait ---------------------------------------------------------------------------

pub struct AgentWaitTool;

#[derive(Deserialize)]
struct WaitArgs {
    #[serde(default)]
    agent_ids: Option<Value>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

const WAIT_ALIASES: &[(&str, &str)] = &[
    ("ids", "agent_ids"),
    ("agents", "agent_ids"),
    ("agent_id", "agent_ids"),
    ("id", "agent_ids"),
    ("session_ids", "agent_ids"),
    ("mode", "until"),
    ("timeout", "timeout_secs"),
    ("timeout_seconds", "timeout_secs"),
];

fn wait_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "agent_ids": {
                "type": "array",
                "items": { "type": "string" },
                "description": "The agents to wait for (ids from task). Omit for every agent of this session that is running now"
            },
            "until": {
                "type": "string",
                "enum": ["any", "all"],
                "default": "all",
                "description": "'all': return once every one has finished; 'any': as soon as one has"
            },
            "timeout_secs": {
                "type": "integer",
                "default": WAIT_DEFAULT_SECS,
                "description": "Give up waiting after this many seconds (at most 1800); the agents keep running"
            }
        },
        "additionalProperties": false
    })
}

fn wait_request(args: WaitArgs) -> Result<AgentWaitRequest, String> {
    let ids: Vec<String> = match args.agent_ids {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => s.split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
        Some(Value::Array(items)) => {
            let mut ids = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(s) if !s.trim().is_empty() => ids.push(s.trim().to_owned()),
                    _ => return Err("Error: invalid arguments for agent_wait: `agent_ids` must be a list of agent ids (strings).".to_owned()),
                }
            }
            ids
        }
        Some(_) => return Err("Error: invalid arguments for agent_wait: `agent_ids` must be a list of agent ids (strings).".to_owned()),
    };
    let mut seen = std::collections::HashSet::new();
    let agent_ids = ids.into_iter().filter(|id| seen.insert(id.clone())).collect();
    let until = match args.until.as_deref().map(|u| u.trim().to_ascii_lowercase()) {
        None => WaitUntil::All,
        Some(u) if u.is_empty() || u == "all" => WaitUntil::All,
        Some(u) if u == "any" || u == "first" => WaitUntil::Any,
        Some(u) => return Err(format!("Error: invalid arguments for agent_wait: unknown until `{u}` (use `any` or `all`).")),
    };
    let timeout_secs = args.timeout_secs.unwrap_or(WAIT_DEFAULT_SECS).clamp(1, WAIT_MAX_SECS);
    Ok(AgentWaitRequest { agent_ids, until, timeout_secs })
}

#[async_trait]
impl Tool for AgentWaitTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_wait".to_owned(),
            description: "Wait for agents this session started to finish, and get their reports. Returns when the \
                condition is met, on timeout (they keep running), or as soon as the user sends a message (answer \
                the user; your agents keep running). Only wait when you have nothing else to do until they finish."
                .to_owned(),
            parameters: wait_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let map = repaired(input, &wait_schema(), WAIT_ALIASES);
        let ids: Vec<String> = match map.get("agent_ids") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        };
        Some(if ids.is_empty() { "running agents".to_owned() } else { ids.join(", ") })
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        permission(format!("Wait for {}", self.title(input).unwrap_or_default()))
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<WaitArgs>("agent_wait", input, &wait_schema(), WAIT_ALIASES)?;
        let args: WaitArgs = serde_json::from_value(normalized.clone())
            .map_err(|e| format!("Error: invalid arguments for agent_wait: {e}."))?;
        let req = wait_request(args)?;
        if let Some(obj) = normalized.as_object_mut() {
            obj.insert("agent_ids".to_owned(), json!(req.agent_ids));
            obj.insert("until".to_owned(), json!(if req.until == WaitUntil::Any { "any" } else { "all" }));
            obj.insert("timeout_secs".to_owned(), json!(req.timeout_secs));
        }
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let req = match parse_args::<WaitArgs>("agent_wait", input, &wait_schema(), WAIT_ALIASES).and_then(wait_request) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        let cap = ctx.limits.tool_output_chars.max(1000);
        capped(runner.wait_agents(req, ctx).await, cap, "shortened; use agent_read with an agent's id for its full report")
    }
}

// ---- agent_stop ---------------------------------------------------------------------------

pub struct AgentStopTool;

#[derive(Deserialize)]
struct StopArgs {
    agent_id: String,
}

fn stop_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "agent_id": { "type": "string", "description": "The agent to stop (its id from task)" }
        },
        "required": ["agent_id"],
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for AgentStopTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_stop".to_owned(),
            description: "Stop an agent this session started: its running turn ends now and messages queued for it \
                are dropped. Its transcript stays readable with agent_read, and agent_send can continue it later."
                .to_owned(),
            parameters: stop_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        id_title(input, &stop_schema(), ID_ALIASES)
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        permission(format!("Stop agent {}", self.title(input).unwrap_or_default()))
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<StopArgs>("agent_stop", input, &stop_schema(), ID_ALIASES)?;
        let args: StopArgs = serde_json::from_value(normalized.clone())
            .map_err(|e| format!("Error: invalid arguments for agent_stop: {e}."))?;
        let id = agent_id(&args.agent_id, "agent_stop")?;
        if let Some(obj) = normalized.as_object_mut() {
            obj.insert("agent_id".to_owned(), Value::String(id));
        }
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let id = match parse_args::<StopArgs>("agent_stop", input, &stop_schema(), ID_ALIASES).and_then(|a| agent_id(&a.agent_id, "agent_stop")) {
            Ok(id) => id,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        runner.stop_agent(id, ctx).await
    }
}

// ---- agent_manage -------------------------------------------------------------------------

pub struct AgentManageTool;

#[derive(Deserialize)]
struct ManageArgs {
    #[serde(flatten)]
    targets: TargetArgs,
    action: String,
}

const MANAGE_ALIASES: &[(&str, &str)] = &[
    ("id", "agent_id"),
    ("agent", "agent_id"),
    ("session_id", "agent_id"),
    ("subagent_id", "agent_id"),
    ("ids", "agent_ids"),
    ("agents", "agent_ids"),
    ("session_ids", "agent_ids"),
    ("subagent_ids", "agent_ids"),
    ("op", "action"),
    ("operation", "action"),
];

fn manage_schema() -> Value {
    let mut props = target_properties();
    props.insert(
        "action".to_owned(),
        json!({
            "type": "string",
            "enum": ["clear", "compact", "archive", "unarchive"],
            "description": "'clear': its whole conversation leaves its context (the user can restore it), so the next agent_send gives it a fresh start; 'compact': its conversation is summarized to free context (takes a while; at most 20 agents per call); 'archive' / 'unarchive': out of the user's session list, or back"
        }),
    );
    json!({ "type": "object", "properties": props, "required": ["action"], "additionalProperties": false })
}

fn delete_schema() -> Value {
    json!({ "type": "object", "properties": target_properties(), "additionalProperties": false })
}

fn manage_action(raw: &str) -> Result<AgentManageAction, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "clear" | "reset" => Ok(AgentManageAction::Clear),
        "compact" | "summarize" | "summarise" => Ok(AgentManageAction::Compact),
        "archive" => Ok(AgentManageAction::Archive),
        "unarchive" => Ok(AgentManageAction::Unarchive),
        other => Err(format!("Error: invalid arguments for agent_manage: unknown action `{other}` (use clear, compact, archive or unarchive).")),
    }
}

fn manage_request(args: ManageArgs) -> Result<AgentManageRequest, String> {
    let action = manage_action(&args.action)?;
    Ok(AgentManageRequest { targets: targets_of(args.targets, "agent_manage")?, action })
}

#[async_trait]
impl Tool for AgentManageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_manage".to_owned(),
            description: "Tidy up your own agents to reuse them or put them away: clear an agent's context for a fresh \
                task, compact its conversation, or archive it out of the user's session list. Name one (agent_id), \
                several (agent_ids) or every finished one (all: \"finished\") in one call. Only agents you (or your \
                agents) started; running ones are skipped for clear and compact. all: \"finished\" never touches this \
                session itself, leaves running agents (and any agent with a running one below it) alone, and archives \
                only the top of each branch (the agents below go along), so it needs no list of ids. To delete agents \
                for good, use agent_delete."
                .to_owned(),
            parameters: manage_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let map = repaired(input, &manage_schema(), MANAGE_ALIASES);
        let action = map.get("action").and_then(Value::as_str).unwrap_or("manage").trim().to_owned();
        parsed_targets(input, &manage_schema(), MANAGE_ALIASES, "agent_manage").map(|t| format!("{action} {}", targets_title(&t)))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        permission(format!("Agent: {}", self.title(input).unwrap_or_default()))
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<ManageArgs>("agent_manage", input, &manage_schema(), MANAGE_ALIASES)?;
        let args: ManageArgs = serde_json::from_value(normalized.clone())
            .map_err(|e| format!("Error: invalid arguments for agent_manage: {e}."))?;
        let req = manage_request(args)?;
        if let Some(obj) = normalized.as_object_mut() {
            write_targets(obj, &req.targets);
            obj.insert("action".to_owned(), Value::String(req.action.as_str().to_owned()));
        }
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let req = match parse_args::<ManageArgs>("agent_manage", input, &manage_schema(), MANAGE_ALIASES).and_then(manage_request) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        runner.manage_agent(req, ctx).await
    }
}

// ---- agent_delete -------------------------------------------------------------------------

/// Deletes some of the session's own agents for good: one, several, or every finished one. A
/// mutating tool, so it asks the user in every mode but Auto (and is refused in read-only mode).
pub struct AgentDeleteTool;

fn delete_targets(input: Value) -> Result<AgentTargets, String> {
    parse_args::<TargetArgs>("agent_delete", input, &delete_schema(), TARGET_ALIASES).and_then(|a| targets_of(a, "agent_delete"))
}

#[async_trait]
impl Tool for AgentDeleteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_delete".to_owned(),
            description: "Delete your own agents for good: their conversations and any agents below them are erased. \
                One call handles many: name one (agent_id), several (agent_ids), or all: \"finished\" for every agent \
                you (or your agents) started that has finished. all: \"finished\" is all a cleanup needs: it never \
                touches this session itself, leaves running agents (and any agent with a running one below it) alone, \
                and works out the tree itself, deleting the top of each finished branch (which takes the agents below \
                along). So you need no list of ids and no look at codado's files or database, which you must never \
                touch: this tool is how sessions get cleaned up. A named running agent is stopped first. It cannot be \
                undone and asks the user; to put agents away instead, archive them with agent_manage."
                .to_owned(),
            parameters: delete_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        parsed_targets(input, &delete_schema(), TARGET_ALIASES, "agent_delete").map(|t| targets_title(&t))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        match parsed_targets(input, &delete_schema(), TARGET_ALIASES, "agent_delete") {
            Some(AgentTargets::AllFinished) => PermissionInfo {
                title: "Delete all your finished agents for good".to_owned(),
                detail: "Every agent this session (or its agents) started that has finished, with its conversation. \
                    Running agents are left alone."
                    .to_owned(),
                pattern: None,
            },
            Some(AgentTargets::Ids(ids)) if ids.len() > 1 => PermissionInfo {
                title: format!("Delete {} agents for good", ids.len()),
                detail: ids.join("\n"),
                pattern: None,
            },
            other => permission(format!(
                "Delete agent {} for good",
                other.map(|t| targets_title(&t)).unwrap_or_default()
            )),
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<TargetArgs>("agent_delete", input, &delete_schema(), TARGET_ALIASES)?;
        let args: TargetArgs = serde_json::from_value(normalized.clone())
            .map_err(|e| format!("Error: invalid arguments for agent_delete: {e}."))?;
        let targets = targets_of(args, "agent_delete")?;
        if let Some(obj) = normalized.as_object_mut() {
            write_targets(obj, &targets);
        }
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let targets = match delete_targets(input) {
            Ok(t) => t,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        runner.delete_agent(targets, ctx).await
    }
}

// ---- agent_merge --------------------------------------------------------------------------

/// Takes an agent's git worktree: merges its branch into this checkout, keeps it, or discards it.
/// Merging and discarding change this session's files or lose work, so the tool is mutating: it
/// asks in the ask modes, runs in `auto`, and is refused read-only.
pub struct AgentMergeTool;

#[derive(Deserialize)]
struct MergeArgs {
    agent_id: String,
    #[serde(default)]
    action: Option<String>,
}

const MERGE_ALIASES: &[(&str, &str)] = &[
    ("id", "agent_id"),
    ("agent", "agent_id"),
    ("session_id", "agent_id"),
    ("subagent_id", "agent_id"),
    ("op", "action"),
    ("operation", "action"),
];

fn merge_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "agent_id": { "type": "string", "description": "The agent whose worktree to take (its id from task)" },
            "action": {
                "type": "string",
                "enum": ["merge", "keep", "discard"],
                "default": "merge",
                "description": "'merge': its branch is merged into this checkout (its uncommitted work is committed on the branch first); a conflict is reported and undone, never resolved. 'keep': leave the branch for the user. 'discard': remove the worktree and delete the branch (the work is lost)"
            }
        },
        "required": ["agent_id"],
        "additionalProperties": false
    })
}

fn merge_action(raw: Option<&str>) -> Result<WorktreeAction, String> {
    match raw.unwrap_or("merge").trim().to_ascii_lowercase().as_str() {
        "" | "merge" | "accept" | "apply" | "take" => Ok(WorktreeAction::Merge),
        "keep" | "leave" | "later" => Ok(WorktreeAction::Keep),
        "discard" | "drop" | "reject" | "delete" | "remove" => Ok(WorktreeAction::Discard),
        other => Err(format!("Error: invalid arguments for agent_merge: unknown action `{other}` (use merge, keep or discard).")),
    }
}

fn merge_request(args: MergeArgs) -> Result<AgentMergeRequest, String> {
    Ok(AgentMergeRequest { agent_id: agent_id(&args.agent_id, "agent_merge")?, action: merge_action(args.action.as_deref())? })
}

#[async_trait]
impl Tool for AgentMergeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_merge".to_owned(),
            description: "Take the work of an agent that ran in its own git worktree (task with worktree: true): 'merge' \
                merges its branch into this checkout (the default), 'keep' leaves the branch for the user, 'discard' \
                removes the worktree and deletes the branch. Look at its report first (the branch and what it changed). \
                A merge with conflicts is undone and the conflicting files are listed: ask the agent (agent_send) to \
                merge this branch into its own and resolve them in its worktree, then merge again. Uncommitted changes \
                of yours in the files it touches block a merge until they are committed or stashed."
                .to_owned(),
            parameters: merge_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        let map = repaired(input, &merge_schema(), MERGE_ALIASES);
        let id = map.get("agent_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?;
        let action = merge_action(map.get("action").and_then(Value::as_str)).map(WorktreeAction::as_str).unwrap_or("merge");
        Some(format!("{action} {id}"))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        let map = repaired(input, &merge_schema(), MERGE_ALIASES);
        let id = map.get("agent_id").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
        match merge_action(map.get("action").and_then(Value::as_str)) {
            Ok(WorktreeAction::Merge) => PermissionInfo {
                title: format!("Merge agent {id}'s branch into this checkout"),
                detail: "codado commits the agent's uncommitted work on its branch, then merges the branch into the branch \
                    checked out here. A conflict is undone and reported, and a branch that changes files outside the \
                    agent's folder is not merged (the files are named). Its report lists what it changed."
                    .to_owned(),
                pattern: Some("merge".to_owned()),
            },
            Ok(WorktreeAction::Keep) => PermissionInfo {
                title: format!("Keep agent {id}'s branch for later"),
                detail: String::new(),
                pattern: Some("keep".to_owned()),
            },
            _ => PermissionInfo {
                title: format!("Discard agent {id}'s worktree and branch"),
                detail: "Its work is lost.".to_owned(),
                pattern: None,
            },
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let mut normalized = normalize_args::<MergeArgs>("agent_merge", input, &merge_schema(), MERGE_ALIASES)?;
        let args: MergeArgs = serde_json::from_value(normalized.clone()).map_err(|e| format!("Error: invalid arguments for agent_merge: {e}."))?;
        let req = merge_request(args)?;
        if let Some(obj) = normalized.as_object_mut() {
            obj.insert("agent_id".to_owned(), Value::String(req.agent_id));
            obj.insert("action".to_owned(), Value::String(req.action.as_str().to_owned()));
        }
        Ok(normalized)
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        // Git changes the checkout itself; what it touches is decided by the merge.
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let req = match parse_args::<MergeArgs>("agent_merge", input, &merge_schema(), MERGE_ALIASES).and_then(merge_request) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        runner.merge_agent(req, ctx).await
    }
}

// ---- agent_board --------------------------------------------------------------------------

/// The group's shared board: every member reads it and posts on it (broadcast coordination).
pub struct AgentBoardTool;

/// The longest post, in characters.
pub(crate) const BOARD_POST_MAX_CHARS: usize = 4_000;
/// Posts `agent_board` shows by default, and at most.
const BOARD_DEFAULT_LIMIT: usize = 30;
const BOARD_MAX_LIMIT: usize = 200;

#[derive(Deserialize)]
struct BoardArgs {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    since: Option<u64>,
    #[serde(default)]
    limit: Option<u64>,
}

const BOARD_ALIASES: &[(&str, &str)] = &[
    ("op", "action"),
    ("operation", "action"),
    ("message", "text"),
    ("post", "text"),
    ("note", "text"),
    ("content", "text"),
    ("after", "since"),
    ("cursor", "since"),
    ("max", "limit"),
];

fn board_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["read", "post"],
                "description": "'read' (the default without text) shows the latest posts; 'post' (the default with text) adds text for every member of your group"
            },
            "text": { "type": "string", "description": "What to post: a finding, a decision, who works on what, a question for everyone (at most 4000 characters)" },
            "since": { "type": "integer", "minimum": 0, "description": "Read only posts after this number (the last one you saw)" },
            "limit": { "type": "integer", "minimum": 1, "maximum": BOARD_MAX_LIMIT, "default": BOARD_DEFAULT_LIMIT, "description": "At most this many posts, the latest" }
        },
        "additionalProperties": false
    })
}

fn board_request(args: BoardArgs) -> Result<AgentBoardRequest, String> {
    let text = args.text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    let action = args.action.as_deref().map(|a| a.trim().to_ascii_lowercase());
    let post = match action.as_deref() {
        None | Some("") => text.is_some(),
        Some("post" | "write" | "append" | "add" | "publish") => true,
        Some("read" | "list" | "show" | "get") => false,
        Some(other) => return Err(format!("Error: invalid arguments for agent_board: unknown action `{other}` (use read or post).")),
    };
    if post {
        let Some(text) = text else { return Err("Error: invalid arguments for agent_board: `text` to post must not be empty.".to_owned()) };
        let n = text.chars().count();
        if n > BOARD_POST_MAX_CHARS {
            return Err(format!(
                "Error: invalid arguments for agent_board: a post holds at most {BOARD_POST_MAX_CHARS} characters ({n} given). Post the gist and put the rest in a file."
            ));
        }
        return Ok(AgentBoardRequest::Post { text });
    }
    let limit = args.limit.map_or(BOARD_DEFAULT_LIMIT, |l| (l as usize).clamp(1, BOARD_MAX_LIMIT));
    Ok(AgentBoardRequest::Read { since: args.since, limit })
}

#[async_trait]
impl Tool for AgentBoardTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "agent_board".to_owned(),
            description: "The board your agent group shares (the lead session, its agents and theirs): read the latest \
                posts, or post a short note every member can read: a finding others need, a decision, who works on what, \
                files to stay away from. Posts are kept for the group; nobody is woken by them (message a teammate with \
                agent_send for that). Read before starting work that others may be doing."
                .to_owned(),
            parameters: board_schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let map = repaired(input, &board_schema(), BOARD_ALIASES);
        let args: BoardArgs = serde_json::from_value(Value::Object(map)).ok()?;
        match board_request(args).ok()? {
            AgentBoardRequest::Post { text } => Some(format!("post: {}", text.split_whitespace().take(10).collect::<Vec<_>>().join(" "))),
            AgentBoardRequest::Read { .. } => Some("read".to_owned()),
        }
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        permission(format!("Board: {}", self.title(input).unwrap_or_default()))
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let normalized = normalize_args::<BoardArgs>("agent_board", input, &board_schema(), BOARD_ALIASES)?;
        let args: BoardArgs = serde_json::from_value(normalized.clone()).map_err(|e| format!("Error: invalid arguments for agent_board: {e}."))?;
        Ok(match board_request(args)? {
            AgentBoardRequest::Post { text } => json!({ "action": "post", "text": text }),
            AgentBoardRequest::Read { since, limit } => {
                let mut v = json!({ "action": "read", "limit": limit });
                if let Some(s) = since {
                    v["since"] = json!(s);
                }
                v
            }
        })
    }

    fn target_paths(&self, _input: &Value, _ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let req = match parse_args::<BoardArgs>("agent_board", input, &board_schema(), BOARD_ALIASES).and_then(board_request) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(runner) = ctx.subagent.clone() else { return ToolOutput::error(AGENTS_UNAVAILABLE) };
        let cap = ctx.limits.tool_output_chars.max(1000);
        capped(runner.board(req, ctx).await, cap, "shortened; read again with since to see the rest")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::{SubagentRequest, SubagentRunner};
    use crate::testing::test_ctx;
    use std::sync::{Arc, Mutex};

    /// Records what each tool asked the runner for.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    #[async_trait]
    impl SubagentRunner for Recorder {
        async fn run_subagent(&self, _req: SubagentRequest, _ctx: ToolCtx) -> ToolOutput {
            ToolOutput::ok("started")
        }
        async fn read_agent(&self, req: AgentReadRequest, _ctx: ToolCtx) -> ToolOutput {
            self.0.lock().unwrap().push(format!("read {:?} {:?} {}", req.agent_id, req.since, req.limit));
            ToolOutput::ok("read")
        }
        async fn send_agent(&self, req: AgentSendRequest, _ctx: ToolCtx) -> ToolOutput {
            self.0.lock().unwrap().push(format!("send {} {} {}", req.agent_id, req.message, req.steer));
            ToolOutput::ok("sent")
        }
        async fn wait_agents(&self, req: AgentWaitRequest, _ctx: ToolCtx) -> ToolOutput {
            self.0.lock().unwrap().push(format!("wait {:?} {:?} {}", req.agent_ids, req.until, req.timeout_secs));
            ToolOutput::ok("waited")
        }
        async fn stop_agent(&self, agent_id: String, _ctx: ToolCtx) -> ToolOutput {
            self.0.lock().unwrap().push(format!("stop {agent_id}"));
            ToolOutput::ok("stopped")
        }
        async fn manage_agent(&self, req: AgentManageRequest, _ctx: ToolCtx) -> ToolOutput {
            self.0.lock().unwrap().push(format!("manage {:?} {}", req.targets, req.action.as_str()));
            ToolOutput::ok("managed")
        }
        async fn delete_agent(&self, targets: AgentTargets, _ctx: ToolCtx) -> ToolOutput {
            self.0.lock().unwrap().push(format!("delete {targets:?}"));
            ToolOutput::ok("deleted")
        }
    }

    #[tokio::test]
    async fn each_tool_normalizes_and_reaches_the_runner() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = test_ctx(dir.path());
        let rec = Arc::new(Recorder::default());
        ctx.subagent = Some(rec.clone());
        let calls: Vec<(&dyn Tool, Value, &str)> = vec![
            (&AgentReadTool, json!({}), "read"),
            (&AgentReadTool, json!({"id": " ses_1 ", "cursor": "4", "limit": 1000}), "read"),
            (&AgentSendTool, json!({"agent": "ses_1", "text": "go on"}), "sent"),
            (&AgentSendTool, json!({"agent_id": "ses_1", "message": "later", "delivery": "QUEUE"}), "sent"),
            (&AgentWaitTool, json!({}), "waited"),
            (&AgentWaitTool, json!({"agent_id": "ses_1", "until": "any", "timeout": 99_999}), "waited"),
            (&AgentWaitTool, json!({"agent_ids": ["ses_1", "ses_2", "ses_1"], "timeout_secs": 5}), "waited"),
            (&AgentStopTool, json!({"id": "ses_1"}), "stopped"),
            (&AgentManageTool, json!({"agent": " ses_1 ", "op": "Reset"}), "managed"),
            (&AgentManageTool, json!({"agent_id": "ses_1", "action": "archive"}), "managed"),
            (&AgentDeleteTool, json!({"agent_id": "ses_2"}), "deleted"),
            (&AgentDeleteTool, json!({"agent_ids": ["ses_2", " ses_3 ", "ses_2"], "agent_id": "ses_1"}), "deleted"),
            (&AgentDeleteTool, json!({"ids": "ses_4, ses_5"}), "deleted"),
            (&AgentDeleteTool, json!({"all": "finished"}), "deleted"),
            (&AgentManageTool, json!({"all": true, "action": "archive"}), "managed"),
        ];
        for (tool, input, answer) in calls {
            let normalized = tool.normalize(input).unwrap();
            assert_eq!(tool.run(normalized, ctx.clone()).await.content, answer);
        }
        assert_eq!(
            *rec.0.lock().unwrap(),
            vec![
                "read None None 20",
                "read Some(\"ses_1\") Some(4) 100",
                "send ses_1 go on true",
                "send ses_1 later false",
                "wait [] All 600",
                "wait [\"ses_1\"] Any 1800",
                "wait [\"ses_1\", \"ses_2\"] All 5",
                "stop ses_1",
                "manage Ids([\"ses_1\"]) clear",
                "manage Ids([\"ses_1\"]) archive",
                "delete Ids([\"ses_2\"])",
                "delete Ids([\"ses_1\", \"ses_2\", \"ses_3\"])",
                "delete Ids([\"ses_4\", \"ses_5\"])",
                "delete AllFinished",
                "manage AllFinished archive",
            ]
        );
    }

    #[test]
    fn the_cleanup_tools_say_they_need_no_ids_and_never_touch_the_caller() {
        // A model that doubts the tool inspects codado's database instead (seen with DeepSeek): the
        // descriptions answer the doubts it voiced.
        let delete = AgentDeleteTool.spec().description;
        for phrase in ["never touches this session itself", "running agents", "top of each finished branch", "no list of ids", "codado's files or database"] {
            assert!(delete.contains(phrase), "agent_delete: {phrase}");
        }
        let manage = AgentManageTool.spec().description;
        for phrase in ["never touches this session itself", "top of each branch", "no list of ids"] {
            assert!(manage.contains(phrase), "agent_manage: {phrase}");
        }
        assert!(delete_schema()["properties"]["all"]["description"].as_str().unwrap().contains("Never this session itself"));
    }

    #[tokio::test]
    async fn bad_arguments_and_missing_runner_are_explained() {
        assert!(AgentSendTool.normalize(json!({"agent_id": "ses_1", "message": "  "})).unwrap_err().contains("must not be empty"));
        assert!(AgentSendTool.normalize(json!({"agent_id": "ses_1", "message": "x", "delivery": "now"})).unwrap_err().contains("steer"));
        assert!(AgentStopTool.normalize(json!({"agent_id": " "})).unwrap_err().contains("must not be empty"));
        assert!(AgentWaitTool.normalize(json!({"until": "some"})).unwrap_err().contains("any"));
        assert!(AgentWaitTool.normalize(json!({"agent_ids": 5})).unwrap_err().contains("agent ids"));
        assert!(AgentManageTool.normalize(json!({"agent_id": "ses_1", "action": "explode"})).unwrap_err().contains("unknown action"));
        assert!(AgentDeleteTool.normalize(json!({"agent_id": "  "})).unwrap_err().contains("which agents"));
        assert!(AgentDeleteTool.normalize(json!({"agent_ids": ["a"], "all": "finished"})).unwrap_err().contains("not both"));
        assert!(AgentDeleteTool.normalize(json!({"all": "everything"})).unwrap_err().contains("unknown value"));
        let many: Vec<String> = (0..1_001).map(|i| format!("ses_{i}")).collect();
        assert!(AgentDeleteTool.normalize(json!({"agent_ids": many})).unwrap_err().contains("at most 1000"));
        // The canonical spelling, and what the user is asked.
        assert_eq!(AgentDeleteTool.normalize(json!({"agents": ["a", "b"]})).unwrap(), json!({"agent_ids": ["a", "b"]}));
        assert_eq!(AgentDeleteTool.normalize(json!({"all": true})).unwrap(), json!({"all": "finished"}));
        let ctx0 = test_ctx(std::path::Path::new("."));
        assert_eq!(AgentDeleteTool.permission(&json!({"agent_ids": ["a", "b", "c"]}), &ctx0).title, "Delete 3 agents for good");
        assert_eq!(AgentDeleteTool.permission(&json!({"all": "finished"}), &ctx0).title, "Delete all your finished agents for good");
        assert_eq!(AgentDeleteTool.permission(&json!({"agent_id": "a"}), &ctx0).title, "Delete agent a for good");
        assert_eq!(AgentManageTool.title(&json!({"all": "finished", "action": "archive"})).as_deref(), Some("archive all finished agents"));
        assert_eq!(AgentDeleteTool.kind(), ToolKind::Mutating, "deleting for good asks the user");
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        // agent_merge: mutating (merging changes this checkout); merge is the default action.
        assert_eq!(AgentMergeTool.kind(), ToolKind::Mutating);
        assert_eq!(AgentMergeTool.normalize(json!({"agent": " ses_1 "})).unwrap(), json!({"agent_id": "ses_1", "action": "merge"}));
        assert_eq!(AgentMergeTool.normalize(json!({"agent_id": "a", "action": "Drop"})).unwrap()["action"], "discard");
        assert!(AgentMergeTool.normalize(json!({"agent_id": "a", "action": "rebase"})).unwrap_err().contains("unknown action"));
        let merge = AgentMergeTool.permission(&json!({"agent_id": "a"}), &ctx0);
        assert!(merge.title.contains("Merge agent a") && merge.pattern.as_deref() == Some("merge"));
        assert_eq!(AgentMergeTool.permission(&json!({"agent_id": "a", "action": "discard"}), &ctx0).pattern, None, "a discard is asked every time");
        // agent_board: text means a post, none a read; posts are bounded.
        assert_eq!(AgentBoardTool.normalize(json!({"message": " found it "})).unwrap(), json!({"action": "post", "text": "found it"}));
        assert_eq!(AgentBoardTool.normalize(json!({})).unwrap(), json!({"action": "read", "limit": 30}));
        assert_eq!(AgentBoardTool.normalize(json!({"action": "read", "since": 4, "limit": 999})).unwrap(), json!({"action": "read", "since": 4, "limit": 200}));
        assert!(AgentBoardTool.normalize(json!({"action": "post"})).unwrap_err().contains("must not be empty"));
        assert!(AgentBoardTool.normalize(json!({"text": "x".repeat(4_001)})).unwrap_err().contains("at most 4000"));
        assert_eq!(AgentBoardTool.kind(), ToolKind::ReadOnly);
        for (tool, input) in [
            (&AgentReadTool as &dyn Tool, json!({})),
            (&AgentSendTool, json!({"agent_id": "a", "message": "m"})),
            (&AgentWaitTool, json!({})),
            (&AgentStopTool, json!({"agent_id": "a"})),
            (&AgentManageTool, json!({"agent_id": "a", "action": "clear"})),
            (&AgentBoardTool, json!({"text": "hello"})),
        ] {
            let out = tool.run(input, ctx.clone()).await;
            assert!(out.is_error && out.content == AGENTS_UNAVAILABLE, "{}", out.content);
            assert_eq!(tool.kind(), ToolKind::ReadOnly);
            assert_eq!(tool.target_paths(&json!({}), &ctx), Some(Vec::new()));
        }
    }
}
