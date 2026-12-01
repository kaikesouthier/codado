//! The terminal runtime: terminal setup/teardown, daemon connection, the event loop and the
//! action executor. Everything impure lives here; `App` stays testable.

use crate::app::{Action, ActionResult, App, AppConfig, ImageSupport, StartupOptions};
use crate::clipboard::{self, ClipboardContent};
use crate::mentions;
use crate::status::ConnState;
use crate::TuiOptions;
use anyhow::{Context, anyhow};
use codado_client::{Client, ClientEvent, ConnectOptions};
use codado_core::{AttachmentId, SessionId};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
    EnableMouseCapture, EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};
use crossterm::{cursor, execute, queue};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::thread::{ResizeRequest, ResizeResponse};
use std::io::{Stdout, Write, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const FRAME: Duration = Duration::from_micros(16_667);
const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;

static MOUSE_ON: AtomicBool = AtomicBool::new(false);
static KBD_ON: AtomicBool = AtomicBool::new(false);
static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Best-effort terminal restore, safe to call more than once (normal exit, error, panic).
fn restore_terminal() {
    if !TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut out = stdout();
    if KBD_ON.swap(false, Ordering::SeqCst) {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    if MOUSE_ON.swap(false, Ordering::SeqCst) {
        let _ = execute!(out, DisableMouseCapture);
    }
    let _ = execute!(out, DisableBracketedPaste, LeaveAlternateScreen, cursor::Show);
    let _ = disable_raw_mode();
    let _ = out.flush();
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter(mouse: bool) -> anyhow::Result<Self> {
        install_panic_hook();
        enable_raw_mode().context("cannot enable raw mode (is this a terminal?)")?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        let mut out = stdout();
        execute!(out, EnterAlternateScreen, EnableBracketedPaste).context("terminal setup failed")?;
        if mouse && execute!(out, EnableMouseCapture).is_ok() {
            MOUSE_ON.store(true, Ordering::SeqCst);
        }
        if matches!(crossterm::terminal::supports_keyboard_enhancement(), Ok(true))
            && execute!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)).is_ok()
        {
            KBD_ON.store(true, Ordering::SeqCst);
        }
        let terminal = Terminal::new(CrosstermBackend::new(out)).context("cannot initialize the terminal")?;
        Ok(Self { terminal })
    }

    fn draw(&mut self, app: &mut App) -> anyhow::Result<()> {
        if app.take_full_redraw() {
            self.terminal.clear()?;
        }
        queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
        self.terminal.draw(|f| app.draw(f))?;
        execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)?;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn install_panic_hook() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        prev(info);
    }));
}

/// Picks the image protocol without blocking startup on terminals that never answer queries.
fn detect_picker() -> Picker {
    if let Ok(forced) = std::env::var("CODADO_IMAGE_PROTOCOL") {
        let mut p = Picker::halfblocks();
        let t = match forced.to_ascii_lowercase().as_str() {
            "sixel" => Some(ProtocolType::Sixel),
            "kitty" => Some(ProtocolType::Kitty),
            "iterm2" | "iterm" => Some(ProtocolType::Iterm2),
            "halfblocks" | "blocks" => Some(ProtocolType::Halfblocks),
            _ => None,
        };
        if let Some(t) = t {
            p.set_protocol_type(t);
            return p;
        }
    }
    // Windows Terminal ≥ 1.22 renders Sixel with a virtual 10×20 cell; ConPTY does not
    // reliably relay query replies, so trust the environment there.
    if std::env::var_os("WT_SESSION").is_some() {
        let mut p = Picker::halfblocks();
        p.set_protocol_type(ProtocolType::Sixel);
        return p;
    }
    if cfg!(windows) {
        return Picker::halfblocks();
    }
    let opts = ratatui_image::picker::cap_parser::QueryStdioOptions { timeout: Duration::from_millis(400), ..Default::default() };
    match Picker::from_query_stdio_with_options(opts) {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!("image protocol detection failed: {e}");
            Picker::halfblocks()
        }
    }
}

/// 24-bit color unless the environment says otherwise. Windows Terminal and conhost (Win10+)
/// do truecolor without advertising it; Apple Terminal and bare `*-256color` TERMs do not.
fn detect_color_depth(env: impl Fn(&str) -> Option<String>) -> codado_view::ColorDepth {
    use codado_view::ColorDepth;
    if let Some(forced) = env("CODADO_COLORS") {
        return if forced.contains("256") { ColorDepth::Ansi256 } else { ColorDepth::TrueColor };
    }
    let colorterm = env("COLORTERM").unwrap_or_default().to_ascii_lowercase();
    if colorterm.contains("truecolor") || colorterm.contains("24bit") || env("WT_SESSION").is_some() {
        return ColorDepth::TrueColor;
    }
    if env("TERM_PROGRAM").as_deref() == Some("Apple_Terminal") {
        return ColorDepth::Ansi256;
    }
    match env("TERM") {
        Some(t) if t.contains("direct") || t.contains("truecolor") || t.contains("kitty") || t.contains("wezterm") => {
            ColorDepth::TrueColor
        }
        Some(t) if t.contains("256color") && !cfg!(windows) && env("TERM_PROGRAM").is_none() => ColorDepth::Ansi256,
        _ => ColorDepth::TrueColor,
    }
}

struct TimerResolution {
    raised: bool,
}

impl TimerResolution {
    /// Windows quantizes timers to ~15.6 ms; 1 ms resolution while streaming keeps frames smooth.
    fn set(&mut self, high: bool) {
        if high == self.raised {
            return;
        }
        #[cfg(windows)]
        // SAFETY: plain winmm calls with a constant argument; begin/end are kept balanced.
        unsafe {
            if high {
                windows_sys::Win32::Media::timeBeginPeriod(1);
            } else {
                windows_sys::Win32::Media::timeEndPeriod(1);
            }
        }
        self.raised = high;
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        self.set(false);
    }
}

async fn recv_opt<T>(rx: &mut Option<mpsc::UnboundedReceiver<T>>) -> Option<T> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

pub async fn run(opts: TuiOptions) -> anyhow::Result<()> {
    let ui = codado_core::config::UiConfig::default();
    // Compiles syntax definitions off the UI thread so the first code block draws fast.
    let _ = std::thread::Builder::new().name("codado-highlight".into()).spawn(codado_view::preload_highlighting);
    let mut term = TerminalGuard::enter(ui.mouse)?;
    let mut app = App::new(AppConfig {
        cwd: opts.cwd.clone(),
        collapse_reasoning: ui.collapse_reasoning,
        mouse: ui.mouse,
        inline_images: ui.inline_images,
        default_model: opts.model.clone(),
    });
    app.set_color_depth(detect_color_depth(|k| std::env::var(k).ok()));
    app.set_startup(StartupOptions {
        session: opts.session.clone(),
        new_session: opts.new_session,
        model: opts.model.clone(),
        initial_prompt: opts.initial_prompt.clone(),
    });
    term.draw(&mut app)?;

    let connect_opts = ConnectOptions {
        client_name: format!("codado-tui/{}", codado_core::VERSION),
        spawn_exe: Some(opts.exe.clone()),
        ..ConnectOptions::default()
    };
    let mut connecting = tokio::spawn(Client::connect(connect_opts));

    // Must run before EventStream starts reading stdin; may wait for terminal replies.
    let picker = tokio::task::spawn_blocking(detect_picker).await.unwrap_or_else(|_| Picker::halfblocks());
    let (enc_tx, enc_rx) = std::sync::mpsc::channel::<ResizeRequest>();
    let (encoded_tx, mut encoded_rx) = mpsc::unbounded_channel::<ResizeResponse>();
    std::thread::Builder::new()
        .name("codado-image-encode".into())
        .spawn(move || {
            while let Ok(req) = enc_rx.recv() {
                match req.resize_encode() {
                    Ok(resp) => {
                        if encoded_tx.send(resp).is_err() {
                            break;
                        }
                    }
                    Err(e) => tracing::debug!("image encode failed: {e}"),
                }
            }
        })
        .context("cannot start the image encoder thread")?;
    app.set_image_support(ImageSupport { picker, encoder: enc_tx });

    let mut events = EventStream::new();
    let (res_tx, mut res_rx) = mpsc::unbounded_channel::<ActionResult>();
    let mut client: Option<Client> = None;
    let mut client_rx: Option<mpsc::UnboundedReceiver<ClientEvent>> = None;
    let mut ordered: Option<mpsc::UnboundedSender<Action>> = None;
    let mut lane_handle: Option<tokio::task::JoinHandle<()>> = None;
    let mut waiting: Vec<Action> = Vec::new();
    let mut is_connecting = true;
    let mut tick = tokio::time::interval(FRAME);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_frame = Instant::now();
    let mut timer = TimerResolution { raised: false };
    let cwd = opts.cwd.clone();

    loop {
        let mut actions: Vec<Action> = Vec::new();
        let wants_tick = app.wants_tick();
        tokio::select! {
            biased;
            joined = &mut connecting, if is_connecting => {
                is_connecting = false;
                let (c, rx) = joined.context("daemon connection task failed")?.context("cannot connect to the codado daemon")?;
                let (lane, handle) = spawn_ordered_lane(c.clone(), res_tx.clone(), cwd.clone());
                ordered = Some(lane);
                lane_handle = Some(handle);
                client = Some(c);
                client_rx = Some(rx);
                app.set_connection(ConnState::Connected);
                actions.extend(app.startup_actions());
                actions.append(&mut waiting);
            }
            ev = recv_opt(&mut client_rx) => match ev {
                Some(ev) => {
                    actions.extend(app.on_client_event(ev));
                    if let Some(rx) = client_rx.as_mut() {
                        drain_client(rx, &mut app, &mut actions);
                    }
                }
                None => {
                    client_rx = None;
                    app.set_connection(ConnState::Disconnected);
                }
            },
            ev = events.next() => match ev {
                Some(Ok(ev)) => {
                    actions.extend(app.on_terminal_event(ev));
                    // Coalesce input bursts (pastes arrive as thousands of keys on Windows), but
                    // keep drawing at least every ~10 ms of work.
                    // `poll!` uses this task's waker: crossterm's EventStream only remembers the
                    // waker of the poll that went pending, so a no-op waker would lose input.
                    let start = Instant::now();
                    while start.elapsed() < Duration::from_millis(10) {
                        match futures::poll!(events.next()) {
                            Poll::Ready(Some(Ok(ev))) => actions.extend(app.on_terminal_event(ev)),
                            Poll::Ready(Some(Err(e))) => return Err(anyhow!(e).context("terminal input failed")),
                            Poll::Ready(None) | Poll::Pending => break,
                        }
                    }
                }
                Some(Err(e)) => return Err(anyhow!(e).context("terminal input failed")),
                None => break,
            },
            Some(res) = res_rx.recv() => {
                apply_result(res, client_rx.as_mut(), &mut app, &mut actions);
                while let Ok(res) = res_rx.try_recv() {
                    apply_result(res, client_rx.as_mut(), &mut app, &mut actions);
                }
            }
            Some(resp) = encoded_rx.recv() => app.on_image_encoded(resp),
            _ = tick.tick(), if wants_tick => {
                app.tick();
                actions.extend(app.take_actions());
            }
        }

        // Whatever branch woke us, the frame shows every event already received.
        if let Some(rx) = client_rx.as_mut() {
            drain_client(rx, &mut app, &mut actions);
        }
        for action in actions {
            match action {
                Action::Quit => {}
                a if client.is_none() => waiting.push(a),
                a => dispatch(a, client.as_ref(), ordered.as_ref(), &res_tx, &cwd),
            }
        }
        if app.should_quit() {
            break;
        }
        timer.set(app.is_streaming());
        if app.needs_redraw() && last_frame.elapsed() >= FRAME {
            term.draw(&mut app)?;
            last_frame = Instant::now();
        }
    }
    drop(term);
    // Let commands already queued (a message sent right before quitting) reach the daemon.
    drop(ordered);
    if let Some(h) = lane_handle {
        let _ = tokio::time::timeout(Duration::from_millis(1500), h).await;
    }
    Ok(())
}

/// Every client event goes through `App::on_client_event`, in channel order: the app numbers them
/// to place snapshots in the stream.
fn drain_client(rx: &mut mpsc::UnboundedReceiver<ClientEvent>, app: &mut App, actions: &mut Vec<Action>) {
    // Bounded so a flood of deltas cannot starve input handling. Correctness does not depend on
    // it: snapshots are placed by stream position, whenever their events are applied.
    for _ in 0..4096 {
        match rx.try_recv() {
            Ok(ev) => actions.extend(app.on_client_event(ev)),
            Err(_) => break,
        }
    }
}

/// Feeds one action result to the app, after every client event queued so far. The client
/// forwards the daemon's events in socket order before it releases a response, so every event
/// sent before this response is queued by now. Correctness does not need them first (a synced
/// snapshot replays the logged events after its stream position and makes the app skip the ones
/// it already holds), but the frame that shows the snapshot is then current.
fn apply_result(
    res: ActionResult,
    rx: Option<&mut mpsc::UnboundedReceiver<ClientEvent>>,
    app: &mut App,
    actions: &mut Vec<Action>,
) {
    if let Some(rx) = rx {
        // Everything queued on entry, however much; whatever arrives meanwhile can wait.
        for _ in 0..rx.len() {
            match rx.try_recv() {
                Ok(ev) => actions.extend(app.on_client_event(ev)),
                Err(_) => break,
            }
        }
    }
    actions.extend(app.on_action_result(res));
}

/// Small daemon commands run strictly in order (a send must not overtake a model switch);
/// slow or independent work runs in its own task.
fn dispatch(
    action: Action,
    client: Option<&Client>,
    ordered: Option<&mpsc::UnboundedSender<Action>>,
    res_tx: &mpsc::UnboundedSender<ActionResult>,
    cwd: &str,
) {
    let Some(client) = client.cloned() else { return };
    let heavy = matches!(
        action,
        Action::AttachPath { .. }
            | Action::PasteClipboard { .. }
            | Action::UploadAttachment { .. }
            | Action::DownloadAttachment { .. }
            | Action::IndexFiles { .. }
            | Action::RefreshModels
            | Action::Abort(_)
            | Action::CompactSession { .. }
            | Action::ForkSession { .. }
            | Action::OpenSession(_)
            | Action::RefreshSession(_)
    );
    let action = match ordered {
        Some(lane) if !heavy => match lane.send(action) {
            Ok(()) => return,
            // The lane ended (it never should): run the command on its own instead.
            Err(mpsc::error::SendError(a)) => a,
        },
        _ => action,
    };
    let tx = res_tx.clone();
    let cwd = cwd.to_owned();
    tokio::spawn(async move {
        for r in execute(&client, action, &cwd).await {
            let _ = tx.send(r);
        }
    });
}

fn spawn_ordered_lane(
    client: Client,
    res_tx: mpsc::UnboundedSender<ActionResult>,
    cwd: String,
) -> (mpsc::UnboundedSender<Action>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<Action>();
    let handle = tokio::spawn(async move {
        while let Some(action) = rx.recv().await {
            for r in execute(&client, action, &cwd).await {
                // The UI may already be gone at exit; keep delivering the queued commands.
                let _ = res_tx.send(r);
            }
        }
    });
    (tx, handle)
}

async fn attach_file(client: &Client, session_id: Option<SessionId>, path: String, cwd: String) -> ActionResult {
    let p = path.clone();
    let read = tokio::task::spawn_blocking(move || clipboard::read_local_file(&p, &cwd, MAX_ATTACHMENT_BYTES)).await;
    let file = match read {
        Ok(Ok(f)) => f,
        Ok(Err(e)) => return ActionResult::AttachFailed { path, error: e },
        Err(e) => return ActionResult::AttachFailed { path, error: e.to_string() },
    };
    match client.upload_attachment(session_id.as_ref(), &file.name, &file.mime, file.bytes).await {
        Ok(mut meta) => {
            meta.source_path = Some(path);
            ActionResult::Attached(meta)
        }
        Err(e) => ActionResult::AttachFailed { path, error: e.to_string() },
    }
}

async fn download_image(client: &Client, id: AttachmentId) -> ActionResult {
    let bytes = match client.download_attachment(&id).await {
        Ok(b) => b,
        Err(e) => return ActionResult::ImageFailed { id, error: format!("download failed: {e}") },
    };
    match tokio::task::spawn_blocking(move || image::load_from_memory(&bytes)).await {
        Ok(Ok(img)) => ActionResult::ImageLoaded { id, image: Arc::new(img) },
        Ok(Err(e)) => ActionResult::ImageFailed { id, error: format!("cannot decode image: {e}") },
        Err(e) => ActionResult::ImageFailed { id, error: e.to_string() },
    }
}

pub(crate) async fn execute(client: &Client, action: Action, cwd: &str) -> Vec<ActionResult> {
    let err = |what: &str, e: &dyn std::fmt::Display| vec![ActionResult::Error(format!("{what}: {e}"))];
    match action {
        Action::Quit => vec![],
        Action::ListSessions => match client.list_sessions().await {
            Ok(s) => vec![ActionResult::Sessions(s)],
            Err(e) => err("cannot list sessions", &e),
        },
        Action::ListModels => match client.list_models().await {
            Ok(m) => vec![ActionResult::Models(m)],
            Err(e) => err("cannot list models", &e),
        },
        Action::RefreshModels => match client.refresh_models().await {
            Ok(m) => vec![ActionResult::Models(m), ActionResult::Info("model list refreshed".into())],
            Err(e) => err("cannot refresh models", &e),
        },
        Action::CreateSession { cwd, model } => match client.create_session(cwd, model, None).await {
            Ok(s) => vec![ActionResult::SessionCreated(s)],
            Err(e) => err("cannot create a session", &e),
        },
        // Snapshots carry their place in the event stream: the session's events keep coming while
        // the response travels, and the app replays the ones after it (see `app::resync`).
        Action::OpenSession(id) => {
            if let Err(e) = client.subscribe(&id).await {
                return vec![ActionResult::OpenFailed { id, error: e.to_string() }];
            }
            match client.get_session_synced(&id).await {
                Ok(s) => vec![ActionResult::SyncedSnapshot(s)],
                Err(e) => vec![ActionResult::OpenFailed { id, error: e.to_string() }],
            }
        }
        Action::RefreshSession(id) => match client.get_session_synced(&id).await {
            Ok(s) => vec![ActionResult::SyncedSnapshot(s)],
            Err(e) => vec![ActionResult::RefreshFailed { id, error: e.to_string() }],
        },
        Action::CloseSession(id) => {
            if let Err(e) = client.unsubscribe(&id).await {
                tracing::debug!("unsubscribe {id} failed: {e}");
            }
            vec![]
        }
        Action::SendMessage { session_id, text, attachments, delivery } => {
            match client.send_message(&session_id, text, attachments, delivery).await {
                Ok(_) => vec![],
                Err(e) => err("message not sent", &e),
            }
        }
        Action::UploadAttachment { session_id, name, mime, bytes } => {
            match client.upload_attachment(session_id.as_ref(), &name, &mime, bytes).await {
                Ok(meta) => vec![ActionResult::Attached(meta)],
                Err(e) => err("upload failed", &e),
            }
        }
        Action::AttachPath { session_id, path } => vec![attach_file(client, session_id, path, cwd.to_owned()).await],
        Action::PasteClipboard { session_id } => match tokio::task::spawn_blocking(clipboard::read_clipboard).await {
            Ok(Ok(ClipboardContent::Image { png, width, height })) => {
                let name = format!("clipboard-{width}x{height}.png");
                match client.upload_attachment(session_id.as_ref(), &name, "image/png", png).await {
                    Ok(meta) => vec![ActionResult::Attached(meta)],
                    Err(e) => err("image upload failed", &e),
                }
            }
            Ok(Ok(ClipboardContent::Files(files))) => {
                let mut out = Vec::new();
                for f in files {
                    out.push(attach_file(client, session_id.clone(), f.to_string_lossy().into_owned(), cwd.to_owned()).await);
                }
                out
            }
            Ok(Ok(ClipboardContent::Text(t))) => vec![ActionResult::PastedText(t)],
            Ok(Ok(ClipboardContent::Empty)) => vec![ActionResult::Info("the clipboard is empty".into())],
            Ok(Err(e)) => err("clipboard", &e),
            Err(e) => err("clipboard", &e),
        },
        // The daemon removes the session's queued messages on abort and hands them back.
        Action::Abort(id) => match client.abort_returning_queue(&id).await {
            Ok(messages) if messages.is_empty() => vec![],
            Ok(messages) => vec![ActionResult::QueueReturned { session_id: id, messages }],
            Err(e) => err("abort failed", &e),
        },
        Action::RespondPermission { request_id, decision, note } => {
            match client.respond_permission(&request_id, decision, note).await {
                Ok(()) => vec![],
                Err(e) => err("permission reply failed", &e),
            }
        }
        Action::SetModel { session_id, model, effort } => match client.set_model(&session_id, model, effort).await {
            Ok(()) => vec![],
            Err(e) => err("cannot change the model", &e),
        },
        Action::SetPermissionMode { session_id, mode } => match client.set_permission_mode(&session_id, mode).await {
            Ok(()) => vec![],
            Err(e) => err("cannot change the permission mode", &e),
        },
        Action::CompactSession { session_id, focus } => match client.compact_session(&session_id, focus).await {
            Ok(_) => vec![],
            Err(e) => err("compact failed", &e),
        },
        Action::ForkSession { session_id, message_id } => {
            match client.fork_session(&session_id, &message_id, codado_core::protocol::ForkPosition::After, None).await {
                Ok(r) => vec![ActionResult::SessionCreated(r.session)],
                Err(e) => err("fork failed", &e),
            }
        }
        Action::RewindSession { session_id, message_id } => {
            match client.discard_messages(&session_id, &message_id, codado_core::protocol::DiscardScope::FromHere, true).await {
                Ok(r) => r.draft.map(|d| ActionResult::PastedText(d.text)).into_iter().collect(),
                Err(e) => err("rewind failed", &e),
            }
        }
        Action::RenameSession { session_id, title } => match client.rename_session(&session_id, title).await {
            Ok(()) => vec![],
            Err(e) => err("rename failed", &e),
        },
        Action::DeleteSession(id) => match client.delete_session(&id).await {
            Ok(()) => vec![],
            Err(e) => err("delete failed", &e),
        },
        Action::DownloadAttachment { id } => vec![download_image(client, id).await],
        Action::IndexFiles { root } => {
            let r = root.clone();
            match tokio::task::spawn_blocking(move || mentions::walk_files(std::path::Path::new(&r), mentions::MAX_FILES)).await {
                Ok(files) => vec![ActionResult::Files { root, files }],
                Err(e) => err("file index failed", &e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codado_view::ColorDepth;

    fn depth(vars: &[(&str, &str)]) -> ColorDepth {
        detect_color_depth(|k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned()))
    }

    #[test]
    fn color_depth_detection() {
        assert_eq!(depth(&[]), ColorDepth::TrueColor);
        assert_eq!(depth(&[("WT_SESSION", "x"), ("TERM", "xterm-256color")]), ColorDepth::TrueColor);
        assert_eq!(depth(&[("COLORTERM", "truecolor"), ("TERM", "xterm-256color")]), ColorDepth::TrueColor);
        assert_eq!(depth(&[("TERM_PROGRAM", "Apple_Terminal"), ("TERM", "xterm-256color")]), ColorDepth::Ansi256);
        assert_eq!(depth(&[("CODADO_COLORS", "256"), ("COLORTERM", "truecolor")]), ColorDepth::Ansi256);
        assert_eq!(depth(&[("TERM", "xterm-direct")]), ColorDepth::TrueColor);
        if !cfg!(windows) {
            assert_eq!(depth(&[("TERM", "screen-256color")]), ColorDepth::Ansi256);
        }
    }
}
