//! `todo` tool: replaces the session's task list (the daemon stores `metadata.todos`).

use crate::args::parse_args;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use codado_core::{TodoItem, TodoStatus, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};

pub struct TodoTool;

#[derive(Deserialize)]
struct TodoArgs {
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    content: String,
    #[serde(default)]
    status: Option<String>,
}

const ALIASES: &[(&str, &str)] = &[("todos", "items"), ("tasks", "items"), ("list", "items"), ("todo", "items")];
const MAX_ITEMS: usize = 100;
const MAX_CONTENT_CHARS: usize = 500;

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "description": "The complete task list, in order",
                "items": {
                    "type": "object",
                    "properties": {
                        "content": {"type": "string", "description": "Short imperative task, e.g. 'Add retry to SSE client'"},
                        "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]}
                    },
                    "required": ["content", "status"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["items"],
        "additionalProperties": false
    })
}

fn parse_status(s: Option<&str>) -> Result<TodoStatus, String> {
    let raw = s.unwrap_or("pending").trim().to_ascii_lowercase().replace(['-', ' '], "_");
    Ok(match raw.as_str() {
        "" | "pending" | "todo" | "not_started" | "open" => TodoStatus::Pending,
        "in_progress" | "inprogress" | "active" | "doing" | "started" | "current" => TodoStatus::InProgress,
        "completed" | "complete" | "done" | "finished" | "closed" => TodoStatus::Completed,
        other => return Err(format!("unknown status `{other}` (use pending, in_progress or completed)")),
    })
}

#[async_trait]
impl Tool for TodoTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo".to_owned(),
            description: "Create or update your task list for multi-step work (3 or more steps, or when the user \
                gives several tasks). Send the FULL list every time; it replaces the previous one. Keep exactly \
                one item in_progress while working and mark items completed as soon as they are done. The \
                user sees the list. Skip it for trivial single-step tasks."
                .to_owned(),
            parameters: schema(),
        }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::ReadOnly
    }

    fn title(&self, input: &Value) -> Option<String> {
        let n = input.get("items").or_else(|| input.get("todos")).and_then(Value::as_array).map(Vec::len)?;
        Some(format!("{n} items"))
    }

    fn permission(&self, input: &Value, _ctx: &ToolCtx) -> PermissionInfo {
        PermissionInfo {
            title: "Update todo list".to_owned(),
            detail: self.title(input).unwrap_or_default(),
            pattern: None,
        }
    }

    async fn run(&self, input: Value, _ctx: ToolCtx) -> ToolOutput {
        let args: TodoArgs = match parse_args("todo", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        if args.items.len() > MAX_ITEMS {
            return ToolOutput::error(format!(
                "Error: {} items is too many (max {MAX_ITEMS}); group related steps.",
                args.items.len()
            ));
        }
        let mut todos = Vec::with_capacity(args.items.len());
        for (i, item) in args.items.into_iter().enumerate() {
            let content = item.content.trim();
            if content.is_empty() {
                return ToolOutput::error(format!("Error: item {} has empty content.", i + 1));
            }
            let status = match parse_status(item.status.as_deref()) {
                Ok(s) => s,
                Err(e) => return ToolOutput::error(format!("Error: item {}: {e}.", i + 1)),
            };
            let content: String = content.chars().take(MAX_CONTENT_CHARS).collect();
            todos.push(TodoItem { content, status });
        }
        let count = |s: TodoStatus| todos.iter().filter(|t| t.status == s).count();
        let (done, active, pending) = (count(TodoStatus::Completed), count(TodoStatus::InProgress), count(TodoStatus::Pending));
        let mut msg = if todos.is_empty() {
            "Todo list cleared.".to_owned()
        } else {
            format!("Todo list updated: {done} completed, {active} in progress, {pending} pending.")
        };
        if let Some(current) = todos.iter().find(|t| t.status == TodoStatus::InProgress) {
            msg.push_str(&format!(" Current: {}.", current.content.trim_end_matches('.')));
        }
        if active > 1 {
            msg.push_str(&format!(" Note: {active} items are in_progress; keep exactly one in progress at a time."));
        } else if active == 0 && pending > 0 {
            msg.push_str(" Note: no item is in_progress; mark the one you are working on.");
        }
        ToolOutput::ok(msg).with_metadata(json!({ "todos": todos }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_aliases() {
        assert_eq!(parse_status(Some("in-progress")).unwrap(), TodoStatus::InProgress);
        assert_eq!(parse_status(Some("Done")).unwrap(), TodoStatus::Completed);
        assert_eq!(parse_status(None).unwrap(), TodoStatus::Pending);
        assert!(parse_status(Some("blocked-ish")).is_err());
    }
}
