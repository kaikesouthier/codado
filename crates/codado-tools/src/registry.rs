use crate::Tool;
use codado_core::chat::ToolSpec;
use codado_core::config::ShellConfig;
use std::sync::Arc;

/// Tools that run when a model calls them, but are in no list a model gets: older sessions called them,
/// and another tool does their work now (`find_symbol`: `grep` with `symbol: true`).
const HIDDEN: &[&str] = &["find_symbol"];

#[derive(Clone, Default)]
pub struct ToolRegistry {
    /// (name, tool) in registration order; the name is cached so lookups don't build specs.
    tools: Vec<(String, Arc<dyn Tool>)>,
}

impl ToolRegistry {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Built-in tools in standard registration order.
    pub fn builtin() -> Self {
        Self::builtin_with_shell(&ShellConfig::default())
    }

    /// Like [`ToolRegistry::builtin`], with the shell tool's description matching `shell`
    /// (the configured shell decides the syntax the model is told to use).
    pub fn builtin_with_shell(shell: &ShellConfig) -> Self {
        let mut r = Self::empty();
        r.register(Arc::new(crate::read::ReadTool));
        r.register(Arc::new(crate::write::WriteTool));
        r.register(Arc::new(crate::edit::EditTool));
        r.register(Arc::new(crate::shell::ShellTool::new(shell.clone())));
        r.register(Arc::new(crate::grep::GrepTool));
        r.register(Arc::new(crate::glob::GlobTool));
        r.register(Arc::new(crate::list::ListTool));
        r.register(Arc::new(crate::file_outline::FileOutlineTool));
        r.register(Arc::new(crate::find_symbol::FindSymbolTool));
        r.register(Arc::new(crate::todo::TodoTool));
        r.register(Arc::new(crate::git::GitTool));
        r.register(Arc::new(crate::web_search::WebSearchTool::new()));
        r.register(Arc::new(crate::webfetch::WebFetchTool));
        r.register(Arc::new(crate::ask_user::AskUserTool));
        r.register(Arc::new(crate::jobs::JobOutputTool));
        r.register(Arc::new(crate::jobs::JobKillTool));
        r.register(Arc::new(crate::task::TaskTool));
        for tool in crate::agents::agent_tools() {
            r.register(tool);
        }
        r.register(Arc::new(crate::terminal::TerminalTool));
        r.register(Arc::new(crate::canvas::CanvasTool));
        r.register(Arc::new(crate::memory::MemoryTool));
        // Last, so turning them on or off (the daemon leaves each out unless `[desktop] enabled`
        // or `[browser] enabled`) keeps every other tool's place in the request.
        r.register(Arc::new(crate::desktop::DesktopTool));
        r.register(Arc::new(crate::browser::BrowserTool::full()));
        r
    }

    /// Adds or replaces by name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.spec().name;
        match self.tools.iter().position(|(n, _)| *n == name) {
            Some(i) => self.tools[i].1 = tool,
            None => self.tools.push((name, tool)),
        }
    }

    /// Removes a tool by name; returns whether it was present.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.tools.len();
        self.tools.retain(|(n, _)| n != name);
        self.tools.len() != before
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.iter().find(|(n, _)| n == name).map(|(_, t)| t.clone())
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.shown().map(|(_, t)| t.spec()).collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.shown().map(|(n, _)| n.clone()).collect()
    }

    /// With the ones that only older conversations still call.
    pub fn all_names(&self) -> Vec<String> {
        self.tools.iter().map(|(n, _)| n.clone()).collect()
    }

    fn shown(&self) -> impl Iterator<Item = &(String, Arc<dyn Tool>)> {
        self.tools.iter().filter(|(n, _)| !HIDDEN.contains(&n.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_has_every_tool_in_order() {
        let r = ToolRegistry::builtin();
        assert_eq!(
            r.names(),
            [
                "read",
                "write",
                "edit",
                "shell",
                "grep",
                "glob",
                "list",
                "file_outline",
                "todo",
                "git",
                "web_search",
                "webfetch",
                "ask_user",
                "job_output",
                "job_kill",
                "task",
                "agent_read",
                "agent_send",
                "agent_wait",
                "agent_stop",
                "agent_manage",
                "agent_delete",
                "agent_merge",
                "agent_board",
                "terminal",
                "canvas",
                "memory",
                "desktop",
                "browser"
            ]
        );
        for spec in r.specs() {
            assert!(spec.description.len() > 40, "{} needs a real description", spec.name);
            assert_eq!(spec.parameters["type"], "object", "{}", spec.name);
            assert!(spec.parameters["properties"].is_object(), "{}", spec.name);
            assert!(spec.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        }
        assert!(r.get("shell").is_some());
        assert!(r.get("task").is_some());
        assert!(r.get("find_symbol").is_some(), "an old session's call still runs");
        assert!(r.get("nope").is_none());
    }

    #[test]
    fn register_replaces_by_name_and_keeps_position() {
        let mut r = ToolRegistry::builtin();
        r.register(Arc::new(crate::read::ReadTool));
        assert_eq!(r.names()[0], "read");
        assert_eq!(r.names().len(), 29);
        assert!(r.remove("webfetch"));
        assert!(!r.remove("webfetch"));
        assert_eq!(r.names().len(), 28);
        assert!(ToolRegistry::empty().specs().is_empty());
    }

    #[test]
    fn specs_are_byte_stable() {
        let a = serde_json::to_string(&ToolRegistry::builtin().specs()).unwrap();
        let b = serde_json::to_string(&ToolRegistry::builtin().specs()).unwrap();
        assert_eq!(a, b);
    }
}
