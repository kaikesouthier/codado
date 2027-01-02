//! `codado` CLI entry point.
//!   codado [--new] [--session <id>] [--model provider/model] [--cwd DIR] [prompt]  → TUI (autostarts daemon)
//!   codado daemon [--port N] [--replace] [--detach]                              → run the daemon
//!   codado run [--model ..] [--effort ..] [--cwd ..] [--auto] [--json] [--session ID] "<prompt>"
//!                                                                                → headless, streams to stdout
//!   codado sessions [--json]                                                     → list sessions
//!   codado stop [--now]                                                          → stop the daemon
//!   codado upgrade                                                               → live-replace the running daemon
//!   codado update [--check] [--json]                                             → is a newer release out?
//!   codado version [--json]                                                      → version and build commit
//!   codado providers [list|presets|add|remove|test]                              → model providers

mod buildinfo;
mod cli;
mod fmt;
mod headless;
mod logging;
mod manage;
mod providers;
mod ssh;
mod term;
mod update;

use anyhow::Context;
use clap::Parser;
use cli::{Cli, Cmd, TuiArgs};
use logging::LogMode;
use std::future::Future;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    // What the `ssh` in an agent's shell runs (codado-ssh): its arguments are ssh's, not codado's.
    #[cfg(windows)]
    if let Some(code) = codado_ssh::win::by_name() {
        std::process::exit(code);
    }
    let mut args = std::env::args_os().skip(1);
    if let Some(name) = args.next().filter(|a| a.to_str().is_some_and(|a| a.ends_with("-stand-in")))
        && let Some(code) = codado_ssh::shim::run(&name.to_string_lossy(), args.collect())
    {
        return code;
    }
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => code,
        Err(e) => {
            // Error chains carry text from the daemon, a provider or a file name: show control
            // characters instead of letting the terminal act on them.
            eprintln!("codado: {}", fmt::sanitize_text(&format!("{e:#}")));
            ExitCode::from(1)
        }
    }
}

/// Says so on stderr when codado runs inside a packaged Windows app's container: that codado reads
/// another config.toml and keeps other sessions than one started from an ordinary terminal.
fn warn_if_in_app_container() {
    if let Some(package) = codado_core::paths::app_container() {
        eprintln!("codado: warning: {}", fmt::sanitize_text(&codado_core::paths::app_container_note(&package)));
    }
}

fn dispatch(cli: Cli) -> anyhow::Result<ExitCode> {
    // The status and management commands (the TUI and `run` have their own output to keep clean).
    if matches!(
        cli.command,
        Some(Cmd::Daemon(_) | Cmd::Sessions(_) | Cmd::Stop(_) | Cmd::Upgrade | Cmd::Update(_) | Cmd::Version(_) | Cmd::Providers { .. })
    ) {
        warn_if_in_app_container();
    }
    match cli.command {
        None => tui(cli.tui),
        Some(Cmd::Daemon(args)) if args.detach => {
            let _log = logging::init(LogMode::Cli);
            block_on(manage::daemon_detach(&args))
        }
        Some(Cmd::Daemon(args)) => {
            let _log = logging::init(LogMode::Daemon);
            block_on(manage::daemon_foreground(&args))
        }
        Some(Cmd::Run(args)) => {
            let _log = logging::init(LogMode::Cli);
            block_on(headless::run(args))
        }
        Some(Cmd::Sessions(args)) => {
            let _log = logging::init(LogMode::Cli);
            block_on(manage::sessions(&args))
        }
        Some(Cmd::Fork(args)) => {
            let _log = logging::init(LogMode::Cli);
            block_on(manage::fork(&args))
        }
        Some(Cmd::Stop(args)) => {
            let _log = logging::init(LogMode::Cli);
            block_on(manage::stop(&args))
        }
        Some(Cmd::Upgrade) => {
            let _log = logging::init(LogMode::Cli);
            block_on(manage::upgrade())
        }
        Some(Cmd::Update(args)) => {
            let _log = logging::init(LogMode::Cli);
            block_on(update::run(&args))
        }
        Some(Cmd::Version(args)) => {
            buildinfo::print(args.json);
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::Providers { action }) => {
            let _log = logging::init(LogMode::Cli);
            block_on(providers::run(action))
        }
    }
}

fn tui(args: TuiArgs) -> anyhow::Result<ExitCode> {
    let raw: Vec<String> = std::env::args().collect();
    if let Some(cmd) = cli::mistyped_subcommand(&args.prompt, &raw) {
        let word = &args.prompt[0];
        if word.eq_ignore_ascii_case(cmd) {
            anyhow::bail!(
                "`{cmd}` is a command and cannot follow TUI options; run `codado {cmd}`, or `codado -- {word}` to send it as a prompt"
            );
        }
        anyhow::bail!("unknown command `{word}` (did you mean `codado {cmd}`?); to send it as a prompt run `codado -- {word}`");
    }
    let _log = logging::init(LogMode::Tui);
    let exe = std::env::current_exe().context("cannot locate the codado executable")?;
    let cwd = headless::resolve_cwd(args.cwd.as_deref())?;
    let prompt = args.prompt.join(" ");
    let opts = codado_tui::TuiOptions {
        exe,
        cwd,
        session: args.session.map(codado_core::SessionId::from),
        new_session: args.new,
        model: args.model,
        initial_prompt: (!prompt.trim().is_empty()).then_some(prompt),
    };
    block_on(async move {
        codado_tui::run(opts).await?;
        Ok(ExitCode::SUCCESS)
    })
}

/// Runs `fut` on a fresh multi-threaded runtime. Blocking helpers still running at the end
/// (e.g. a stdin reader) must not keep the process alive.
fn block_on<F>(fut: F) -> anyhow::Result<ExitCode>
where
    F: Future<Output = anyhow::Result<ExitCode>>,
{
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("codado")
        .build()
        .context("cannot start the async runtime")?;
    let result = rt.block_on(fut);
    rt.shutdown_timeout(Duration::from_millis(200));
    result
}
