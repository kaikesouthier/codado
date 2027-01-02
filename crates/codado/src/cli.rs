use clap::{Args, Parser, Subcommand};
use codado_core::{Effort, ModelRef};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "codado",
    bin_name = "codado",
    version,
    about = "A fast coding-agent harness: a background daemon runs every session, clients attach to it.",
    args_conflicts_with_subcommands = true,
    after_help = "Without a subcommand codado opens the terminal UI (starting the daemon if needed)."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Cmd>,
    #[command(flatten)]
    pub tui: TuiArgs,
}

#[derive(Args, Debug, Default, Clone)]
pub struct TuiArgs {
    /// Start a fresh session instead of reopening the latest one for this directory.
    #[arg(long, conflicts_with = "session")]
    pub new: bool,
    /// Open this session.
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
    /// Model for new sessions.
    #[arg(long, value_name = "PROVIDER/MODEL")]
    pub model: Option<ModelRef>,
    /// Working directory for new sessions (default: the current directory).
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,
    /// Sent as the first message once the session is open.
    #[arg(value_name = "PROMPT")]
    pub prompt: Vec<String>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Cmd {
    /// Run the daemon (in the foreground unless --detach).
    Daemon(DaemonArgs),
    /// Send one prompt headlessly and stream the answer to stdout.
    Run(RunArgs),
    /// List sessions.
    Sessions(SessionsArgs),
    /// Fork a session: a new session with the context up to a message. Prints its id.
    Fork(ForkArgs),
    /// Stop the daemon.
    Stop(StopArgs),
    /// Replace the running daemon with this executable; clients reconnect automatically.
    Upgrade,
    /// Check whether a newer codado is released (the desktop app installs it).
    Update(UpdateArgs),
    /// Print the version and the commit this binary was built from.
    Version(VersionArgs),
    /// List, add, remove and test model providers (`codado providers add groq`).
    Providers {
        #[command(subcommand)]
        action: Option<ProvidersCmd>,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ProvidersCmd {
    /// The configured providers and their state (the default).
    List,
    /// The services codado knows: OpenAI, Gemini, Groq, Ollama, LM Studio, …
    Presets,
    /// Add a provider from a preset (`groq`, `ollama`, …) or any OpenAI-compatible server (`--url`).
    Add(ProviderAddArgs),
    /// Change a provider's address, extra headers or model list settings.
    Edit(ProviderEditArgs),
    /// Remove a provider and the key codado stored for it.
    Remove { id: String },
    /// Check that a provider answers and its key works.
    Test { id: String },
}

#[derive(Args, Debug, Clone, Default)]
pub struct ProviderAddArgs {
    /// A preset (see `codado providers presets`), or the new provider's name together with --url.
    pub name: String,
    /// Name for the new provider (default: the preset's).
    #[arg(long)]
    pub id: Option<String>,
    /// Base URL of the server (`https://host/v1`; plain http only for this computer or the LAN).
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Read the API key from the first line of stdin instead of asking.
    #[arg(long, conflicts_with = "no_key")]
    pub key_stdin: bool,
    /// Add without a key (a local server, or a key already in the preset's variable).
    #[arg(long)]
    pub no_key: bool,
    /// Save the provider even when the connection test fails.
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ProviderEditArgs {
    /// The provider to change (see `codado providers`).
    pub id: String,
    /// New base URL. On another host, port or scheme the provider keeps none of its key or header
    /// values: pass the key with --ask-key or --key-stdin, and headers with --header.
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Set an extra request header; `NAME` alone asks for the value without echo (for a secret).
    #[arg(long = "header", value_name = "NAME[=VALUE]")]
    pub headers: Vec<String>,
    /// Remove an extra request header.
    #[arg(long = "remove-header", value_name = "NAME")]
    pub remove_headers: Vec<String>,
    /// Only list models whose id contains one of these (repeat it; replaces the current filter).
    #[arg(long = "filter", value_name = "TEXT", conflicts_with = "no_filter")]
    pub filters: Vec<String>,
    /// List every model again (clear the filter).
    #[arg(long)]
    pub no_filter: bool,
    /// Hide dated snapshots, `:free` variants and superseded versions from the model list.
    #[arg(long, conflicts_with = "no_curate")]
    pub curate: bool,
    /// Show the model list as the server sends it.
    #[arg(long)]
    pub no_curate: bool,
    /// Fetch the model list from the server.
    #[arg(long, conflicts_with = "no_discover")]
    pub discover: bool,
    /// Use only the built-in and configured models.
    #[arg(long)]
    pub no_discover: bool,
    /// The most requests at once; the others wait their turn (0: no limit).
    #[arg(long, value_name = "N")]
    pub max_concurrent: Option<u32>,
    /// The most requests in a minute (0: no limit).
    #[arg(long, value_name = "N")]
    pub requests_per_minute: Option<u32>,
    /// Ask for a new API key (without echo).
    #[arg(long, conflicts_with = "key_stdin")]
    pub ask_key: bool,
    /// Read a new API key from the first line of stdin.
    #[arg(long)]
    pub key_stdin: bool,
    /// Save the change even when the connection test fails.
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct DaemonArgs {
    /// Port to listen on (default: any free port).
    #[arg(long, value_name = "N")]
    pub port: Option<u16>,
    /// Take over from a running daemon (live upgrade) instead of refusing to start.
    #[arg(long)]
    pub replace: bool,
    /// Start the daemon in the background and return once it is ready.
    #[arg(long)]
    pub detach: bool,
    /// Accepted for compatibility; the daemon runs in the foreground unless --detach.
    #[arg(long, hide = true, conflicts_with = "detach")]
    pub foreground: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct RunArgs {
    /// Model for a new session (or switch the --session to it).
    #[arg(long, value_name = "PROVIDER/MODEL")]
    pub model: Option<ModelRef>,
    /// Reasoning effort: off, low, high or max.
    #[arg(long, value_name = "LEVEL")]
    pub effort: Option<Effort>,
    /// Working directory for the new session (default: the current directory).
    #[arg(long, value_name = "DIR", conflicts_with = "session")]
    pub cwd: Option<PathBuf>,
    /// Allow tool calls without asking, except those codado asks about every time (allow once
    /// only: its own data, browser hand-offs, payments, passwords, safety limits), which are denied.
    #[arg(long)]
    pub auto: bool,
    /// Print every event as one JSON object per line instead of text.
    #[arg(long)]
    pub json: bool,
    /// Continue an existing session instead of creating one.
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
    /// The prompt (several words are joined with spaces; `-` reads it from stdin).
    #[arg(value_name = "PROMPT", required = true, num_args = 1..)]
    pub prompt: Vec<String>,
}

#[derive(Args, Debug, Clone, Default)]
pub struct SessionsArgs {
    /// Print the sessions as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ForkArgs {
    /// The session to fork.
    pub session: String,
    /// Fork at this message (default: the whole chat).
    #[arg(long)]
    pub message: Option<String>,
    /// Keep the context before the message, leaving it out (default: up to and including it).
    #[arg(long, requires = "message")]
    pub before: bool,
    /// The fork's title.
    #[arg(long)]
    pub title: Option<String>,
}

#[derive(Args, Debug, Clone, Default)]
pub struct StopArgs {
    /// Cancel running turns immediately instead of letting them finish.
    #[arg(long)]
    pub now: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct UpdateArgs {
    /// Only check (the default: `codado update` never installs anything).
    #[arg(long)]
    pub check: bool,
    /// Print `{"current", "latest", "update_available", "url", "assets", ...}` as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct VersionArgs {
    /// Print `{"version", "commit", "commit_time", "dirty"}` as JSON.
    #[arg(long)]
    pub json: bool,
}

const SUBCOMMANDS: [&str; 8] = ["daemon", "run", "sessions", "stop", "upgrade", "update", "version", "providers"];

/// A one-word TUI prompt that is really a mistyped subcommand (`codado sesions`) would be sent to
/// the model; catch it. `codado -- <word>` bypasses the check.
pub fn mistyped_subcommand(prompt: &[String], raw_args: &[String]) -> Option<&'static str> {
    if prompt.len() != 1 || raw_args.iter().any(|a| a == "--") {
        return None;
    }
    let word = prompt[0].to_ascii_lowercase();
    // Short words ("top", "fun") are plausible prompts; only long command names are checked.
    if word.chars().count() < 4 || word.contains(char::is_whitespace) {
        return None;
    }
    SUBCOMMANDS
        .into_iter()
        .filter(|cmd| cmd.len() >= 5)
        .find(|cmd| edit_distance(&word, cmd) <= 1 || cmd.starts_with(word.as_str()))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("codado").chain(args.iter().copied()))
    }

    #[test]
    fn clap_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn bare_invocation_opens_tui() {
        let cli = parse(&[]).unwrap();
        assert!(cli.command.is_none());
        assert!(!cli.tui.new && cli.tui.prompt.is_empty());
    }

    #[test]
    fn tui_flags_and_multi_word_prompt() {
        let cli = parse(&["--new", "--model", "glm/glm-4.6", "--cwd", "C:\\My Projects\\x", "fix", "the", "bug"]).unwrap();
        assert!(cli.command.is_none());
        assert!(cli.tui.new);
        assert_eq!(cli.tui.model.unwrap().to_string(), "glm/glm-4.6");
        assert_eq!(cli.tui.cwd.unwrap(), PathBuf::from("C:\\My Projects\\x"));
        assert_eq!(cli.tui.prompt, vec!["fix", "the", "bug"]);
        let cli = parse(&["--session", "ses_01", "continue please"]).unwrap();
        assert_eq!(cli.tui.session.as_deref(), Some("ses_01"));
        assert_eq!(cli.tui.prompt, vec!["continue please"]);
    }

    #[test]
    fn new_and_session_conflict() {
        assert!(parse(&["--new", "--session", "ses_1"]).is_err());
    }

    #[test]
    fn invalid_model_is_rejected() {
        let err = parse(&["--model", "nonsense"]).unwrap_err();
        assert!(err.to_string().contains("provider/model"), "{err}");
    }

    #[test]
    fn daemon_subcommand() {
        let cli = parse(&["daemon", "--port", "8123", "--replace", "--detach"]).unwrap();
        match cli.command {
            Some(Cmd::Daemon(d)) => {
                assert_eq!(d.port, Some(8123));
                assert!(d.replace && d.detach && !d.foreground);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(parse(&["daemon", "--foreground"]).unwrap().command, Some(Cmd::Daemon(d)) if d.foreground));
        assert!(parse(&["daemon", "--port", "99999"]).is_err());
        assert!(parse(&["daemon", "--detach", "--foreground"]).is_err());
    }

    #[test]
    fn fork_subcommand() {
        let cli = parse(&["fork", "ses_1", "--message", "msg_1", "--before", "--title", "Try B"]).unwrap();
        match cli.command {
            Some(Cmd::Fork(f)) => {
                assert_eq!(f.session, "ses_1");
                assert_eq!(f.message.as_deref(), Some("msg_1"));
                assert!(f.before);
                assert_eq!(f.title.as_deref(), Some("Try B"));
            }
            other => panic!("{other:?}"),
        }
        assert!(parse(&["fork", "ses_1", "--before"]).is_err(), "--before needs a message");
    }

    #[test]
    fn run_subcommand() {
        let cli = parse(&[
            "run", "--model", "deepseek/deepseek-flash", "--effort", "max", "--auto", "--json", "explain", "this", "--cwd",
            "D:\\a b",
        ])
        .unwrap();
        match cli.command {
            Some(Cmd::Run(r)) => {
                assert_eq!(r.model.unwrap().to_string(), "deepseek/deepseek-flash");
                assert_eq!(r.effort, Some(Effort::Max));
                assert!(r.auto && r.json);
                assert_eq!(r.cwd, Some(PathBuf::from("D:\\a b")));
                assert_eq!(r.prompt, vec!["explain", "this"]);
                assert!(r.session.is_none());
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(parse(&["run"]).is_err(), "prompt is required");
        assert!(parse(&["run", "--effort", "extreme", "hi"]).is_err());
        assert!(parse(&["run", "--session", "ses_1", "--cwd", "x", "hi"]).is_err());
        assert!(matches!(parse(&["run", "-"]).unwrap().command, Some(Cmd::Run(r)) if r.prompt == vec!["-"]));
        // A prompt that starts with a dash needs `--`.
        assert!(matches!(parse(&["run", "--", "-v flag?"]).unwrap().command, Some(Cmd::Run(r)) if r.prompt == vec!["-v flag?"]));
    }

    #[test]
    fn other_subcommands() {
        assert!(matches!(parse(&["sessions"]).unwrap().command, Some(Cmd::Sessions(s)) if !s.json));
        assert!(matches!(parse(&["sessions", "--json"]).unwrap().command, Some(Cmd::Sessions(s)) if s.json));
        assert!(matches!(parse(&["stop"]).unwrap().command, Some(Cmd::Stop(s)) if !s.now));
        assert!(matches!(parse(&["stop", "--now"]).unwrap().command, Some(Cmd::Stop(s)) if s.now));
        assert!(matches!(parse(&["upgrade"]).unwrap().command, Some(Cmd::Upgrade)));
        assert!(matches!(parse(&["update"]).unwrap().command, Some(Cmd::Update(UpdateArgs { check: false, json: false }))));
        assert!(matches!(parse(&["update", "--check", "--json"]).unwrap().command, Some(Cmd::Update(UpdateArgs { check: true, json: true }))));
        assert!(matches!(parse(&["version", "--json"]).unwrap().command, Some(Cmd::Version(VersionArgs { json: true }))));
        assert!(matches!(parse(&["providers"]).unwrap().command, Some(Cmd::Providers { action: None })));
        let Some(Cmd::Providers { action: Some(ProvidersCmd::Add(a)) }) = parse(&["providers", "add", "box", "--url", "http://localhost:8000/v1", "--no-key"]).unwrap().command else {
            panic!("providers add")
        };
        assert_eq!((a.name.as_str(), a.url.as_deref(), a.no_key, a.key_stdin), ("box", Some("http://localhost:8000/v1"), true, false));
        assert!(parse(&["providers", "add", "groq", "--key-stdin", "--no-key"]).is_err());
        let Some(Cmd::Providers { action: Some(ProvidersCmd::Edit(e)) }) =
            parse(&["providers", "edit", "box", "--url", "https://box.example/v1", "--header", "X-Title=codado", "--header", "X-Secret", "--remove-header", "X-Old", "--no-curate"])
                .unwrap()
                .command
        else {
            panic!("providers edit")
        };
        assert_eq!((e.id.as_str(), e.url.as_deref(), e.no_curate, e.curate), ("box", Some("https://box.example/v1"), true, false));
        assert_eq!((e.headers, e.remove_headers), (vec!["X-Title=codado".to_owned(), "X-Secret".to_owned()], vec!["X-Old".to_owned()]));
        assert!(parse(&["providers", "edit", "box", "--curate", "--no-curate"]).is_err());
        assert!(parse(&["providers", "edit", "box", "--filter", "glm", "--no-filter"]).is_err());
    }

    #[test]
    fn tui_flags_do_not_mix_with_subcommands() {
        // After a TUI option the word is a prompt (main rejects it via `mistyped_subcommand`).
        let cli = parse(&["--new", "sessions"]).unwrap();
        assert!(cli.command.is_none());
        assert_eq!(cli.tui.prompt, vec!["sessions"]);
        assert_eq!(mistyped_subcommand(&cli.tui.prompt, &["codado".into(), "--new".into(), "sessions".into()]), Some("sessions"));
        assert!(parse(&["sessions", "--new"]).is_err());
    }

    #[test]
    fn detects_mistyped_subcommands() {
        let raw = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(mistyped_subcommand(&raw(&["sesions"]), &raw(&["codado", "sesions"])), Some("sessions"));
        assert_eq!(mistyped_subcommand(&raw(&["upgrad"]), &raw(&["codado", "upgrad"])), Some("upgrade"));
        assert_eq!(mistyped_subcommand(&raw(&["updat"]), &raw(&["codado", "updat"])), Some("update"));
        assert_eq!(mistyped_subcommand(&raw(&["daemn"]), &raw(&["codado", "daemn"])), Some("daemon"));
        assert_eq!(mistyped_subcommand(&raw(&["sesions"]), &raw(&["codado", "--", "sesions"])), None);
        assert_eq!(mistyped_subcommand(&raw(&["refactor"]), &raw(&["codado", "refactor"])), None);
        assert_eq!(mistyped_subcommand(&raw(&["fix", "it"]), &raw(&["codado", "fix", "it"])), None);
        assert_eq!(mistyped_subcommand(&raw(&["hi"]), &raw(&["codado", "hi"])), None);
        assert_eq!(mistyped_subcommand(&raw(&["top"]), &raw(&["codado", "top"])), None);
        assert_eq!(mistyped_subcommand(&raw(&["fun"]), &raw(&["codado", "fun"])), None);
    }
}
