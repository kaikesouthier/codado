//! Slash commands: the table shown in the completion popup and the parser.

use codado_core::protocol::WorktreeAction;
use codado_core::{Effort, ModelRef, PermissionMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
    /// Accepting it from the popup inserts `/name ` instead of running it.
    pub needs_arg: bool,
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec { name: "new", args: "", help: "start a new session", needs_arg: false },
    CommandSpec { name: "sessions", args: "", help: "switch session", needs_arg: false },
    CommandSpec { name: "model", args: "[provider/model]", help: "pick or set the model", needs_arg: false },
    CommandSpec { name: "effort", args: "off|low|high|max", help: "reasoning effort", needs_arg: true },
    CommandSpec { name: "mode", args: "auto|edits|ask|readonly", help: "permission mode", needs_arg: true },
    CommandSpec { name: "compact", args: "[focus]", help: "compact session context", needs_arg: false },
    CommandSpec { name: "fork", args: "", help: "a new session with this whole chat", needs_arg: false },
    CommandSpec {
        name: "rewind",
        args: "[files|files!|undo]",
        help: "take back your last message; files/files!/undo: rewind the agent's file edits",
        needs_arg: false,
    },
    CommandSpec { name: "rename", args: "<title>", help: "rename this session", needs_arg: true },
    CommandSpec { name: "delete", args: "", help: "delete this session", needs_arg: false },
    CommandSpec { name: "worktree", args: "diff|merge|keep|discard", help: "this agent's git worktree", needs_arg: true },
    CommandSpec { name: "worktrees", args: "on|off", help: "agents work in git worktrees", needs_arg: true },
    CommandSpec { name: "manager", args: "on|off", help: "this session manages its agents", needs_arg: true },
    CommandSpec { name: "attach", args: "<path>", help: "attach a file or image", needs_arg: true },
    CommandSpec { name: "image", args: "", help: "view the latest image", needs_arg: false },
    CommandSpec { name: "thinking", args: "", help: "collapse/expand reasoning", needs_arg: false },
    CommandSpec { name: "tools", args: "", help: "collapse/expand tool output", needs_arg: false },
    CommandSpec { name: "mcp", args: "[restart|trust|deny|log|signin <server>]", help: "MCP servers: list, approve a project's, logs", needs_arg: false },
    CommandSpec { name: "help", args: "", help: "keys and commands", needs_arg: false },
    CommandSpec { name: "quit", args: "", help: "exit codado", needs_arg: false },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashCommand {
    New,
    Sessions,
    /// `None` opens the picker.
    Model(Option<ModelRef>),
    Effort(Effort),
    Mode(PermissionMode),
    Compact(Option<String>),
    Fork,
    Rewind,
    /// `/rewind files`: preview rewinding the files the agent changed since your last message;
    /// `/rewind files!` applies it (conflicts are kept).
    RewindFiles { apply: bool },
    /// `/rewind undo`: undo the latest file rewind.
    RewindUndo,
    Rename(String),
    Delete,
    /// `None` shows the agent's changes (`/worktree diff`).
    Worktree(Option<WorktreeAction>),
    /// The session default for agents in git worktrees.
    Worktrees(bool),
    /// The manager disposition of a top-level session.
    Manager(bool),
    Attach(String),
    Image,
    Thinking,
    Tools,
    Help,
    Quit,
    Mcp(McpCmd),
    /// `/server:prompt arguments`: a prompt of an MCP server, sent as the message. `typed`: as written.
    McpPrompt { server: String, prompt: String, args: String, typed: String },
}

/// `/mcp` and its sub-commands (docs/MCP_PLAN.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpCmd {
    /// The user's servers and this project's, with their state and tools.
    List,
    Restart(String),
    /// Approve a project's server (it starts).
    Trust(String),
    /// Refuse a project's server.
    Deny(String),
    Log(String),
    SignIn(String),
}

const MCP_USAGE: &str = "usage: /mcp [restart|trust|deny|log|signin <server>]";

fn parse_mcp(arg: &str) -> Result<McpCmd, String> {
    let mut words = arg.split_whitespace();
    let Some(sub) = words.next() else { return Ok(McpCmd::List) };
    let name = words.next().map(str::to_owned);
    if words.next().is_some() {
        return Err(MCP_USAGE.into());
    }
    let need = |f: fn(String) -> McpCmd| name.clone().map(f).ok_or_else(|| format!("usage: /mcp {} <server>", sub.to_ascii_lowercase()));
    match sub.to_ascii_lowercase().as_str() {
        "list" | "ls" => Ok(McpCmd::List),
        "restart" | "start" => need(McpCmd::Restart),
        "trust" | "approve" | "allow" => need(McpCmd::Trust),
        "deny" | "refuse" => need(McpCmd::Deny),
        "log" | "logs" => need(McpCmd::Log),
        "signin" | "login" | "sign-in" => need(McpCmd::SignIn),
        _ => Err(MCP_USAGE.into()),
    }
}

pub fn parse_mode(s: &str) -> Result<PermissionMode, String> {
    match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "auto" | "yolo" => Ok(PermissionMode::Auto),
        "edits" | "accept_edits" | "acceptedits" => Ok(PermissionMode::AcceptEdits),
        "ask" | "ask_writes" | "default" => Ok(PermissionMode::AskWrites),
        "readonly" | "read_only" | "ro" | "plan" => Ok(PermissionMode::ReadOnly),
        other => Err(format!("unknown mode {other:?} (auto|edits|ask|readonly)")),
    }
}

/// Result of parsing composer text that starts with `/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    Command(SlashCommand),
    /// Recognized command, bad arguments.
    Error(String),
    /// Not a command after all (a path like `/usr/bin/x`, or `//text`): send as a message.
    Text(String),
}

/// Returns `None` when `input` does not start with `/`.
pub fn parse(input: &str) -> Option<Parsed> {
    let trimmed = input.trim_start();
    let rest = trimmed.strip_prefix('/')?;
    if let Some(literal) = rest.strip_prefix('/') {
        return Some(Parsed::Text(format!("/{literal}")));
    }
    let (name, arg) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    let lname = name.to_ascii_lowercase();
    let cmd = match lname.as_str() {
        "new" | "clear" => SlashCommand::New,
        "sessions" | "session" | "resume" => SlashCommand::Sessions,
        "model" | "models" => {
            if arg.is_empty() {
                SlashCommand::Model(None)
            } else {
                match arg.parse::<ModelRef>() {
                    Ok(m) => SlashCommand::Model(Some(m)),
                    Err(e) => return Some(Parsed::Error(e)),
                }
            }
        }
        "effort" | "think" => match arg.parse::<Effort>() {
            Ok(e) => SlashCommand::Effort(e),
            Err(_) if arg.is_empty() => return Some(Parsed::Error("usage: /effort off|low|high|max".into())),
            Err(e) => return Some(Parsed::Error(e)),
        },
        "mode" | "permissions" => {
            if arg.is_empty() {
                return Some(Parsed::Error("usage: /mode auto|edits|ask|readonly".into()));
            }
            match parse_mode(arg) {
                Ok(m) => SlashCommand::Mode(m),
                Err(e) => return Some(Parsed::Error(e)),
            }
        }
        "compact" | "summarize" => SlashCommand::Compact((!arg.is_empty()).then(|| arg.to_owned())),
        "fork" => SlashCommand::Fork,
        "rewind" => match arg.to_ascii_lowercase().as_str() {
            "" => SlashCommand::Rewind,
            "files" => SlashCommand::RewindFiles { apply: false },
            "files!" => SlashCommand::RewindFiles { apply: true },
            "undo" => SlashCommand::RewindUndo,
            _ => return Some(Parsed::Error("usage: /rewind [files|files!|undo]".into())),
        },
        "undo" => SlashCommand::Rewind,
        "rename" | "title" => {
            if arg.is_empty() {
                return Some(Parsed::Error("usage: /rename <title>".into()));
            }
            SlashCommand::Rename(arg.to_owned())
        }
        "delete" | "rm" => SlashCommand::Delete,
        "worktree" | "wt" => match arg.to_ascii_lowercase().as_str() {
            "" | "diff" | "changes" | "show" => SlashCommand::Worktree(None),
            "merge" => SlashCommand::Worktree(Some(WorktreeAction::Merge)),
            "keep" => SlashCommand::Worktree(Some(WorktreeAction::Keep)),
            "discard" => SlashCommand::Worktree(Some(WorktreeAction::Discard)),
            _ => return Some(Parsed::Error("usage: /worktree diff|merge|keep|discard".into())),
        },
        "worktrees" => match on_off(arg) {
            Some(on) => SlashCommand::Worktrees(on),
            None => return Some(Parsed::Error("usage: /worktrees on|off".into())),
        },
        "manager" => match on_off(arg) {
            Some(on) => SlashCommand::Manager(on),
            None => return Some(Parsed::Error("usage: /manager on|off".into())),
        },
        "attach" | "add" => {
            let path = arg.trim_matches(|c| c == '"' || c == '\'');
            if path.is_empty() {
                return Some(Parsed::Error("usage: /attach <path>".into()));
            }
            SlashCommand::Attach(path.to_owned())
        }
        "image" | "img" | "view" => SlashCommand::Image,
        "thinking" | "reasoning" => SlashCommand::Thinking,
        "tools" | "details" => SlashCommand::Tools,
        "help" | "?" | "keys" => SlashCommand::Help,
        "mcp" => match parse_mcp(arg) {
            Ok(m) => SlashCommand::Mcp(m),
            Err(e) => return Some(Parsed::Error(e)),
        },
        "quit" | "exit" | "q" => SlashCommand::Quit,
        _ => {
            if let Some((server, prompt)) = name.split_once(':')
                && !server.is_empty()
                && server.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !prompt.contains(['/', '\\'])
            {
                return Some(Parsed::Command(SlashCommand::McpPrompt {
                    server: server.to_owned(),
                    prompt: prompt.to_owned(),
                    args: arg.to_owned(),
                    typed: input.trim().to_owned(),
                }));
            }
            // `/usr/local/x` or `/etc/hosts is broken`: plain text, not a typo'd command.
            if name.contains(['/', '\\', '.']) || name.is_empty() {
                return Some(Parsed::Text(input.trim().to_owned()));
            }
            return Some(Parsed::Error(format!("unknown command /{name} (try /help)")));
        }
    };
    Some(Parsed::Command(cmd))
}

fn on_off(arg: &str) -> Option<bool> {
    match arg.trim().to_ascii_lowercase().as_str() {
        "on" | "yes" | "true" | "1" => Some(true),
        "off" | "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Commands whose name starts with (or fuzzily matches) `prefix` (without the slash).
pub fn complete(prefix: &str) -> Vec<&'static CommandSpec> {
    let p = prefix.to_ascii_lowercase();
    let mut starts: Vec<&CommandSpec> = COMMANDS.iter().filter(|c| c.name.starts_with(&p)).collect();
    if starts.is_empty() && !p.is_empty() {
        let ranked = crate::fuzzy::rank(&p, COMMANDS.iter().enumerate().map(|(i, c)| (i, c.name)), COMMANDS.len());
        starts = ranked.into_iter().map(|(i, _)| &COMMANDS[i]).collect();
    }
    starts
}

/// Argument completions for commands with a fixed vocabulary.
pub fn arg_choices(command: &str) -> &'static [(&'static str, &'static str)] {
    match command {
        "effort" => &[("off", "no reasoning"), ("low", "fast"), ("high", "default"), ("max", "deepest")],
        "mode" => &[
            ("auto", "run everything without asking"),
            ("edits", "auto-accept edits, ask for shell"),
            ("ask", "ask before writes and shell"),
            ("readonly", "deny mutating tools"),
        ],
        "mcp" => &[
            ("restart", "start a server again"),
            ("trust", "approve a project's server"),
            ("deny", "refuse a project's server"),
            ("log", "a server's stderr log"),
            ("signin", "sign in to a remote server"),
        ],
        "worktree" => &[
            ("diff", "what the agent changed"),
            ("merge", "merge its branch into your checkout"),
            ("keep", "keep the branch for later"),
            ("discard", "delete the worktree and branch"),
        ],
        "worktrees" => &[("on", "agents that change code get a worktree"), ("off", "agents work in your folder")],
        "manager" => &[("on", "orchestrate agents, rarely interrupt"), ("off", "the usual lead")],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(s: &str) -> SlashCommand {
        match parse(s) {
            Some(Parsed::Command(c)) => c,
            other => panic!("{s:?} -> {other:?}"),
        }
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(cmd("/new"), SlashCommand::New);
        assert_eq!(cmd("/sessions"), SlashCommand::Sessions);
        assert_eq!(cmd("/model"), SlashCommand::Model(None));
        assert_eq!(cmd("/model glm/glm-5.3"), SlashCommand::Model(Some(ModelRef::new("glm", "glm-5.3"))));
        assert_eq!(cmd("/effort MAX"), SlashCommand::Effort(Effort::Max));
        assert_eq!(cmd("/effort off"), SlashCommand::Effort(Effort::Off));
        assert_eq!(cmd("/mode auto"), SlashCommand::Mode(PermissionMode::Auto));
        assert_eq!(cmd("/mode ask"), SlashCommand::Mode(PermissionMode::AskWrites));
        assert_eq!(cmd("/mode readonly"), SlashCommand::Mode(PermissionMode::ReadOnly));
        assert_eq!(cmd("/mode accept_edits"), SlashCommand::Mode(PermissionMode::AcceptEdits));
        assert_eq!(cmd("/fork"), SlashCommand::Fork);
        assert_eq!(cmd("/rewind"), SlashCommand::Rewind);
        assert_eq!(cmd("/rewind files"), SlashCommand::RewindFiles { apply: false });
        assert_eq!(cmd("/rewind FILES!"), SlashCommand::RewindFiles { apply: true });
        assert_eq!(cmd("/rewind undo"), SlashCommand::RewindUndo);
        assert_eq!(parse("/rewind everything"), Some(Parsed::Error("usage: /rewind [files|files!|undo]".into())));
        assert_eq!(cmd("/compact"), SlashCommand::Compact(None));
        assert_eq!(cmd("/compact keep test plan"), SlashCommand::Compact(Some("keep test plan".into())));
        assert_eq!(cmd("/rename  My new title "), SlashCommand::Rename("My new title".into()));
        assert_eq!(cmd("/delete"), SlashCommand::Delete);
        assert_eq!(cmd("/worktree"), SlashCommand::Worktree(None));
        assert_eq!(cmd("/worktree diff"), SlashCommand::Worktree(None));
        assert_eq!(cmd("/worktree Merge"), SlashCommand::Worktree(Some(WorktreeAction::Merge)));
        assert_eq!(cmd("/wt keep"), SlashCommand::Worktree(Some(WorktreeAction::Keep)));
        assert_eq!(cmd("/worktree discard"), SlashCommand::Worktree(Some(WorktreeAction::Discard)));
        assert_eq!(cmd("/worktrees on"), SlashCommand::Worktrees(true));
        assert_eq!(cmd("/worktrees off"), SlashCommand::Worktrees(false));
        assert_eq!(cmd("/manager on"), SlashCommand::Manager(true));
        assert_eq!(cmd("/manager no"), SlashCommand::Manager(false));
        assert_eq!(
            cmd(r#"/attach "C:\My Pictures\a.png""#),
            SlashCommand::Attach(r"C:\My Pictures\a.png".into())
        );
        assert_eq!(cmd("/thinking"), SlashCommand::Thinking);
        assert_eq!(cmd("/tools"), SlashCommand::Tools);
        assert_eq!(cmd("/help"), SlashCommand::Help);
        assert_eq!(cmd("/quit"), SlashCommand::Quit);
        assert_eq!(cmd("/mcp"), SlashCommand::Mcp(McpCmd::List));
        assert_eq!(cmd("/mcp restart github"), SlashCommand::Mcp(McpCmd::Restart("github".into())));
        assert_eq!(cmd("/mcp TRUST docs"), SlashCommand::Mcp(McpCmd::Trust("docs".into())));
        assert_eq!(cmd("/mcp deny docs"), SlashCommand::Mcp(McpCmd::Deny("docs".into())));
        assert_eq!(cmd("/mcp log github"), SlashCommand::Mcp(McpCmd::Log("github".into())));
        assert_eq!(cmd("/mcp signin linear"), SlashCommand::Mcp(McpCmd::SignIn("linear".into())));
        assert!(matches!(parse("/mcp trust"), Some(Parsed::Error(e)) if e.contains("/mcp trust <server>")));
        assert!(matches!(parse("/mcp frob x"), Some(Parsed::Error(_))));
        let typed = "/GitHub:Review_PR 42 \"high risk\"";
        let want = SlashCommand::McpPrompt { server: "GitHub".into(), prompt: "Review_PR".into(), args: "42 \"high risk\"".into(), typed: typed.into() };
        assert_eq!(cmd(typed), want);
        assert!(matches!(parse("/c:/work/a.txt is broken"), Some(Parsed::Text(_))));
        assert_eq!(cmd("  /image"), SlashCommand::Image);
    }

    #[test]
    fn errors_and_plain_text() {
        assert!(matches!(parse("/effort"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/effort extreme"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/model nope"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/rename"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/frobnicate"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/worktree squash"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/worktrees"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/manager maybe"), Some(Parsed::Error(_))));
        assert_eq!(parse("/usr/bin/env is weird"), Some(Parsed::Text("/usr/bin/env is weird".into())));
        assert_eq!(parse("//not a command"), Some(Parsed::Text("/not a command".into())));
        assert_eq!(parse("hello"), None);
    }

    #[test]
    fn completion() {
        let names: Vec<_> = complete("m").iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["model", "mode", "manager", "mcp"]);
        assert_eq!(complete("").len(), COMMANDS.len());
        assert_eq!(complete("thnk")[0].name, "thinking");
        assert!(complete("zzz").is_empty());
    }
}
