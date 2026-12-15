//! The ratatui terminal client. PUBLIC API CONTRACT.
//!
//! `App` is pure state + rendering: it consumes client events, terminal events and action
//! results, and emits `Action`s that the runtime (`run`) executes against the daemon through
//! `codado-client`. Snapshot tests drive `App` directly with a `TestBackend`.

pub mod app;
pub mod clipboard;
pub mod commands;
pub mod editor;
pub mod fuzzy;
mod mcp;
pub mod mentions;
pub mod overlays;
pub mod paste;
mod runtime;
mod screen;
pub mod sidebar;
pub mod snapshot;
pub mod status;
pub mod theme;

pub use app::{Action, ActionResult, App, AppConfig, ImageSupport, StartupOptions};
pub use status::ConnState;

use codado_core::{ModelRef, SessionId};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct TuiOptions {
    /// Path of the `codado` executable, used to auto-spawn the daemon.
    pub exe: PathBuf,
    /// Working directory for new sessions.
    pub cwd: String,
    /// Open this session instead of the most recent one for `cwd`.
    pub session: Option<SessionId>,
    /// Always start a fresh session.
    pub new_session: bool,
    pub model: Option<ModelRef>,
    /// Sent as the first message once the session is open.
    pub initial_prompt: Option<String>,
}

/// Enters the alternate screen, connects (spawning the daemon if needed), runs the event loop,
/// and restores the terminal on exit, error or panic.
pub async fn run(opts: TuiOptions) -> anyhow::Result<()> {
    runtime::run(opts).await
}

/// Performs one [`Action`] against the daemon and returns what to feed back into
/// [`App::on_action_result`]. This is exactly what `run` does for every action; it is public so
/// tests, benches and other front ends can drive an `App` without a terminal. Relative paths
/// resolve against `cwd`. `Action::Quit` does nothing.
pub async fn execute_action(client: &codado_client::Client, action: Action, cwd: &str) -> Vec<ActionResult> {
    runtime::execute(client, action, cwd).await
}
