//! `terminal`: the agent reads what its user's terminals show. It cannot type there: commands for
//! the user to run go into the answer, where the app puts a Run button on them.

use super::{Terminal, lock, of_session};
use crate::args::parse_args;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::ToolOutput;
use codado_core::chat::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct TerminalTool;

pub const NAME: &str = "terminal";

#[derive(Deserialize)]
struct Args {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    lines: Option<usize>,
    #[serde(default)]
    wait_ms: Option<u64>,
}

const ALIASES: &[(&str, &str)] = &[("terminal_id", "id"), ("tab", "id"), ("tab_id", "id"), ("limit", "lines"), ("wait", "wait_ms"), ("timeout_ms", "wait_ms")];
const MAX_WAIT: u64 = 60_000;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {"type": "string", "description": "Which terminal (term_…). Default: the one used last"},
            "lines": {"type": "integer", "description": "Last lines to return (default 100, max 2000)"},
            "wait_ms": {"type": "integer", "description": "Wait up to this long for a running command to finish first (max 60000)"}
        },
        "additionalProperties": false
    })
}

/// Every line of the terminal, scrollback included, without the empty ones at the end.
pub(super) fn text_of(t: &Terminal) -> Vec<String> {
    let mut st = lock(&t.state);
    let screen = st.screen.screen_mut();
    let (rows, cols) = screen.size();
    let (rows, cols) = (usize::from(rows.get()), cols.get());
    let back = screen.scrollback_len();
    let mut lines: Vec<String> = Vec::with_capacity(back + rows);
    let mut at = back;
    while at > 0 {
        screen.set_scrollback(at);
        lines.extend(screen.rows(0, cols).take(at.min(rows)));
        at = at.saturating_sub(rows);
    }
    screen.set_scrollback(0);
    lines.extend(screen.rows(0, cols));
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.iter().map(|l| l.trim_end().to_owned()).collect()
}

async fn free(t: &Arc<Terminal>) -> bool {
    let t = t.clone();
    tokio::task::spawn_blocking(move || t.is_free()).await.unwrap_or(false)
}

#[async_trait]
impl Tool for TerminalTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.to_owned(),
            description: "Read the terminal the user has open beside this chat: the commands they ran there and the \
                output. Use it when they mention something they ran or saw in it, or after they ran a command you gave \
                them. It only reads; run your own commands with the shell tool."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        input.get("id").and_then(Value::as_str).map(str::to_owned)
    }

    fn permission(&self, _input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        PermissionInfo { title: "Read your terminal".to_owned(), detail: String::new(), pattern: None }
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: Args = match parse_args(NAME, input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        let all = of_session(&ctx.session_id);
        if all.is_empty() {
            return ToolOutput::ok("The user has no terminal open in this session.");
        }
        let t = match args.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => match all.iter().find(|t| t.id == id) {
                Some(t) => t.clone(),
                None => {
                    let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
                    return ToolOutput::error(format!("Error: this session has no terminal `{id}`. Open now: {}.", ids.join(", ")));
                }
            },
            None => match all.iter().max_by_key(|t| lock(&t.state).last_output) {
                Some(t) => t.clone(),
                None => return ToolOutput::ok("The user has no terminal open in this session."),
            },
        };
        if let Some(ms) = args.wait_ms {
            let deadline = Instant::now() + Duration::from_millis(ms.min(MAX_WAIT));
            while Instant::now() < deadline && lock(&t.state).exit.is_none() && !free(&t).await {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(150)) => {}
                    _ = ctx.cancel.cancelled() => break,
                    _ = ctx.wait_over.cancelled() => break,
                }
            }
        }
        let info = t.info();
        let state = match info.exit_code {
            Some(code) => format!("ended with exit code {code}"),
            None if free(&t).await => "waiting at its prompt".to_owned(),
            None => "something is running, or typed and not sent".to_owned(),
        };
        let want = args.lines.unwrap_or(100).clamp(1, 2000);
        let text = text_of(&t);
        let from = text.len().saturating_sub(want);
        let mut out = format!("{} · {} · opened in {} · {state}", info.id, info.label, info.cwd);
        if all.len() > 1 {
            let others: Vec<String> = all.iter().filter(|o| o.id != t.id).map(|o| format!("{} ({})", o.id, o.label)).collect();
            out.push_str(&format!("\nOther terminals: {}", others.join(", ")));
        }
        if from > 0 {
            out.push_str(&format!("\n[{from} earlier lines not shown]"));
        }
        out.push_str("\n\n");
        out.push_str(&text[from..].join("\n"));
        ToolOutput::ok(crate::truncate_middle(&out, ctx.limits.tool_output_chars, "ask for fewer lines").0)
    }
}
