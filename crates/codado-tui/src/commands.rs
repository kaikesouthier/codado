//! Slash commands: the table shown in the completion popup and the parser.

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
    CommandSpec { name: "rewind", args: "", help: "take back your last message and what followed", needs_arg: false },
    CommandSpec { name: "rename", args: "<title>", help: "rename this session", needs_arg: true },
    CommandSpec { name: "delete", args: "", help: "delete this session", needs_arg: false },
    CommandSpec { name: "attach", args: "<path>", help: "attach a file or image", needs_arg: true },
    CommandSpec { name: "image", args: "", help: "view the latest image", needs_arg: false },
    CommandSpec { name: "thinking", args: "", help: "collapse/expand reasoning", needs_arg: false },
    CommandSpec { name: "tools", args: "", help: "collapse/expand tool output", needs_arg: false },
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
    Rename(String),
    Delete,
    Attach(String),
    Image,
    Thinking,
    Tools,
    Help,
    Quit,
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
        "rewind" | "undo" => SlashCommand::Rewind,
        "rename" | "title" => {
            if arg.is_empty() {
                return Some(Parsed::Error("usage: /rename <title>".into()));
            }
            SlashCommand::Rename(arg.to_owned())
        }
        "delete" | "rm" => SlashCommand::Delete,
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
        "quit" | "exit" | "q" => SlashCommand::Quit,
        _ => {
            // `/usr/local/x` or `/etc/hosts is broken`: plain text, not a typo'd command.
            if name.contains(['/', '\\', '.']) || name.is_empty() {
                return Some(Parsed::Text(input.trim().to_owned()));
            }
            return Some(Parsed::Error(format!("unknown command /{name} (try /help)")));
        }
    };
    Some(Parsed::Command(cmd))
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
        assert_eq!(cmd("/compact"), SlashCommand::Compact(None));
        assert_eq!(cmd("/compact keep test plan"), SlashCommand::Compact(Some("keep test plan".into())));
        assert_eq!(cmd("/rename  My new title "), SlashCommand::Rename("My new title".into()));
        assert_eq!(cmd("/delete"), SlashCommand::Delete);
        assert_eq!(
            cmd(r#"/attach "C:\My Pictures\a.png""#),
            SlashCommand::Attach(r"C:\My Pictures\a.png".into())
        );
        assert_eq!(cmd("/thinking"), SlashCommand::Thinking);
        assert_eq!(cmd("/tools"), SlashCommand::Tools);
        assert_eq!(cmd("/help"), SlashCommand::Help);
        assert_eq!(cmd("/quit"), SlashCommand::Quit);
        assert_eq!(cmd("  /image"), SlashCommand::Image);
    }

    #[test]
    fn errors_and_plain_text() {
        assert!(matches!(parse("/effort"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/effort extreme"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/model nope"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/rename"), Some(Parsed::Error(_))));
        assert!(matches!(parse("/frobnicate"), Some(Parsed::Error(_))));
        assert_eq!(parse("/usr/bin/env is weird"), Some(Parsed::Text("/usr/bin/env is weird".into())));
        assert_eq!(parse("//not a command"), Some(Parsed::Text("/not a command".into())));
        assert_eq!(parse("hello"), None);
    }

    #[test]
    fn completion() {
        let names: Vec<_> = complete("m").iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["model", "mode"]);
        assert_eq!(complete("").len(), COMMANDS.len());
        assert_eq!(complete("thnk")[0].name, "thinking");
        assert!(complete("zzz").is_empty());
    }
}
