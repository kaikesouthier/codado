//! The user's terminals: real shells on a pseudo console, each belonging to a session. They run in
//! the daemon, so they outlive the window; the desktop app shows them in a pane
//! (docs/TERMINAL_PLAN.md) and the `terminal` tool lets the session's agent read them.
//!
//! A terminal keeps the last [`RING`] bytes it printed. A viewer ([`view`]) reads from that, as
//! fast as its client acknowledges, so a command that prints without end never piles up anywhere.
//! A `vt100` screen follows along for what needs the text: the tool, and finding the prompt.
//!
//! [`run`] is the Run button on a command in the chat. It types only at an empty prompt: a terminal
//! where a program runs or something is half typed is left alone and another one is used.

mod procs;
mod tool;

pub use tool::{NAME, TerminalTool};

use crate::shell::ShellKind;
use codado_core::SessionId;
use codado_core::config::ShellConfig;
use codado_core::protocol::{TerminalInfo, TerminalShell};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Output kept per terminal for a client that attaches later.
const RING: usize = 1024 * 1024;
/// Most bytes of one `terminal_output`.
const CHUNK: usize = 48 * 1024;
/// Most bytes sent ahead of what the client acknowledged.
const WINDOW: u64 = 256 * 1024;
/// Lines of scrollback the tool can read.
const SCROLLBACK: usize = 5_000;
/// Terminals per session, and in all.
const PER_SESSION: usize = 12;
const IN_ALL: usize = 64;
/// Most characters of a command the Run button types.
const MAX_COMMAND: usize = 16_000;
/// How long output must rest before a shell counts as waiting.
const QUIET: Duration = Duration::from_millis(250);
/// How long after its last output a shell may still be about to show its prompt.
const PROMPT_SETTLES: Duration = Duration::from_millis(700);
/// How long a new shell must rest before a line that does not look like a prompt counts as one.
const OWN_PROMPT: Duration = Duration::from_millis(1_500);
/// How long a new shell gets to show its prompt (a slow profile) before the command is typed anyway.
const PROMPT_WAIT: Duration = Duration::from_secs(12);

/// Told when a terminal opens, changes or is gone (`true`).
pub type Listener = Arc<dyn Fn(TerminalInfo, bool) + Send + Sync>;

/// Where and how a terminal opens.
#[derive(Clone)]
pub struct OpenSpec {
    pub session: SessionId,
    pub cwd: PathBuf,
    /// `powershell`, `bash`, `cmd`, `sh`; `None`: the default one.
    pub shell: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub config: ShellConfig,
    pub listener: Listener,
}

struct State {
    ring: VecDeque<u8>,
    /// Offset of the ring's first byte in all the terminal printed.
    start: u64,
    screen: vt100::Parser<Titles>,
    /// The user typed something at the prompt and did not press Enter.
    typed: bool,
    /// The line of the first prompt.
    prompt: Option<String>,
    /// What the user types while a Run waits for the new shell's prompt: it follows the command.
    held: Option<String>,
    last_output: Instant,
    /// The end of the last chunk, for a query cut in two.
    tail: Vec<u8>,
    exit: Option<i64>,
    closed: bool,
}

#[derive(Default)]
struct Titles {
    title: String,
}

impl vt100::Callbacks for Titles {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let t = String::from_utf8_lossy(title);
        self.title = t.chars().filter(|c| !c.is_control()).take(120).collect::<String>().trim().to_owned();
    }
}

struct Terminal {
    id: String,
    session: SessionId,
    shell: &'static str,
    kind: ShellKind,
    label: String,
    cwd: String,
    pid: Option<u32>,
    state: Mutex<State>,
    /// Moves on with everything a viewer may have to send.
    changed: watch::Sender<u64>,
    input: std::sync::mpsc::Sender<Vec<u8>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    listener: Listener,
    /// One Run at a time picks and types.
    running: tokio::sync::Mutex<()>,
}

static ALL: LazyLock<Mutex<Vec<Arc<Terminal>>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static NEXT: AtomicU64 = AtomicU64::new(1);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn find(id: &str) -> Result<Arc<Terminal>, String> {
    lock(&ALL).iter().find(|t| t.id == id).cloned().ok_or_else(|| format!("There is no terminal {id}; it was closed."))
}

fn of_session(session: &SessionId) -> Vec<Arc<Terminal>> {
    lock(&ALL).iter().filter(|t| t.session == *session).cloned().collect()
}

fn size(cols: u16, rows: u16) -> (NonZeroU16, NonZeroU16) {
    let cols = NonZeroU16::new(cols.clamp(20, 500)).unwrap_or(NonZeroU16::MIN);
    let rows = NonZeroU16::new(rows.clamp(4, 300)).unwrap_or(NonZeroU16::MIN);
    (rows, cols)
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    let (rows, cols) = size(cols, rows);
    PtySize { rows: rows.get(), cols: cols.get(), pixel_width: 0, pixel_height: 0 }
}

impl Terminal {
    fn info(&self) -> TerminalInfo {
        let st = lock(&self.state);
        self.info_of(&st)
    }

    fn info_of(&self, st: &State) -> TerminalInfo {
        TerminalInfo {
            id: self.id.clone(),
            session_id: self.session.clone(),
            shell: self.shell.to_owned(),
            label: self.label.clone(),
            title: st.screen.callbacks().title.clone(),
            cwd: self.cwd.clone(),
            running: st.exit.is_none(),
            exit_code: st.exit,
        }
    }

    fn touch(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    fn write(&self, data: &[u8]) {
        let _ = self.input.send(data.to_vec());
    }

    /// Takes in what the shell printed.
    fn printed(&self, bytes: &[u8]) {
        let mut answers = String::new();
        let retitled = {
            let mut st = lock(&self.state);
            let before = st.screen.callbacks().title.clone();
            // Questions a program asks its terminal are answered here, never by the client's emulator:
            // there may be no client, one that shows another tab, or two. Windows' pseudo console
            // waits for the cursor position before it starts the shell.
            let mut done = 0;
            for (end, query) in queries(&st.tail, bytes) {
                st.screen.process(&bytes[done..end]);
                done = end;
                match query {
                    Query::Cursor => {
                        let (row, col) = st.screen.screen().cursor_position();
                        answers.push_str(&format!("\x1b[{};{}R", row + 1, col + 1));
                    }
                    Query::Status => answers.push_str("\x1b[0n"),
                    Query::Attributes => answers.push_str("\x1b[?1;2c"),
                }
            }
            st.screen.process(&bytes[done..]);
            let mut tail = std::mem::take(&mut st.tail);
            tail.extend_from_slice(bytes);
            st.tail = tail[tail.len().saturating_sub(3)..].to_vec();
            st.last_output = Instant::now();
            st.ring.extend(bytes);
            let over = st.ring.len().saturating_sub(RING);
            if over > 0 {
                // To the next line, so the kept part does not start inside a sequence.
                let cut = st.ring.iter().skip(over).take(8192).position(|&b| b == b'\n').map_or(over, |n| over + n + 1);
                st.ring.drain(..cut);
                st.start += cut as u64;
            }
            (!st.closed && st.screen.callbacks().title != before).then(|| self.info_of(&st))
        };
        if !answers.is_empty() {
            self.write(answers.as_bytes());
        }
        self.touch();
        if let Some(info) = retitled {
            (self.listener)(info, false);
        }
    }

    /// The line the cursor is on, up to the cursor, when nothing stands right of it (but a prompt's
    /// right side, after a gap).
    fn prompt_line(st: &State) -> Option<String> {
        let screen = st.screen.screen();
        if screen.alternate_screen() {
            return None;
        }
        let (row, col) = screen.cursor_position();
        let line = screen.rows(0, screen.size().1.get()).nth(usize::from(row))?;
        // Columns, not characters: wide characters in a prompt only make this stricter.
        let left: String = line.chars().take(usize::from(col)).collect();
        let right: String = line.chars().skip(usize::from(col)).collect();
        (right.trim().is_empty() || right.starts_with("  ")).then(|| left.trim_end().to_owned()).filter(|l| !l.is_empty())
    }

    /// Whether the shell rests at a prompt; the first one is remembered.
    fn shows_prompt(&self) -> bool {
        let mut st = lock(&self.state);
        Self::at_prompt(&mut st)
    }

    fn at_prompt(st: &mut State) -> bool {
        let rest = st.last_output.elapsed();
        if rest < QUIET {
            return false;
        }
        let Some(line) = Self::prompt_line(st) else { return false };
        match &st.prompt {
            Some(first) => is_prompt(&line, first),
            // A prompt of the user's own may end in anything: then it is one when nothing follows.
            None if ends_like_a_prompt(&line) || (rest >= OWN_PROMPT && !asks(&line)) => {
                st.prompt = Some(line);
                true
            }
            None => false,
        }
    }

    /// Waits at an empty prompt: nothing runs, nothing is typed.
    fn is_free(&self) -> bool {
        {
            let st = lock(&self.state);
            if st.exit.is_some() || st.closed || st.typed {
                return false;
            }
        }
        self.shows_prompt() && !self.pid.is_some_and(|pid| procs::has_children(pid, self.kind))
    }

    /// [`Self::is_free`], also right after a command: its output is there a moment before the next prompt.
    fn gets_free(&self) -> bool {
        let until = Instant::now() + PROMPT_SETTLES;
        loop {
            if self.is_free() {
                return true;
            }
            let recent = {
                let st = lock(&self.state);
                !st.typed && !st.closed && st.exit.is_none() && st.last_output.elapsed() < PROMPT_SETTLES
            };
            if !recent || Instant::now() >= until || self.pid.is_some_and(|pid| procs::has_children(pid, self.kind)) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn close(&self) {
        {
            let mut st = lock(&self.state);
            if st.closed {
                return;
            }
            st.closed = true;
        }
        // One that ended has no process any more, and its number may be another's by now.
        if lock(&self.state).exit.is_none() {
            let _ = lock(&self.killer).kill();
        }
        // Ends whatever else is attached to the console. On its own thread: older Windows waits
        // in there until the last output was read.
        if let Some(master) = lock(&self.master).take() {
            std::thread::spawn(move || drop(master));
        }
        self.touch();
        (self.listener)(self.info(), true);
    }
}

fn ends_like_a_prompt(line: &str) -> bool {
    line.ends_with(['>', '$', '#', '%', '❯', '»', 'λ', '➜', '→', '›'])
}

/// A program's question (`Password:`, `Overwrite?`), not a prompt.
fn asks(line: &str) -> bool {
    line.ends_with([':', '?', ']', ')'])
}

/// Whether `line` is a prompt of the shell whose first one was `first`. A statement that is not
/// finished has one too (`>`, `>>`, `quote>`, `More?`), and what is typed there joins it.
fn is_prompt(line: &str, first: &str) -> bool {
    if line == first {
        return true;
    }
    let goes_on = line.trim_start().trim_end_matches('>').chars().all(|c| c.is_alphanumeric() || c == ' ') && line.ends_with('>');
    !goes_on && line.chars().last() == first.chars().last()
}

// ------------------------------------------------------------------------------------ shells

fn shell_id(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash => "bash",
        ShellKind::Sh => "sh",
        ShellKind::WindowsPowerShell | ShellKind::Pwsh => "powershell",
        ShellKind::Cmd => "cmd",
    }
}

/// The shells this computer has; the first is the default.
fn installed() -> Vec<(PathBuf, ShellKind, String)> {
    let mut out: Vec<(PathBuf, ShellKind, String)> = Vec::new();
    if cfg!(windows) {
        if let Some((p, kind)) = crate::shell::find_powershell() {
            let label = if kind == ShellKind::Pwsh { "PowerShell" } else { "Windows PowerShell" };
            out.push((p, kind, label.to_owned()));
        }
        if let Some(p) = crate::shell::find_git_bash() {
            out.push((p, ShellKind::Bash, "Git Bash".to_owned()));
        }
        let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let cmd = root.join("System32").join("cmd.exe");
        if cmd.is_file() {
            out.push((cmd, ShellKind::Cmd, "Command Prompt".to_owned()));
        }
        return out;
    }
    let name = |p: &std::path::Path| p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    if let Some(p) = std::env::var_os("SHELL").map(PathBuf::from).filter(|p| p.is_file()) {
        let kind = if name(&p) == "bash" { ShellKind::Bash } else { ShellKind::Sh };
        out.push((p.clone(), kind, name(&p)));
    }
    if let Ok(s) = crate::shell::resolve_shell(&ShellConfig::default())
        && !out.iter().any(|(p, ..)| *p == s.program)
    {
        out.push((s.program.clone(), s.kind, name(&s.program)));
    }
    if let Some((p, kind)) = crate::shell::find_powershell() {
        out.push((p, kind, "PowerShell".to_owned()));
    }
    out
}

pub fn shells() -> Vec<TerminalShell> {
    installed().into_iter().map(|(_, kind, label)| TerminalShell { id: shell_id(kind).to_owned(), label }).collect()
}

/// The shell a code block's language or a client's choice stands for.
fn pick_shell(want: Option<&str>) -> Result<(PathBuf, ShellKind, String), String> {
    let have = installed();
    let want = want.map(|w| w.trim().to_ascii_lowercase()).filter(|w| !w.is_empty());
    let family: &[&str] = match want.as_deref() {
        None => &[],
        Some("powershell" | "pwsh" | "ps1" | "ps") => &["powershell"],
        Some("cmd" | "bat" | "batch" | "dos") => &["cmd"],
        // Any POSIX shell will do for these.
        Some("bash" | "sh" | "zsh" | "fish") => &["bash", "sh"],
        Some(other) => return Err(format!("Unknown shell `{other}`.")),
    };
    let found = have.iter().find(|(_, k, _)| family.is_empty() || family.contains(&shell_id(*k))).cloned();
    found.ok_or_else(|| match want.as_deref() {
        Some("bash" | "sh" | "zsh" | "fish") if cfg!(windows) => "This command is for bash, and Git Bash was not found on this computer.".to_owned(),
        Some(w) => format!("`{w}` was not found on this computer."),
        None => "No shell was found on this computer.".to_owned(),
    })
}

// ------------------------------------------------------------------------------------ the API

/// Opens a terminal.
pub fn open(spec: OpenSpec) -> Result<TerminalInfo, String> {
    Ok(open_terminal(spec)?.info())
}

fn open_terminal(spec: OpenSpec) -> Result<Arc<Terminal>, String> {
    let (program, kind, label) = pick_shell(spec.shell.as_deref())?;
    let mut dropped: Vec<Arc<Terminal>> = Vec::new();
    let room = {
        let mut all = lock(&ALL);
        // Ended ones make room first.
        if all.iter().filter(|t| t.session == spec.session).count() >= PER_SESSION {
            let ended: Vec<String> = all.iter().filter(|t| t.session == spec.session && lock(&t.state).exit.is_some()).map(|t| t.id.clone()).collect();
            all.retain(|t| {
                let gone = ended.contains(&t.id);
                if gone {
                    dropped.push(t.clone());
                }
                !gone
            });
        }
        if all.iter().filter(|t| t.session == spec.session).count() >= PER_SESSION {
            Err(format!("This session has {PER_SESSION} terminals open. Close one first."))
        } else if all.len() >= IN_ALL {
            Err(format!("{IN_ALL} terminals are open. Close some first."))
        } else {
            Ok(())
        }
    };
    // Said when the list is free again: whoever hears it may look at it.
    dropped.iter().for_each(|t| t.close());
    room?;
    let cwd = if spec.cwd.is_dir() { spec.cwd.clone() } else { return Err(format!("The folder {} does not exist.", spec.cwd.display())) };
    let size_now = pty_size(spec.cols, spec.rows);
    let pair = native_pty_system().openpty(size_now).map_err(|e| format!("Cannot open a terminal: {e}"))?;
    let mut cmd = CommandBuilder::new(&program);
    match kind {
        ShellKind::WindowsPowerShell | ShellKind::Pwsh => cmd.arg("-NoLogo"),
        ShellKind::Bash if cfg!(windows) => cmd.args(["--login", "-i"]),
        ShellKind::Bash | ShellKind::Sh => cmd.arg("-i"),
        ShellKind::Cmd => {}
    }
    for name in crate::childenv::own_removals(&spec.config) {
        cmd.env_remove(name);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "codado");
    // Git Bash's login profile goes to the home folder without this.
    cmd.env("CHERE_INVOKING", "1");
    cmd.cwd(&cwd);
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("Cannot start {label}: {e}"))?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| format!("Cannot read from {label}: {e}"))?;
    let mut writer = pair.master.take_writer().map_err(|e| format!("Cannot write to {label}: {e}"))?;
    let (rows, cols) = size(spec.cols, spec.rows);
    let (input, typed) = std::sync::mpsc::channel::<Vec<u8>>();
    let t = Arc::new(Terminal {
        id: format!("term_{}", NEXT.fetch_add(1, Ordering::Relaxed)),
        session: spec.session,
        shell: shell_id(kind),
        kind,
        label,
        cwd: cwd.to_string_lossy().into_owned(),
        pid: child.process_id(),
        state: Mutex::new(State {
            ring: VecDeque::new(),
            start: 0,
            screen: vt100::Parser::new_with_callbacks(rows, cols, SCROLLBACK, Titles::default()),
            typed: false,
            prompt: None,
            held: None,
            last_output: Instant::now(),
            tail: Vec::new(),
            exit: None,
            closed: false,
        }),
        changed: watch::Sender::new(0),
        input,
        master: Mutex::new(Some(pair.master)),
        killer: Mutex::new(child.clone_killer()),
        listener: spec.listener,
        running: tokio::sync::Mutex::new(()),
    });
    std::thread::Builder::new()
        .name("codado-term-in".into())
        .spawn(move || {
            while let Ok(data) = typed.recv() {
                if writer.write_all(&data).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    let weak: Weak<Terminal> = Arc::downgrade(&t);
    let out = std::thread::Builder::new()
        .name("codado-term-out".into())
        .spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => match weak.upgrade() {
                        Some(t) => t.printed(&buf[..n]),
                        None => break,
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| e.to_string())?;
    let waits = t.clone();
    std::thread::Builder::new()
        .name("codado-term-wait".into())
        .spawn(move || {
            let code = child.wait().map_or(-1, |s| i64::from(s.exit_code()));
            // The last output is read before the end is announced. On Windows the pipe stays open
            // as long as the console does.
            std::thread::sleep(Duration::from_millis(80));
            drop(lock(&waits.master).take());
            let deadline = Instant::now() + Duration::from_secs(2);
            while !out.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let info = {
                let mut st = lock(&waits.state);
                st.exit = Some(code);
                (!st.closed).then(|| waits.info_of(&st))
            };
            waits.touch();
            if let Some(info) = info {
                (waits.listener)(info, false);
            }
        })
        .map_err(|e| e.to_string())?;
    lock(&ALL).push(t.clone());
    (t.listener)(t.info(), false);
    Ok(t)
}

pub fn list(session: &SessionId) -> Vec<TerminalInfo> {
    of_session(session).iter().map(|t| t.info()).collect()
}

/// The terminals in which something runs, of every session.
pub fn list_busy() -> Vec<TerminalInfo> {
    let all: Vec<Arc<Terminal>> = lock(&ALL).clone();
    all.iter().filter(|t| t.pid.is_some_and(|pid| procs::has_children(pid, t.kind))).map(|t| t.info()).filter(|i| i.running).collect()
}

/// What the user typed. Follows whether something stands half typed at the prompt.
pub fn input(id: &str, data: &str) -> Result<(), String> {
    let t = find(id)?;
    if !is_answer(data) {
        let mut st = lock(&t.state);
        // The shell's own start may ask something (a key's passphrase): that is answered.
        let asked = Terminal::prompt_line(&st).is_some_and(|l| asks(&l));
        if let Some(held) = st.held.as_mut().filter(|_| !asked && data != "\x03") {
            held.push_str(data);
            return Ok(());
        }
        // Ctrl+C: not the command that waits either.
        st.held = None;
        if !st.typed {
            // The first prompt is seen before anything can stand at it.
            Terminal::at_prompt(&mut st);
        }
        st.typed = match data.rfind(['\r', '\n', '\x03']) {
            Some(i) => i + 1 < data.len(),
            None => true,
        };
    }
    t.write(data.as_bytes());
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Query {
    Cursor,
    Status,
    Attributes,
}

/// The questions in `bytes` (which may have begun in `tail`, the end of what came before), each
/// with where it ends in `bytes`.
fn queries(tail: &[u8], bytes: &[u8]) -> Vec<(usize, Query)> {
    let all = [tail, bytes].concat();
    let mut out = Vec::new();
    for at in 0..all.len() {
        for (text, q) in [(&b"\x1b[6n"[..], Query::Cursor), (b"\x1b[5n", Query::Status), (b"\x1b[c", Query::Attributes), (b"\x1b[0c", Query::Attributes)] {
            let end = at + text.len();
            if end > tail.len() && all[at..].starts_with(text) {
                out.push((end - tail.len(), q));
            }
        }
    }
    out
}

/// What an emulator sends by itself (focus changes, answers to queries): not typed.
fn is_answer(data: &str) -> bool {
    let Some(rest) = data.strip_prefix("\x1b[") else { return data.starts_with("\x1b]") || data.starts_with("\x1bP") };
    matches!(rest, "I" | "O") || (rest.starts_with(['?', '>', '<']) || rest.ends_with(['R', 'n', 'c'])) && rest.chars().next_back().is_some_and(|c| c.is_ascii_alphabetic())
}

pub fn resize(id: &str, cols: u16, rows: u16) -> Result<(), String> {
    let t = find(id)?;
    let (r, c) = size(cols, rows);
    {
        let mut st = lock(&t.state);
        if st.screen.screen().size() == (r, c) {
            return Ok(());
        }
        st.screen.set_size(r, c);
    }
    if let Some(m) = lock(&t.master).as_ref() {
        m.resize(pty_size(cols, rows)).map_err(|e| format!("Cannot resize the terminal: {e}"))?;
    }
    Ok(())
}

pub fn close(id: &str) -> Result<(), String> {
    let t = find(id)?;
    lock(&ALL).retain(|o| o.id != id);
    t.close();
    Ok(())
}

/// The session is gone: so are its terminals.
pub fn close_session(session: &SessionId) {
    let gone: Vec<Arc<Terminal>> = {
        let mut all = lock(&ALL);
        let gone = all.iter().filter(|t| t.session == *session).cloned().collect();
        all.retain(|t| t.session != *session);
        gone
    };
    for t in gone {
        t.close();
    }
}

/// The daemon stops: every terminal ends.
pub fn shutdown() {
    for t in std::mem::take(&mut *lock(&ALL)) {
        t.close();
    }
}

/// Spaces within a line that push what follows out of sight.
const WIDE_GAP: &str = "                                        ";

/// The command as it is typed, or why it is not: what runs must be exactly what the user saw.
fn typeable(command: &str) -> Result<String, String> {
    let text = command.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_matches('\n').trim_end();
    if text.trim().is_empty() {
        return Err("The command is empty.".into());
    }
    if text.chars().count() > MAX_COMMAND {
        return Err("The command is too long to type into a terminal. Save it to a file and run that.".into());
    }
    let hidden = |c: char| {
        (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{00ad}')
            || matches!(c, '\u{061c}' | '\u{180b}'..='\u{180f}' | '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}' | '\u{2028}' | '\u{2029}')
            || matches!(c, '\u{fe00}'..='\u{fe0e}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
    };
    if text.lines().any(|l| l.trim_start().contains(WIDE_GAP)) {
        return Err("The command has a long gap in a line, so its end may be out of sight. Copy it and check it first.".into());
    }
    if let Some(c) = text.chars().find(|&c| hidden(c)) {
        return Err(format!("The command has a hidden character (U+{:04X}), so it may not do what it shows. Copy it and check it first.", c as u32));
    }
    // A tab would complete a file name at the prompt.
    Ok(text.replace('\t', "    "))
}

/// The Run button: types `command` at an empty prompt of the session and presses Enter.
pub async fn run(spec: OpenSpec, command: &str) -> Result<TerminalInfo, String> {
    let text = typeable(command)?;
    let (_, kind, _) = pick_shell(spec.shell.as_deref())?;
    let same = |t: &&Arc<Terminal>| shell_id(t.kind) == shell_id(kind);
    let mut candidates = of_session(&spec.session);
    candidates.reverse();
    for t in candidates.iter().filter(same) {
        let Ok(_one) = t.running.try_lock() else { continue };
        let (t2, text2) = (t.clone(), text.clone());
        let done = tokio::task::spawn_blocking(move || t2.gets_free() && { type_command(&t2, &text2); true }).await.unwrap_or(false);
        if done {
            return Ok(t.info());
        }
    }
    let t = tokio::task::spawn_blocking(move || {
        let t = open_terminal(spec)?;
        lock(&t.state).held = Some(String::new());
        Ok::<_, String>(t)
    })
    .await
    .map_err(|e| e.to_string())??;
    let info = t.info();
    let typed = t.clone();
    // Answered at once, so the client shows the terminal while its shell starts.
    tokio::spawn(async move {
        let _one = typed.running.lock().await;
        let deadline = Instant::now() + PROMPT_WAIT;
        while Instant::now() < deadline && !typed.shows_prompt() {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let st = lock(&typed.state);
            // Stopped with Ctrl+C, or gone.
            if st.held.is_none() || st.closed || st.exit.is_some() {
                return;
            }
        }
        // Under one lock with the last look at what was held, so nothing typed gets between.
        let Some(held) = lock(&typed.state).held.take() else { return };
        type_command(&typed, &text);
        if !held.is_empty() {
            let _ = input(&typed.id, &held);
        }
    });
    Ok(info)
}

fn type_command(t: &Terminal, text: &str) {
    // Windows' pseudo console garbles the marks of a paste: there, line by line.
    let bracketed = !cfg!(windows) && lock(&t.state).screen.screen().bracketed_paste();
    let keys = if text.contains('\n') && bracketed { format!("\x1b[200~{text}\x1b[201~\r") } else { format!("{}\r", text.replace('\n', "\r")) };
    lock(&t.state).last_output = Instant::now();
    t.write(keys.as_bytes());
}

// ------------------------------------------------------------------------------------ viewers

/// A piece of a terminal's output for a client.
#[derive(Debug)]
pub struct Output {
    pub id: String,
    pub data: Vec<u8>,
    /// Where it ends in all the terminal printed.
    pub offset: u64,
    pub reset: bool,
    pub replay: bool,
}

/// A client's view of a terminal; dropping it ends the view.
pub struct Viewer {
    acked: watch::Sender<u64>,
    task: tokio::task::JoinHandle<()>,
}

impl Viewer {
    pub fn ack(&self, offset: u64) {
        self.acked.send_if_modified(|a| {
            let more = offset > *a;
            *a = (*a).max(offset);
            more
        });
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Sends a terminal's output to `out`: what it printed so far, then live.
pub fn view(id: &str, cols: u16, rows: u16, out: mpsc::UnboundedSender<Output>) -> Result<(Viewer, TerminalInfo), String> {
    let t = find(id)?;
    resize(id, cols, rows)?;
    let acked = watch::Sender::new(0);
    let (replay_to, info) = {
        let st = lock(&t.state);
        (st.start + st.ring.len() as u64, t.info_of(&st))
    };
    let task = tokio::spawn(follow(t, replay_to, acked.subscribe(), out));
    Ok((Viewer { acked, task }, info))
}

async fn follow(t: Arc<Terminal>, replay_to: u64, mut acked: watch::Receiver<u64>, out: mpsc::UnboundedSender<Output>) {
    let mut changed = t.changed.subscribe();
    let mut sent = 0u64;
    let mut first = true;
    // Sent from the middle: what a program set before (the other screen, how keys and the mouse are
    // reported) is no longer in it, and follows once the client has caught up.
    let mut patch = false;
    loop {
        changed.borrow_and_update();
        let (piece, over) = {
            let st = lock(&t.state);
            let end = st.start + st.ring.len() as u64;
            // The client fell behind by more than is kept: go on from what is left.
            let reset = first || sent < st.start;
            let from = sent.max(st.start);
            let room = if first { true } else { from.saturating_sub(*acked.borrow_and_update()) < WINDOW };
            let to = end.min(from + CHUNK as u64);
            let to = if from < replay_to { to.min(replay_to) } else { to };
            let piece = (room && (to > from || first)).then(|| {
                let (a, b) = ((from - st.start) as usize, (to - st.start) as usize);
                let mut data = Vec::with_capacity(b - a);
                let screen = st.screen.screen();
                if reset && st.start > 0 {
                    patch = true;
                    if screen.alternate_screen() {
                        data.extend_from_slice(b"\x1b[?1049h");
                    }
                }
                data.extend(st.ring.range(a..b));
                if patch && to == end {
                    patch = false;
                    let modes = if screen.alternate_screen() { screen.state_formatted() } else { screen.input_mode_formatted() };
                    data.extend_from_slice(modes.as_ref());
                }
                Output { id: t.id.clone(), data, offset: to, reset, replay: to <= replay_to }
            });
            (piece, st.closed || (st.exit.is_some() && from >= end))
        };
        if let Some(p) = piece {
            first = false;
            sent = p.offset;
            if out.send(p).is_err() {
                return;
            }
            continue;
        }
        if over {
            return;
        }
        tokio::select! {
            r = changed.changed() => if r.is_err() { return },
            r = acked.changed() => if r.is_err() { return },
        }
    }
}

#[cfg(test)]
mod tests;
