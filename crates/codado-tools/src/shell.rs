//! `shell` tool: the command is written verbatim to a script file and run by the configured
//! shell, so there is no command-line quoting layer at all.

use crate::access::network_path_error;
use crate::args::{normalize_args, parse_args};
use crate::fsutil::to_lf;
use crate::jobs::read_job_output;
use crate::process::{Ended, SpawnRequest, TempScript, spawn};
use crate::privdir::{create_private_file, output_dir, scratch_dir, scratch_root};
use crate::text::{head_chars, tail_chars, truncate_middle};
use crate::write::unreadable;
use crate::{PermissionInfo, Tool, ToolCtx, ToolKind};
use async_trait::async_trait;
use codado_core::chat::ToolSpec;
use codado_core::config::ShellConfig;
use codado_core::{JobId, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::{Duration, Instant, SystemTime};

/// Full output kept in memory (and saved) for one foreground command.
const FULL_OUTPUT_CAP: usize = 64 * 1024 * 1024;
/// How long a background command may run before `shell` returns its first output.
const BACKGROUND_STARTUP: Duration = Duration::from_millis(300);

pub struct ShellTool {
    config: ShellConfig,
}

impl ShellTool {
    pub fn new(config: ShellConfig) -> Self {
        Self { config }
    }
}

impl Default for ShellTool {
    fn default() -> Self {
        Self::new(ShellConfig::default())
    }
}

#[derive(Deserialize)]
struct ShellArgs {
    command: String,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    workdir: Option<String>,
    #[serde(default)]
    background: bool,
}

/// The call's arguments as `run` reads them, or `None` when they are not valid.
fn parsed(input: &Value) -> Option<ShellArgs> {
    parse_args::<ShellArgs>("shell", input.clone(), &schema(), ALIASES).ok()
}

const ALIASES: &[(&str, &str)] = &[
    ("cmd", "command"),
    ("script", "command"),
    ("commands", "command"),
    ("timeout", "timeout_ms"),
    ("timeout_millis", "timeout_ms"),
    ("run_in_background", "background"),
    ("is_background", "background"),
    ("cwd", "workdir"),
    ("dir", "workdir"),
    ("directory", "workdir"),
    ("working_directory", "workdir"),
    ("working_dir", "workdir"),
    ("path", "workdir"),
];

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string"},
            "timeout_ms": {"type": "integer", "minimum": 1000, "description": "Normally left out: when to go on in the background (default 120000). It never ends the command"},
            "workdir": {"type": "string", "description": "Default: the working directory"},
            "background": {"type": "boolean", "description": "Return a job_id at once"}
        },
        "required": ["command"],
        "additionalProperties": false
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellKind {
    Bash,
    Sh,
    WindowsPowerShell,
    Pwsh,
    Cmd,
}

#[derive(Debug)]
pub(crate) struct ShellSpec {
    pub program: PathBuf,
    pub kind: ShellKind,
    pub label: String,
    pub extra_args: Vec<String>,
}

impl ShellSpec {
    fn ext(&self) -> &'static str {
        match self.kind {
            ShellKind::Bash | ShellKind::Sh => "sh",
            ShellKind::WindowsPowerShell | ShellKind::Pwsh => "ps1",
            ShellKind::Cmd => "cmd",
        }
    }

    /// The script file for `command`.
    ///
    /// On Windows every shell first switches the hidden console the command runs in to UTF-8
    /// (code page 65001). Native programs that follow the console code page (cmd builtins, .NET,
    /// localized system tools) then write UTF-8 instead of the OEM code page, and cmd.exe reads the
    /// rest of its script as UTF-8, so non-ASCII paths and arguments survive.
    /// The script for an agent's command: with the shared `ssh` in front, in the shells that have it.
    fn agent_script(&self, command: &str, front: Option<&crate::ssh_front::Front>) -> Vec<u8> {
        let mut script = self.script_bytes(command);
        if let (ShellKind::Bash | ShellKind::Sh, Some(f)) = (self.kind, front) {
            script.splice(0..0, f.prelude().into_bytes());
        }
        script
    }

    pub(crate) fn script_bytes(&self, command: &str) -> Vec<u8> {
        let body = to_lf(command);
        match self.kind {
            ShellKind::Bash | ShellKind::Sh => {
                // On the first line, so bash's error messages keep the model's line numbers.
                let mut s = if cfg!(windows) { format!("{BASH_UTF8_CONSOLE}{body}") } else { body };
                if !s.ends_with('\n') {
                    s.push('\n');
                }
                s.into_bytes()
            }
            ShellKind::WindowsPowerShell | ShellKind::Pwsh => {
                // `using` statements and a `param(...)` block must come before any other statement,
                // so the prelude goes after them.
                let header = powershell_header_len(&body);
                let mut s = String::with_capacity(body.len() + 400);
                s.push('\u{FEFF}');
                s.push_str(&body[..header]);
                if header > 0 && !body[..header].ends_with('\n') {
                    s.push('\n');
                }
                s.push_str(
                    "$ProgressPreference = 'SilentlyContinue'; \
                     try { [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); \
                     $OutputEncoding = [Console]::OutputEncoding } catch {}\n",
                );
                s.push_str(&body[header..]);
                s.push_str("\n\nif ($?) { exit 0 } elseif ($LASTEXITCODE) { exit $LASTEXITCODE } else { exit 1 }\n");
                s.into_bytes()
            }
            ShellKind::Cmd => {
                // cmd decodes each batch line with the console code page current when it reads
                // it, so the lines after `chcp 65001` are read as UTF-8.
                let mut s = String::from("@echo off\r\n@chcp 65001 >nul 2>&1\r\n");
                s.push_str(&body.replace('\n', "\r\n"));
                s.push_str("\r\n");
                s.into_bytes()
            }
        }
    }

    fn args(&self, script: &Path) -> (Vec<OsString>, Option<String>) {
        let mut args: Vec<OsString> = Vec::new();
        match self.kind {
            ShellKind::Bash | ShellKind::Sh => {
                args.extend(self.extra_args.iter().map(OsString::from));
                args.push(script.as_os_str().to_owned());
                (args, None)
            }
            ShellKind::WindowsPowerShell | ShellKind::Pwsh => {
                args.extend(["-NoProfile", "-NonInteractive"].map(OsString::from));
                if cfg!(windows) {
                    args.extend(["-ExecutionPolicy", "Bypass"].map(OsString::from));
                }
                args.extend(self.extra_args.iter().map(OsString::from));
                args.push("-File".into());
                args.push(script.as_os_str().to_owned());
                (args, None)
            }
            ShellKind::Cmd => {
                args.extend(self.extra_args.iter().map(OsString::from));
                (args, Some(format!("/D /S /C \"\"{}\"\"", script.display())))
            }
        }
    }

    fn description_intro(&self) -> String {
        let os = if cfg!(windows) { "Windows" } else if cfg!(target_os = "macos") { "macOS" } else { "Linux" };
        match self.kind {
            ShellKind::Bash if cfg!(windows) => format!(
                "Run a shell command on {os} in {} (POSIX syntax, paths like C:/Users/x; \
                 Windows programs work).",
                self.label
            ),
            ShellKind::Bash | ShellKind::Sh => format!("Run a shell command on {os} in {} (POSIX syntax).", self.label),
            ShellKind::WindowsPowerShell => format!(
                "Run a command on {os} in {} (PowerShell syntax; `&&` and `||` do not exist in this version: \
                 use `;` or `if ($?) {{ ... }}`).",
                self.label
            ),
            ShellKind::Pwsh => format!("Run a command on {os} in {} (PowerShell syntax).", self.label),
            ShellKind::Cmd => format!("Run a command on {os} in {} (batch syntax).", self.label),
        }
    }
}

/// Prefix of a bash script on Windows: switch the console to UTF-8 (silently; the command still
/// runs if chcp is missing).
const BASH_UTF8_CONSOLE: &str = "chcp.com 65001 >/dev/null 2>&1; ";

/// Length of the leading part of a PowerShell script that must stay in front of any other
/// statement: blank lines and comments (including `#requires`), `using` statements, and an
/// optional `param(...)` block with its attributes (`[CmdletBinding()]`). 0 when there is none
/// or it cannot be parsed with confidence.
fn powershell_header_len(script: &str) -> usize {
    let b = script.as_bytes();
    let mut header = 0;
    let mut i = 0;
    loop {
        i = ps_skip_trivia(b, i);
        if ps_keyword_at(b, i, "using") {
            i = ps_line_end(b, i);
            header = i;
        } else {
            break;
        }
    }
    let mut j = i;
    loop {
        j = ps_skip_trivia(b, j);
        if b.get(j) != Some(&b'[') {
            break;
        }
        match ps_skip_balanced(b, j) {
            Some(k) => j = k,
            None => return header,
        }
    }
    if ps_keyword_at(b, j, "param") {
        let k = ps_skip_trivia(b, j + "param".len());
        if b.get(k) == Some(&b'(')
            && let Some(end) = ps_skip_balanced(b, k)
        {
            return end;
        }
    }
    header
}

/// Skips whitespace, `# ...` line comments and `<# ... #>` block comments.
fn ps_skip_trivia(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) == Some(&b'#') {
            i = ps_line_end(b, i);
        } else if b[i..].starts_with(b"<#") {
            i = memchr::memmem::find(&b[i + 2..], b"#>").map_or(b.len(), |p| i + 2 + p + 2);
        } else {
            return i;
        }
    }
}

/// Index just past the end of the line containing `i`.
fn ps_line_end(b: &[u8], i: usize) -> usize {
    memchr::memchr(b'\n', &b[i.min(b.len())..]).map_or(b.len(), |p| i + p + 1)
}

/// Whether the case-insensitive keyword `kw` starts at `i` as a whole word.
fn ps_keyword_at(b: &[u8], i: usize, kw: &str) -> bool {
    b.len() >= i + kw.len()
        && b[i..i + kw.len()].eq_ignore_ascii_case(kw.as_bytes())
        && b.get(i + kw.len()).is_none_or(|c| c.is_ascii_whitespace() || *c == b'(')
}

/// From an opening `(` or `[` at `start`, the index just past its matching closer, skipping
/// strings, comments and escapes. `None` if unbalanced.
fn ps_skip_balanced(b: &[u8], start: usize) -> Option<usize> {
    let mut stack: Vec<u8> = Vec::new();
    let mut i = start;
    while i < b.len() {
        match b[i] {
            c @ (b'(' | b'[' | b'{') => stack.push(c),
            c @ (b')' | b']' | b'}') => {
                let want = match c {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if stack.pop() != Some(want) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i + 1);
                }
            }
            b'\'' => {
                // '' is an escaped quote inside a single-quoted string.
                i += 1;
                loop {
                    let p = i + memchr::memchr(b'\'', b.get(i..)?)?;
                    if b.get(p + 1) == Some(&b'\'') {
                        i = p + 2;
                    } else {
                        i = p;
                        break;
                    }
                }
            }
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'`' { 2 } else { 1 };
                }
                if i >= b.len() {
                    return None;
                }
            }
            b'#' => i = ps_line_end(b, i) - 1,
            b'<' if b.get(i + 1) == Some(&b'#') => {
                i = i + 2 + memchr::memmem::find(&b[i + 2..], b"#>")? + 1;
            }
            b'`' => i += 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether the shell tool runs a POSIX shell on Windows (Git Bash / MSYS), whose `/tmp` and `~`
/// the file tools should follow.
pub(crate) fn uses_msys_paths(cfg: &ShellConfig) -> bool {
    cfg!(windows) && resolve_shell(cfg).is_ok_and(|s| matches!(s.kind, ShellKind::Bash | ShellKind::Sh))
}

type ShellCache = HashMap<(String, Vec<String>), Arc<ShellSpec>>;
static SHELL_CACHE: LazyLock<Mutex<ShellCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Resolves the configured shell (cached per configuration; failures are not cached).
pub(crate) fn resolve_shell(cfg: &ShellConfig) -> Result<Arc<ShellSpec>, String> {
    let key = (cfg.program.clone(), cfg.extra_args.clone());
    if let Some(s) = SHELL_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(s.clone());
    }
    let program = cfg.program.trim();
    let (path, kind) = if program.is_empty() || program.eq_ignore_ascii_case("auto") {
        auto_shell().ok_or_else(|| {
            "Error: no usable shell found (looked for Git Bash, pwsh and powershell on Windows; bash and sh \
             elsewhere). Install one or set [shell] program in config.toml."
                .to_owned()
        })?
    } else {
        explicit_shell(program)?
    };
    let label = shell_label(&path, kind);
    let spec = Arc::new(ShellSpec { program: path, kind, label, extra_args: cfg.extra_args.clone() });
    SHELL_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(key, spec.clone());
    Ok(spec)
}

fn shell_label(path: &Path, kind: ShellKind) -> String {
    match kind {
        ShellKind::Bash if cfg!(windows) && path.to_string_lossy().to_lowercase().contains("git") => {
            "Git Bash".to_owned()
        }
        ShellKind::Bash => "bash".to_owned(),
        ShellKind::Sh => path.file_stem().map_or("sh".to_owned(), |s| s.to_string_lossy().into_owned()),
        ShellKind::WindowsPowerShell => "Windows PowerShell 5.1".to_owned(),
        ShellKind::Pwsh => "PowerShell 7 (pwsh)".to_owned(),
        ShellKind::Cmd => "cmd.exe".to_owned(),
    }
}

fn kind_from_name(path: &Path) -> ShellKind {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    match stem.as_str() {
        "bash" => ShellKind::Bash,
        "pwsh" => ShellKind::Pwsh,
        "powershell" => ShellKind::WindowsPowerShell,
        "cmd" => ShellKind::Cmd,
        _ => ShellKind::Sh,
    }
}

fn explicit_shell(program: &str) -> Result<(PathBuf, ShellKind), String> {
    let as_path = Path::new(program);
    let has_sep = program.contains('/') || program.contains('\\');
    if has_sep {
        if as_path.is_file() {
            return Ok((as_path.to_path_buf(), kind_from_name(as_path)));
        }
        return Err(format!("Error: the configured shell {program} does not exist."));
    }
    if cfg!(windows)
        && program.eq_ignore_ascii_case("bash")
        && let Some(p) = find_git_bash()
    {
        return Ok((p, ShellKind::Bash));
    }
    match which(program) {
        Some(p) => {
            let kind = kind_from_name(&p);
            Ok((p, kind))
        }
        None => Err(format!("Error: the configured shell `{program}` was not found on PATH.")),
    }
}

fn auto_shell() -> Option<(PathBuf, ShellKind)> {
    if cfg!(windows) {
        if let Some(p) = find_git_bash() {
            return Some((p, ShellKind::Bash));
        }
        find_powershell()
    } else {
        if let Some(p) = which("bash") {
            return Some((p, ShellKind::Bash));
        }
        let sh = PathBuf::from("/bin/sh");
        if sh.is_file() { Some((sh, ShellKind::Sh)) } else { which("sh").map(|p| (p, ShellKind::Sh)) }
    }
}

/// PowerShell 7 when installed, else (on Windows) the one that comes with it.
pub(crate) fn find_powershell() -> Option<(PathBuf, ShellKind)> {
    if !cfg!(windows) {
        return which("pwsh").map(|p| (p, ShellKind::Pwsh));
    }
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    if let Some(p) = which("pwsh").or_else(|| pf.map(|d| d.join("PowerShell").join("7").join("pwsh.exe")).filter(|p| p.is_file())) {
        return Some((p, ShellKind::Pwsh));
    }
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let ps = sys.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe");
    if ps.is_file() {
        return Some((ps, ShellKind::WindowsPowerShell));
    }
    which("powershell").map(|p| (p, ShellKind::WindowsPowerShell))
}

/// Git Bash on Windows, never the WSL launcher (`System32\bash.exe`).
pub(crate) fn find_git_bash() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(v) = std::env::var_os(var) {
            roots.push(PathBuf::from(v).join("Git"));
        }
    }
    roots.push(PathBuf::from(r"C:\Program Files\Git"));
    if let Some(v) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(v).join("Programs").join("Git"));
    }
    for root in &roots {
        let p = root.join("bin").join("bash.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    let found = which_all("bash").into_iter().find(|p| {
        let lower = p.to_string_lossy().to_lowercase();
        !lower.contains("\\windows\\system32\\") && !lower.contains("\\windowsapps\\")
    })?;
    // Prefer Git's bin\bash.exe launcher (sets up PATH) over usr\bin\bash.exe.
    let launcher = found.parent()?.parent()?.parent().map(|g| g.join("bin").join("bash.exe"));
    match launcher {
        Some(l) if found.to_string_lossy().to_lowercase().ends_with("\\usr\\bin\\bash.exe") && l.is_file() => Some(l),
        _ => Some(found),
    }
}

fn which(name: &str) -> Option<PathBuf> {
    which_all(name).into_iter().next()
}

fn which_all(name: &str) -> Vec<PathBuf> {
    let Some(path) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    let names: Vec<String> = if cfg!(windows) && Path::new(name).extension().is_none() {
        vec![format!("{name}.exe"), format!("{name}.cmd"), format!("{name}.bat")]
    } else {
        vec![name.to_owned()]
    };
    let mut out = Vec::new();
    for dir in std::env::split_paths(&path) {
        for n in &names {
            let candidate = dir.join(n);
            if candidate.is_file() && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

fn child_env(session: &str) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = [
        ("CODADO", "1"),
        ("AGENT", "1"),
        ("CODADO_SESSION_ID", session),
        ("GIT_PAGER", "cat"),
        ("PAGER", "cat"),
        // Nobody can answer a prompt: stdin is closed and the user may be away. Credential
        // prompts must fail at once with an error the model can act on, not hang until the
        // timeout. GIT_TERMINAL_PROMPT only covers terminal prompts; Git Credential Manager
        // (installed with Git for Windows) opens a sign-in window unless GCM_INTERACTIVE=never,
        // and ssh would ask a GUI askpass program for a passphrase or host-key confirmation.
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "never"),
        ("SSH_ASKPASS_REQUIRE", "never"),
        // An editor git opens (commit/merge without a message) would hang.
        ("GIT_EDITOR", "true"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect();
    if cfg!(windows) {
        // Python writes a piped stdout in the ANSI code page (cp1252) unless told otherwise;
        // the tool reads output as UTF-8.
        env.push(("PYTHONIOENCODING".to_owned(), "utf-8".to_owned()));
    }
    env
}

static CLEANUP: Once = Once::new();

/// Deletes leftover scripts and saved outputs from earlier runs (once per process). Only inside
/// the verified private scratch directory, and only regular files the current user owns.
fn cleanup_old_files() {
    CLEANUP.call_once(|| {
        std::thread::spawn(|| {
            let now = SystemTime::now();
            let sweep = |dir: &Path, max_age: Duration| {
                let Ok(entries) = std::fs::read_dir(dir) else { return };
                for e in entries.flatten() {
                    let Ok(meta) = std::fs::symlink_metadata(e.path()) else { continue };
                    if !crate::privdir::is_own_regular_file(&meta) {
                        continue;
                    }
                    let old = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age > max_age);
                    if old {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            };
            if let Ok(root) = scratch_dir() {
                sweep(&root, Duration::from_secs(24 * 3600));
            }
            if let Ok(out) = output_dir() {
                sweep(&out, Duration::from_secs(3 * 24 * 3600));
            }
        });
    });
}

/// Collects a foreground command's output: everything up to [`FULL_OUTPUT_CAP`], plus a rolling
/// tail once that cap is exceeded.
struct Collector {
    full: String,
    capped: bool,
    tail: String,
    tail_chars: usize,
    tail_keep: usize,
    total_chars: usize,
    total_bytes: usize,
}

impl Collector {
    fn new(tail_keep: usize) -> Self {
        Self {
            full: String::new(),
            capped: false,
            tail: String::new(),
            tail_chars: 0,
            tail_keep,
            total_chars: 0,
            total_bytes: 0,
        }
    }

    fn push(&mut self, s: &str) {
        self.total_bytes += s.len();
        self.total_chars += s.chars().count();
        if !self.capped {
            if self.full.len() + s.len() <= FULL_OUTPUT_CAP {
                self.full.push_str(s);
                return;
            }
            self.capped = true;
            let start = tail_chars(&self.full, self.tail_keep);
            self.tail = start.to_owned();
            self.tail_chars = self.tail.chars().count();
        }
        self.tail.push_str(s);
        self.tail_chars += s.chars().count();
        if self.tail_chars > self.tail_keep * 2 {
            let drop = self.tail_chars - self.tail_keep;
            let idx = crate::text::char_boundary(&self.tail, drop);
            self.tail.drain(..idx);
            self.tail_chars -= drop;
        }
    }

    /// (model text, truncated, full text for saving when truncated)
    fn finish(self, cap: usize, note: &str) -> (String, bool, Option<String>) {
        if !self.capped {
            let (text, truncated) = truncate_middle(&self.full, cap, note);
            return (text, truncated, truncated.then_some(self.full));
        }
        let budget = cap.saturating_sub(crate::text::marker_reserve(note) + 40).max(cap / 2);
        let head = head_chars(&self.full, budget / 5);
        let tail = tail_chars(&self.tail, budget - head.chars().count());
        let omitted = self.total_chars - head.chars().count() - tail.chars().count();
        let text = format!(
            "{head}{}[... {omitted} chars omitted (output exceeded {} MB){}{note} ...]\n{tail}",
            if head.ends_with('\n') { "" } else { "\n" },
            FULL_OUTPUT_CAP / (1024 * 1024),
            if note.is_empty() { "" } else { "; " },
        );
        let mut full = self.full;
        full.push_str("\n[... output truncated: exceeded the 64 MB capture limit ...]\n");
        full.push_str(tail);
        (text, true, Some(full))
    }
}

/// Live UI output budget per second; a command printing faster than this has the excess
/// skipped in the live view (the final result is unaffected).
const UI_BYTES_PER_SEC: usize = 256 * 1024;

struct UiThrottle {
    active: bool,
    window: Instant,
    sent: usize,
    skipped: usize,
}

impl UiThrottle {
    fn new(active: bool) -> Self {
        Self { active, window: Instant::now(), sent: 0, skipped: 0 }
    }

    fn send(&mut self, sink: &crate::OutputSink, text: String) {
        if !self.active || text.is_empty() {
            return;
        }
        if self.window.elapsed() >= Duration::from_secs(1) {
            self.window = Instant::now();
            self.sent = 0;
        }
        if self.sent + text.len() > UI_BYTES_PER_SEC {
            self.skipped += text.len();
            return;
        }
        if self.skipped > 0 {
            sink.send(format!("\n[... {} bytes of output skipped in the live view ...]\n", self.skipped));
            self.skipped = 0;
        }
        self.sent += text.len();
        sink.send(text);
    }
}

/// Where truncated output is saved for the model to read or grep: `<data dir>/outputs/<session>/
/// <job>.log` when the daemon provides the data directory (so the file goes away with the
/// session), else the private scratch directory.
fn output_file_path(ctx: &ToolCtx, id: &str) -> PathBuf {
    if let Some(root) = &ctx.policy.saved_outputs
        && let Some(dir) = crate::privdir::session_outputs_dir(root, ctx.session_id.as_str())
    {
        return dir.join(format!("{id}.log"));
    }
    scratch_root().join("output").join(format!("{id}.log"))
}

#[async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        let intro = match resolve_shell(&self.config) {
            Ok(spec) => spec.description_intro(),
            Err(_) => "Run a shell command.".to_owned(),
        };
        let description = format!(
            "{intro} It runs as a script file, exactly as written: multi-line scripts and here-docs work, no extra \
             quoting. Every call is a fresh shell (pass workdir instead of cd) with stdin closed (use -y, --no-pager). \
             The result ends with [exit code N] when that is not 0; of long output you get both ends and a file with \
             the rest. A command still running after 2 minutes goes on as a background job, and you are told when it \
             ends. Start servers and watchers with background=true (what `&` leaves behind is stopped), then use \
             job_output and job_kill. To look at, find, search, list or change files use read, glob, grep, list and \
             edit, not cat, find, grep, ls or sed."
        );
        ToolSpec { name: "shell".to_owned(), description, parameters: schema() }
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Mutating
    }

    fn title(&self, input: &Value) -> Option<String> {
        let cmd = parsed(input)?.command;
        let first = cmd.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        let mut title: String = first.chars().take(100).collect();
        if first.chars().count() > 100 || cmd.trim().lines().count() > 1 {
            title.push('…');
        }
        Some(title)
    }

    /// Built from the same reading of the arguments `run` applies (aliases, key spellings,
    /// coercions): the full script text, whether it is a background job, and where it runs. The
    /// folder is always the last line (`(in <folder>)`), after `(background job)`: clients read the
    /// folder from that line only, so a command cannot show a folder of its own.
    fn permission(&self, input: &Value, ctx: &ToolCtx) -> PermissionInfo {
        let Some(args) = parsed(input) else { return unreadable("Run", input) };
        let mut detail = args.command.clone();
        if args.background {
            detail.push_str("\n(background job)");
        }
        let dir = match args.workdir.as_deref().filter(|d| !d.trim().is_empty()) {
            Some(dir) => ctx.resolve(dir),
            None => ctx.cwd.clone(),
        };
        detail.push_str(&format!("\n(in {})", dir.display()));
        PermissionInfo {
            title: format!("Run: {}", self.title(input).unwrap_or_default()),
            detail,
            pattern: crate::perm::shell_pattern(&args.command),
        }
    }

    fn normalize(&self, input: Value) -> Result<Value, String> {
        let normalized = normalize_args::<ShellArgs>("shell", input, &schema(), ALIASES)?;
        let command = normalized.get("command").and_then(Value::as_str).unwrap_or_default();
        if command.trim().is_empty() {
            return Err("Error: `command` is empty. Pass the command to run.".to_owned());
        }
        if command.contains('\0') {
            return Err("Error: the command contains a NUL character.".to_owned());
        }
        Ok(normalized)
    }

    /// The directory the command runs in, when the call names one.
    fn target_paths(&self, input: &Value, ctx: &ToolCtx) -> Option<Vec<PathBuf>> {
        let args = parsed(input)?;
        Some(args.workdir.iter().filter(|w| !w.trim().is_empty()).map(|w| ctx.resolve(w)).collect())
    }

    async fn run(&self, input: Value, ctx: ToolCtx) -> ToolOutput {
        let args: ShellArgs = match parse_args("shell", input, &schema(), ALIASES) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e),
        };
        if args.command.trim().is_empty() {
            return ToolOutput::error("Error: `command` is empty. Pass the command to run.");
        }
        if args.command.contains('\0') {
            return ToolOutput::error("Error: the command contains a NUL character.");
        }
        let shell = match resolve_shell(&ctx.shell) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        let workdir = match &args.workdir {
            Some(w) if !w.trim().is_empty() => ctx.resolve(w),
            _ => ctx.cwd.clone(),
        };
        if crate::is_network_path(&workdir) {
            // Checking whether it is a directory would already contact the remote machine.
            return ToolOutput::error(network_path_error(&workdir));
        }
        if !workdir.is_dir() {
            return ToolOutput::error(format!(
                "Error: working directory {} does not exist or is not a directory.",
                workdir.display()
            ));
        }
        cleanup_old_files();
        let id = JobId::new().0;
        let front = crate::ssh_front::get();
        let script = match TempScript::create(&id, shell.ext(), &shell.agent_script(&args.command, front.as_ref())) {
            Ok(s) => s,
            Err(e) => {
                return ToolOutput::error(format!(
                    "Error: could not write the script file in {}: {e}",
                    scratch_root().display()
                ));
            }
        };
        let (shell_args, raw) = shell.args(&script.path);
        let mut env_set = child_env(ctx.session_id.as_str());
        if let Some(f) = front {
            if !matches!(shell.kind, ShellKind::Bash | ShellKind::Sh) {
                env_set.extend(f.path().map(|p| ("PATH".to_owned(), p)));
            }
            env_set.push(f.env);
        }
        let env_remove = crate::childenv::removals(&ctx.shell);
        crate::memguard::set_enabled(ctx.limits.memory_guard);
        let start = {
            let (program, workdir) = (shell.program.clone(), workdir.clone());
            move |place: Option<crate::heavy::Place>| {
                let running = spawn(SpawnRequest {
                    program: &program,
                    args: &shell_args,
                    raw_args: raw.as_deref(),
                    workdir: &workdir,
                    env_set: &env_set,
                    env_remove: &env_remove,
                    script,
                })?;
                if let Some(p) = place {
                    p.started(&running.tree);
                }
                Ok(running)
            }
        };
        // A build waits for its memory rather than fight over it with the others (`crate::heavy`).
        let place = crate::heavy::is_heavy(&args.command).then(crate::heavy::Place::ask);
        let mut waited = Duration::ZERO;
        if let Some(p) = place.as_ref().filter(|p| !p.may_start()) {
            let mut later = args.background;
            if !later {
                ctx.output.send("[waiting for memory: other builds or tests are running]\n".to_owned());
                tokio::select! {
                    biased;
                    () = ctx.cancel.cancelled() => {
                        return ToolOutput::error("Error: stopped before it started: it was waiting for memory while other builds or tests ran.");
                    }
                    () = p.wait() => waited = p.waited(),
                    // The user steers: it goes on waiting in the background.
                    () = ctx.detach.cancelled() => later = true,
                }
            }
            if later {
                let start = async move {
                    if let Some(p) = &place {
                        p.wait().await;
                    }
                    start(place)
                };
                return start_waiting(&ctx, &shell, args.command, !args.background, start);
            }
        }
        let running = match start(place) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        let told = |mut out: ToolOutput| {
            if waited >= Duration::from_secs(5) {
                out.content.push_str(&format!("\n[It started after {} s: it waited for memory while other builds or tests ran.]", waited.as_secs()));
            }
            out
        };
        if args.background {
            return told(start_background(&ctx, &shell, args.command, running).await);
        }
        let timeout_ms = match args.timeout_ms {
            // Models sometimes pass seconds; nothing sensible finishes in under a second.
            Some(t) if t > 0 && t < 1000 => t * 1000,
            Some(t) if t > 0 => t,
            _ => ctx.limits.shell_timeout_ms,
        }
        .clamp(1000, ctx.limits.shell_max_timeout_ms.max(1000));
        told(run_foreground(&ctx, &shell, &id, &args.command, running, timeout_ms, &workdir).await)
    }
}

/// How long a command still gets to finish once the user steers the session, before it moves to
/// a background job (a quick command just ends instead).
const DETACH_GRACE: Duration = Duration::from_millis(1000);

#[allow(clippy::too_many_arguments)]
async fn run_foreground(
    ctx: &ToolCtx,
    shell: &ShellSpec,
    id: &str,
    command: &str,
    mut running: crate::process::Running,
    timeout_ms: u64,
    workdir: &Path,
) -> ToolOutput {
    let started = Instant::now();
    let started_at = codado_core::now_ms();
    let cap = ctx.limits.tool_output_chars.max(1000);
    let mut collector = Collector::new(cap);
    let mut ui = UiThrottle::new(ctx.output.is_active());
    let result = running
        .pump_detachable(Some(Duration::from_millis(timeout_ms)), true, &ctx.cancel, &ctx.detach, DETACH_GRACE, |chunk| {
            ui.send(&ctx.output, chunk.ui);
            if !chunk.model.is_empty() {
                collector.push(&chunk.model);
            }
        })
        .await;
    let duration_ms = started.elapsed().as_millis() as u64;
    if result.ended == Ended::Detached {
        return moved_to_background(ctx, shell, id, command, running, collector, cap, started_at, duration_ms, workdir).await;
    }
    let total_chars = collector.total_chars;
    let output_path = output_file_path(ctx, id);
    let note = saved_note(&output_path);
    let (mut content, truncated, full) = collector.finish(cap, &note);
    let blob = save_full_output(ctx, &output_path, full, &note, &mut content).await;
    if content.trim().is_empty() {
        content = "(no output)".to_owned();
    }
    if !content.ends_with('\n') {
        content.push('\n');
    }
    // A killed process reports the kill's exit code, which says nothing about the command.
    let exit_code = if result.ended == Ended::Exited { result.status.and_then(|s| s.code()) } else { None };
    let mut is_error = false;
    match result.ended {
        Ended::Cancelled => {
            is_error = true;
            content.push_str("[cancelled by the user; the process tree was killed]\n");
        }
        // Out of time means out of patience only: the command was let go of, never killed.
        Ended::Detached | Ended::TimedOut => unreachable!("handled above"),
        Ended::Exited => {
            if result.killed_leftovers {
                content.push_str(
                    "[processes the command left running in the background were stopped; use \
                     background=true for servers and other long-running processes]\n",
                );
            }
            match exit_code {
                Some(0) => {}
                Some(code) => content.push_str(&format!("[exit code {code}]\n")),
                None => content.push_str(&exit_signal_note(result.status)),
            }
            if let Some(why) = &result.over_memory {
                content.push_str(&format!("[{why}]\n"));
            }
        }
    }
    let content = content.trim_end_matches('\n').to_owned();
    let mut out = ToolOutput::ok(content).with_metadata(json!({
        "exit_code": exit_code,
        "timed_out": result.ended == Ended::TimedOut,
        "cancelled": result.ended == Ended::Cancelled,
        "duration_ms": duration_ms,
        "shell": shell.label,
        "workdir": workdir.display().to_string(),
        "output_chars": total_chars,
    }));
    out.is_error = is_error;
    out.truncated = truncated;
    out.full_output_blob = blob;
    if truncated {
        out.metadata["full_output_path"] = json!(output_path.display().to_string());
    }
    if !is_error && let Some(hint) = crate::hints::after(&ctx.session_id, command, crate::safety::shell_dialect(&ctx.shell)) {
        out.metadata[crate::hints::KEY] = json!(hint);
    }
    out
}

fn saved_note(path: &Path) -> String {
    format!("full output saved to {}; read or grep it for the omitted part", path.display())
}

/// Keeps the whole output of a command whose result was shortened, as a blob and as a file the model
/// can read (`note`, in `content`, names it). Returns the blob.
async fn save_full_output(ctx: &ToolCtx, path: &Path, full: Option<String>, note: &str, content: &mut String) -> Option<String> {
    let full = full?;
    let blob = match ctx.blobs.put(full.as_bytes()).await {
        Ok(sha) => Some(sha),
        Err(e) => {
            tracing::warn!("could not store full shell output: {e}");
            None
        }
    };
    let path = path.to_path_buf();
    // Under the data directory when the path above is (a session whose id is a plain name).
    let session_dir = ctx
        .policy
        .saved_outputs
        .clone()
        .filter(|root| path.starts_with(root))
        .map(|root| (root, ctx.session_id.as_str().to_owned()));
    let saved = tokio::task::spawn_blocking(move || {
        // The private output directory is verified first; the file is created exclusively.
        match &session_dir {
            Some((root, session)) => {
                crate::privdir::ensure_session_outputs_dir(root, session)?;
            }
            None => {
                output_dir()?;
            }
        }
        create_private_file(&path, full.as_bytes())
    })
    .await;
    if !matches!(saved, Ok(Ok(()))) {
        *content = content.replace(note, "the full output could not be saved");
    }
    blob
}

/// The user steered the session while the command ran, or it reached the default time limit: it
/// goes on as a background job, and the call returns what it printed so far.
#[allow(clippy::too_many_arguments)]
async fn moved_to_background(
    ctx: &ToolCtx,
    shell: &ShellSpec,
    id: &str,
    command: &str,
    running: crate::process::Running,
    collector: Collector,
    cap: usize,
    started_at: i64,
    duration_ms: u64,
    workdir: &Path,
) -> ToolOutput {
    let pid = running.tree.pid();
    let total_chars = collector.total_chars;
    let output_path = output_file_path(ctx, id);
    let note = saved_note(&output_path);
    let (mut content, truncated, full) = collector.finish(cap, &note);
    let job = ctx.jobs.adopt(ctx.session_id.clone(), command.to_owned(), shell.label.clone(), running, started_at);
    let blob = save_full_output(ctx, &output_path, full, &note, &mut content).await;
    if content.trim().is_empty() {
        content = "(no output yet)".to_owned();
    }
    let why = if ctx.detach.is_cancelled() { "the user sent a message" } else { "it is taking long" };
    let content = format!(
        "{}\n[{why}, so after {:.1}s this command moved to background job {job} (pid {pid}) and keeps running. \
         You are told when it ends. Meanwhile do other work, or, if your answer depends on it, wait with job_output \
         job_id={job} wait_ms=600000 (it returns as soon as the job ends). If it hangs or is not needed, stop it \
         with job_kill]",
        content.trim_end_matches('\n'),
        duration_ms as f64 / 1000.0
    );
    let mut out = ToolOutput::ok(content).with_metadata(json!({
        "job_id": job,
        "pid": pid,
        "background": true,
        "moved_to_background": true,
        "running": true,
        "exit_code": null,
        "duration_ms": duration_ms,
        "shell": shell.label,
        "workdir": workdir.display().to_string(),
        "output_chars": total_chars,
    }));
    out.truncated = truncated;
    out.full_output_blob = blob;
    if truncated {
        out.metadata["full_output_path"] = json!(output_path.display().to_string());
    }
    out
}

fn exit_signal_note(status: Option<std::process::ExitStatus>) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.and_then(|s| s.signal()) {
            return format!("[killed by signal {sig}]\n");
        }
    }
    let _ = status;
    "[process ended without an exit code]\n".to_owned()
}

/// A background job whose command waits for memory before it starts.
fn start_waiting(
    ctx: &ToolCtx,
    shell: &ShellSpec,
    command: String,
    moved: bool,
    start: impl Future<Output = Result<crate::process::Running, String>> + Send + 'static,
) -> ToolOutput {
    let id = ctx.jobs.start_later(ctx.session_id.clone(), command, shell.label.clone(), start);
    let why = if moved { "The user sent a message, so this command moved to" } else { "This is" };
    let content = format!(
        "{why} background job {id}. It has not started yet: it waits for memory while other builds or tests run, and starts by itself. \
         Use job_output with job_id={id} to read its output (wait_ms waits for it to finish) and job_kill to drop it. When it ends you get a note, \
         but only while you are working: if the task depends on it, wait for it before you finish your answer."
    );
    let mut out = ToolOutput::ok(content).with_metadata(json!({
        "job_id": id,
        "pid": null,
        "background": true,
        "shell": shell.label,
        "running": true,
        "exit_code": null,
    }));
    if moved {
        out.metadata["moved_to_background"] = json!(true);
    }
    out
}

async fn start_background(
    ctx: &ToolCtx,
    shell: &ShellSpec,
    command: String,
    running: crate::process::Running,
) -> ToolOutput {
    let pid = running.tree.pid();
    let id = ctx.jobs.start(ctx.session_id.clone(), command, shell.label.clone(), running);
    let startup = read_job_output(
        &ctx.jobs,
        &ctx.session_id,
        id.as_str(),
        crate::jobs::Wait::End(BACKGROUND_STARTUP),
        &ctx.cancel,
        ctx.limits.tool_output_chars,
    )
    .await;
    let (status_and_output, exited, code) = match startup {
        Ok((text, info, _)) => (text, info.exit.is_some(), info.exit.and_then(|e| e.code)),
        Err(e) => (e, false, None),
    };
    let content = if exited {
        format!("Started background job {id} (pid {pid}), but it already finished.\n{status_and_output}")
    } else {
        format!(
            "Started background job {id} (pid {pid}) in {}.\n{status_and_output}\nUse job_output with \
             job_id={id} to read new output (wait_ms waits for it to finish) and job_kill to stop it. When it ends you get a note, but only while \
             you are working: if the task depends on it, wait for it before you finish your answer.",
            shell.label
        )
    };
    ToolOutput::ok(content).with_metadata(json!({
        "job_id": id,
        "pid": pid,
        "background": true,
        "shell": shell.label,
        "running": !exited,
        "exit_code": code,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collector_keeps_everything_under_cap() {
        let mut c = Collector::new(100);
        c.push("hello\n");
        c.push("world\n");
        let (text, truncated, full) = c.finish(100, "");
        assert_eq!(text, "hello\nworld\n");
        assert!(!truncated);
        assert!(full.is_none());
    }

    #[test]
    fn collector_truncates_with_marker() {
        let mut c = Collector::new(1000);
        for i in 0..2000 {
            c.push(&format!("line {i}\n"));
        }
        let (text, truncated, full) = c.finish(1000, "see file");
        assert!(truncated);
        assert!(text.starts_with("line 0\n"));
        assert!(text.ends_with("line 1999\n"));
        assert!(text.contains("see file"));
        assert!(full.unwrap().contains("line 1000\n"));
    }

    #[test]
    fn powershell_script_has_bom_prelude_and_exit() {
        let spec = ShellSpec {
            program: PathBuf::from("powershell.exe"),
            kind: ShellKind::WindowsPowerShell,
            label: "x".into(),
            extra_args: vec![],
        };
        let bytes = spec.script_bytes("Write-Output 'a'\r\nWrite-Output 'b'");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.starts_with("\u{FEFF}$ProgressPreference"));
        assert!(s.contains("Write-Output 'a'\nWrite-Output 'b'\n"));
        assert!(s.contains("exit $LASTEXITCODE"));
        let bash = ShellSpec { kind: ShellKind::Bash, ..spec };
        let expect = if cfg!(windows) { format!("{BASH_UTF8_CONSOLE}echo a\necho b\n") } else { "echo a\necho b\n".to_owned() };
        assert_eq!(bash.script_bytes("echo a\r\necho b"), expect.as_bytes());
        let cmd = ShellSpec { kind: ShellKind::Cmd, ..bash };
        assert_eq!(cmd.script_bytes("dir ção"), "@echo off\r\n@chcp 65001 >nul 2>&1\r\ndir ção\r\n".as_bytes());
    }

    fn ps_script(body: &str) -> String {
        let spec = ShellSpec {
            program: PathBuf::from("pwsh.exe"),
            kind: ShellKind::Pwsh,
            label: "x".into(),
            extra_args: vec![],
        };
        String::from_utf8(spec.script_bytes(body)).unwrap()
    }

    #[test]
    fn powershell_prelude_goes_after_using_and_param() {
        let prelude = "$ProgressPreference";
        let s = ps_script("using namespace System.Text\nusing module Foo\n[StringBuilder]::new('x')");
        assert!(s.starts_with("\u{FEFF}using namespace System.Text\nusing module Foo\n$ProgressPreference"), "{s}");
        assert!(s.contains("}\n[StringBuilder]::new('x')"), "{s}");
        let s = ps_script("#requires -Version 5\r\n<# help #>\r\n[CmdletBinding()]\r\nparam(\r\n  [string]$Name = 'a)b', # comment )\r\n  [int]$N = (1 + 2)\r\n)\r\n$Name");
        let header_end = s.find(prelude).unwrap();
        assert!(s[..header_end].ends_with("[int]$N = (1 + 2)\n)\n"), "{s}");
        assert!(s[header_end..].contains("\n$Name"), "{s}");
        // Leading casts and plain statements are not mistaken for a header.
        assert!(ps_script("[int]$x = 5\n$x").starts_with("\u{FEFF}$ProgressPreference"));
        assert!(ps_script("Write-Output 'a'").starts_with("\u{FEFF}$ProgressPreference"));
        assert_eq!(powershell_header_len("param("), 0, "unbalanced: no hoisting");
        assert_eq!(powershell_header_len("paramx = 1"), 0);
        assert_eq!(powershell_header_len("PARAM ($a) ; $a"), "PARAM ($a)".len());
    }

    #[test]
    fn child_env_disables_interactive_credential_prompts() {
        let env = child_env("s1");
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("GIT_TERMINAL_PROMPT"), Some("0"));
        assert_eq!(get("GCM_INTERACTIVE"), Some("never"));
        assert_eq!(get("SSH_ASKPASS_REQUIRE"), Some("never"));
        assert_eq!(get("CODADO_SESSION_ID"), Some("s1"));
        if cfg!(windows) {
            assert_eq!(get("PYTHONIOENCODING"), Some("utf-8"));
        }
    }

    #[test]
    fn auto_shell_resolves() {
        let spec = resolve_shell(&ShellConfig::default()).unwrap();
        assert!(spec.program.is_file(), "{:?}", spec.program);
        if cfg!(windows) {
            assert!(!spec.program.to_string_lossy().to_lowercase().contains("system32\\bash.exe"));
        }
        assert!(resolve_shell(&ShellConfig { program: "definitely-not-a-shell-xyz".into(), ..ShellConfig::default() }).is_err());
    }
}
