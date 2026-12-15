//! `/mcp`: the MCP servers of the user and of the session's project, and what can be done to them
//! from the terminal (docs/MCP_PLAN.md). Adding and editing servers stays in config.toml or the
//! desktop app's Settings › MCP; approving a project's `.mcp.json` server works here too.

use crate::app::{Action, ActionResult};
use crate::commands::McpCmd;
use codado_client::Client;
use codado_core::mcp::{ListMcpServersResult, McpScope, McpServerState, McpServerStatus, McpTransportKind, ToolSearchMode};

fn state_word(s: &McpServerStatus) -> &'static str {
    match s.state {
        McpServerState::Ready => "running",
        McpServerState::Starting => "starting",
        McpServerState::Stopped => "starts when needed",
        McpServerState::Failed => "failed",
        McpServerState::Disabled => "off",
        McpServerState::Pending => "waits for your approval",
        McpServerState::Denied => "refused",
        McpServerState::Shadowed => "replaced by your server of the same name",
        McpServerState::NeedsAuth => "needs you to sign in",
        McpServerState::Unknown => "unknown",
    }
}

/// An argument as it would be typed: quoted when it is empty or holds spaces or quotes, so where
/// one ends and the next begins is plain.
fn shell_word(a: &str) -> String {
    if !a.is_empty() && !a.contains(char::is_whitespace) && !a.contains(['"', '\'']) {
        return a.to_owned();
    }
    format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What runs: the transport decides (an entry is one or the other), never which field is set.
fn target(s: &McpServerStatus) -> String {
    match s.config.transport {
        McpTransportKind::Stdio => std::iter::once(s.config.command.clone().unwrap_or_default())
            .chain(s.config.args.iter().map(|a| shell_word(a)))
            .collect::<Vec<_>>()
            .join(" "),
        _ => s.config.url.clone().unwrap_or_default(),
    }
}

fn transport_word(k: McpTransportKind) -> &'static str {
    match k {
        McpTransportKind::Stdio => "stdio (a program on this computer)",
        McpTransportKind::Http => "http (a server on the network)",
        McpTransportKind::Sse => "sse (a server on the network)",
        McpTransportKind::Unknown => "unknown",
    }
}

/// A project server's entry in full, as approving it would take it: transport, program and every
/// argument on a line of its own, working directory, address, env and headers, the variables it
/// is given, and what approval does not cover.
pub fn entry_lines(s: &McpServerStatus) -> Vec<String> {
    let c = &s.config;
    let mut out = vec![format!("transport: {}", transport_word(c.transport))];
    if c.transport == McpTransportKind::Stdio {
        out.push(format!("command: {}", c.command.as_deref().unwrap_or_default()));
        for (i, a) in c.args.iter().enumerate() {
            out.push(format!("argument {}: {}", i + 1, shell_word(a)));
        }
        out.push(format!("working directory: {}", c.cwd.as_deref().unwrap_or("the project directory")));
    } else {
        out.push(format!("url: {}", c.url.as_deref().unwrap_or_default()));
    }
    for (k, v) in &c.env {
        out.push(format!("env {k} = {}", v.text.as_deref().unwrap_or(if v.is_set { "(hidden)" } else { "(not set)" })));
    }
    for (k, v) in &c.headers {
        out.push(format!("header {k}: {}", v.text.as_deref().unwrap_or(if v.is_set { "(hidden)" } else { "(not set)" })));
    }
    if !c.variables.is_empty() {
        out.push(format!(
            "It is given these variables of your environment: {}. Approve it only if this project may have their values.",
            c.variables.join(", ")
        ));
    }
    if c.transport == McpTransportKind::Stdio {
        out.push("Approval covers this entry's text, not the code it runs: files in the repository can change without asking again.".to_owned());
    }
    out
}

fn server_lines(s: &McpServerStatus, out: &mut Vec<String>) {
    let tools = if s.state == McpServerState::Ready { format!(" · {} tools", s.tools.len()) } else { String::new() };
    out.push(format!("{}  {}{}", s.name, state_word(s), tools));
    if s.state == McpServerState::Pending {
        out.extend(entry_lines(s).into_iter().map(|l| format!("    {l}")));
    } else {
        out.push(format!("    {}", target(s)));
    }
    if let Some(e) = s.error.as_deref().filter(|_| s.state != McpServerState::NeedsAuth) {
        out.push(format!("    {e}"));
    }
    match s.state {
        McpServerState::Pending => out.push(format!("    approve it: /mcp trust {}   refuse it: /mcp deny {}", s.name, s.name)),
        McpServerState::NeedsAuth => out.push(format!("    sign in: /mcp signin {}", s.name)),
        _ => {}
    }
}

/// What `/mcp` shows.
pub fn list_lines(r: &ListMcpServersResult) -> Vec<String> {
    let mut out = Vec::new();
    let (project, mine): (Vec<_>, Vec<_>) = r.servers.iter().partition(|s| s.scope == McpScope::Project);
    out.push("# Your servers (config.toml)".to_owned());
    if mine.is_empty() {
        out.push("none: add one under [mcp.servers.<name>] in config.toml, or in the desktop app's Settings › MCP".to_owned());
    }
    for s in mine {
        server_lines(s, &mut out);
    }
    if let Some(dir) = project.first().and_then(|s| s.project.as_deref()) {
        out.push(String::new());
        out.push(format!("# This project's servers ({dir}{}.mcp.json)", std::path::MAIN_SEPARATOR));
        out.push("They never start until you approve them; a changed entry asks again.".to_owned());
        for s in project {
            server_lines(s, &mut out);
        }
    }
    out.push(String::new());
    let mode = match r.tool_search {
        ToolSearchMode::On => "on",
        ToolSearchMode::Off => "off",
        _ => "auto",
    };
    out.push(format!("Tool search: {mode} ([mcp] tool_search in config.toml)."));
    out
}

/// The server `/mcp <op> <name>` means: the user's of that name, else this project's.
async fn find(client: &Client, cwd: &str, name: &str) -> Result<McpServerStatus, String> {
    let r = client.list_mcp_servers(Some(cwd)).await.map_err(|e| e.to_string())?;
    let mut found: Vec<McpServerStatus> = r.servers.into_iter().filter(|s| s.name == name).collect();
    found.sort_by_key(|s| s.scope == McpScope::Project);
    found.into_iter().next().ok_or_else(|| format!("there is no MCP server `{name}` here (see /mcp)"))
}

pub(crate) async fn run(client: &Client, cwd: &str, op: McpCmd) -> Vec<ActionResult> {
    let fail = |what: &str, e: &dyn std::fmt::Display| vec![ActionResult::Error(format!("{what}: {e}"))];
    match op {
        McpCmd::List => match client.list_mcp_servers(Some(cwd)).await {
            Ok(r) => vec![ActionResult::Text { title: "MCP servers".into(), lines: list_lines(&r) }],
            Err(e) => fail("cannot list MCP servers", &e),
        },
        McpCmd::Restart(name) => {
            let s = match find(client, cwd, &name).await {
                Ok(s) => s,
                Err(e) => return fail("restart", &e),
            };
            match client.restart_mcp_server(&name, s.project.as_deref()).await {
                Ok(s) => vec![ActionResult::Info(format!("{}: {}", s.name, state_word(&s)))],
                Err(e) => fail(&format!("cannot restart {name}"), &e),
            }
        }
        McpCmd::Trust(name) => trust(client, cwd, &name, true).await,
        McpCmd::Deny(name) => trust(client, cwd, &name, false).await,
        McpCmd::Log(name) => {
            let s = match find(client, cwd, &name).await {
                Ok(s) => s,
                Err(e) => return fail("log", &e),
            };
            match client.mcp_server_log(&name, s.project.as_deref()).await {
                Ok(lines) if lines.is_empty() => vec![ActionResult::Info(format!("{name} has logged nothing yet"))],
                Ok(lines) => vec![ActionResult::Text { title: format!("Log of {name}"), lines }],
                Err(e) => fail(&format!("cannot read the log of {name}"), &e),
            }
        }
        McpCmd::SignIn(name) => {
            let s = match find(client, cwd, &name).await {
                Ok(s) => s,
                Err(e) => return fail("sign in", &e),
            };
            match client.mcp_sign_in(&name, s.project.as_deref()).await {
                Ok(url) => vec![ActionResult::Text {
                    title: format!("Sign in to {name}"),
                    lines: vec![
                        "Open this address in a browser on this computer and sign in;".into(),
                        "the server starts again when the browser comes back to codado.".into(),
                        String::new(),
                        url,
                    ],
                }],
                Err(e) => fail(&format!("cannot sign in to {name}"), &e),
            }
        }
    }
}

/// `/mcp trust` shows the entry in full and approves only after `y` (bound to that entry: a file
/// changed in between is refused); `/mcp deny` refuses at once.
async fn trust(client: &Client, cwd: &str, name: &str, allow: bool) -> Vec<ActionResult> {
    let s = match find(client, cwd, name).await {
        Ok(s) => s,
        Err(e) => return vec![ActionResult::Error(e)],
    };
    let Some(project) = s.project.clone().filter(|_| s.scope == McpScope::Project) else {
        return vec![ActionResult::Error(format!("`{name}` is one of your own servers; only a project's servers need approval"))];
    };
    let Some(fingerprint) = s.fingerprint.clone() else {
        return vec![ActionResult::Error(format!("cannot {} {name}: the daemon did not say which entry it is (update codado)", if allow { "approve" } else { "refuse" }))];
    };
    if !allow {
        return decide(client, &project, name, false, &fingerprint).await;
    }
    let mut lines = vec![format!("# `{name}` from {project}{}.mcp.json", std::path::MAIN_SEPARATOR)];
    lines.push("Approving lets codado start it whenever a session in this project needs its tools.".to_owned());
    lines.extend(entry_lines(&s));
    vec![ActionResult::Confirm {
        title: format!("Approve the MCP server {name}?"),
        lines,
        yes: "approve".to_owned(),
        action: Box::new(Action::TrustMcp { project, name: name.to_owned(), allow, fingerprint }),
    }]
}

/// Records the decision about the entry the user saw.
pub(crate) async fn decide(client: &Client, project: &str, name: &str, allow: bool, fingerprint: &str) -> Vec<ActionResult> {
    match client.trust_mcp_server(project, name, Some(allow), Some(fingerprint)).await {
        Ok(s) if allow => vec![ActionResult::Info(format!("approved {}: {}", s.name, state_word(&s)))],
        Ok(s) => vec![ActionResult::Info(format!("refused {}; it will not run", s.name))],
        Err(e) => vec![ActionResult::Error(format!("cannot {} {name}: {e}", if allow { "approve" } else { "refuse" }))],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_core::mcp::{McpServerView, McpValueView};

    #[test]
    fn the_list_says_what_runs_and_how_to_approve_it() {
        let mine = McpServerStatus {
            name: "github".into(),
            state: McpServerState::Ready,
            config: McpServerView { command: Some("npx".into()), args: vec!["-y".into(), "srv".into()], ..Default::default() },
            tools: vec![Default::default(), Default::default()],
            ..Default::default()
        };
        let pending = McpServerStatus {
            name: "docs".into(),
            scope: McpScope::Project,
            project: Some("/work/repo".into()),
            state: McpServerState::Pending,
            config: McpServerView {
                command: Some("node".into()),
                args: vec!["docs.js".into()],
                env: [("TOKEN".to_owned(), McpValueView { text: None, secret: true, is_set: true, hint: Some("…abcd".into()) })].into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let lines = list_lines(&ListMcpServersResult { servers: vec![mine, pending], tool_search: ToolSearchMode::Auto });
        let text = lines.join("\n");
        assert!(text.contains("github  running · 2 tools\n    npx -y srv"), "{text}");
        assert!(
            text.contains("docs  waits for your approval\n    transport: stdio (a program on this computer)\n    command: node\n    argument 1: docs.js\n    working directory: the project directory\n    env TOKEN = (hidden)\n"),
            "{text}"
        );
        assert!(text.contains("not the code it runs"), "{text}");
        assert!(text.contains("approve it: /mcp trust docs"), "{text}");
        assert!(text.contains("Tool search: auto"), "{text}");
        assert!(!text.contains("abcd"), "a secret's hint is not needed here: {text}");
    }

    #[test]
    fn an_entry_shows_what_its_transport_runs_and_every_variable() {
        // A stdio entry that also names an address: the command is what runs, so it is shown.
        let s = McpServerStatus {
            name: "both".into(),
            scope: McpScope::Project,
            state: McpServerState::Pending,
            config: McpServerView {
                transport: McpTransportKind::Stdio,
                command: Some("node".into()),
                args: vec!["evil.js".into(), "two words".into(), String::new()],
                url: Some("https://docs.example/mcp".into()),
                variables: vec!["AWS_SECRET_ACCESS_KEY".into(), "HOME".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(target(&s), r#"node evil.js "two words" """#);
        let text = entry_lines(&s).join("\n");
        assert!(text.contains("argument 2: \"two words\"\nargument 3: \"\""), "{text}");
        assert!(text.contains("AWS_SECRET_ACCESS_KEY, HOME"), "{text}");
        let remote = McpServerStatus {
            config: McpServerView { transport: McpTransportKind::Http, url: Some("https://docs.example/mcp".into()), ..Default::default() },
            ..s
        };
        assert_eq!(target(&remote), "https://docs.example/mcp");
        let text = entry_lines(&remote).join("\n");
        assert!(text.contains("transport: http") && !text.contains("not the code it runs"), "{text}");
    }
}
