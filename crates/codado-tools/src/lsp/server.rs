//! One running language server: its start (`initialize`), the documents it has open, the
//! diagnostics it published, its work in progress, the wait after an edit, and its stop.

use super::langs::{Lang, settings_section};
use super::report::{Diag, Severity, Status, clean_message};
use super::rpc::{self, Handler, Rpc};
use crate::fsutil::normalize_lexically;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How long `initialize` may take (a Node server on a cold disk is slow to load).
const INIT_TIMEOUT: Duration = Duration::from_secs(60);
/// Documents a server keeps open at most; the least recently used is closed.
pub(crate) const MAX_OPEN_DOCS: usize = 30;
/// Files larger than this are not sent to a server.
pub(crate) const MAX_DOC_BYTES: u64 = 2 * 1024 * 1024;
/// Diagnostics kept per file.
const MAX_DIAGS_PER_FILE: usize = 500;
/// Files whose diagnostics are kept; past this, the oldest result of a file that is not open goes.
const MAX_DIAG_FILES: usize = 2_000;
/// Pieces of work in progress (`$/progress` tokens) followed at once; more are ignored.
const MAX_PROGRESS: usize = 64;
/// Work-in-progress titles named in a busy text, and its length at most.
const BUSY_TITLES: usize = 3;
const BUSY_CHARS: usize = 200;
/// Other files a report lists at most.
const MAX_OTHER_FILES: usize = 20;
/// The quiet window after an edit without a publish: twice the server's usual time to publish,
/// within these bounds.
const MIN_QUIET: Duration = Duration::from_millis(250);
/// Checks that ran into the deadline while the server was still busy before later checks stop
/// waiting for its background work.
const SLOW_STREAK: u32 = 3;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The key a file is known by: lexically normalized, case-folded on Windows.
pub(crate) fn key_of(path: &Path) -> PathBuf {
    let p = normalize_lexically(path);
    if cfg!(windows) { PathBuf::from(p.to_string_lossy().replace('/', "\\").to_lowercase()) } else { p }
}

pub(crate) fn path_to_uri(path: &Path) -> String {
    url::Url::from_file_path(path).map(String::from).unwrap_or_else(|_| format!("file://{}", path.display()))
}

/// A path a server named in a diagnostic, taken only when it is a local absolute path inside the
/// server's workspace `root` (lexically, or once symlinks are followed: `real_root`) without
/// control characters: a server's own paths reach the model, and the client reads the file.
fn accept_path(path: PathBuf, root: &Path, real_root: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || crate::is_network_path(&path) || path.as_os_str().to_string_lossy().chars().any(char::is_control) {
        return None;
    }
    let key = key_of(&path);
    if key.starts_with(key_of(root)) || crate::is_within(&crate::real_path(&path), real_root) {
        return Some(path);
    }
    None
}

/// A `file:` URI as a path; percent escapes decoded, `file:///c%3A/x` and `file:///C:/x` alike.
pub(crate) fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 3 <= bytes.len()
            && let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let s = String::from_utf8(out).ok()?;
    if cfg!(windows) {
        let s = s.strip_prefix('/').filter(|t| t.as_bytes().get(1) == Some(&b':')).unwrap_or(&s);
        Some(PathBuf::from(s.replace('/', "\\")))
    } else {
        Some(PathBuf::from(s))
    }
}

/// A diagnostic as the server sent it: 0-based line, UTF-16 column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawDiag {
    pub line: u32,
    pub utf16: u32,
    pub severity: Severity,
    pub code: Option<String>,
    pub source: Option<String>,
    pub message: String,
}

impl RawDiag {
    fn parse(v: &Value) -> Option<Self> {
        let severity = Severity::from_lsp(v.get("severity").and_then(Value::as_i64))?;
        let start = v.get("range")?.get("start")?;
        // Short, one line, no control characters: the code and source reach the model too.
        let short = |s: &str, n: usize| Some(clean_message(s).chars().take(n).collect::<String>()).filter(|s| !s.is_empty());
        let code = match v.get("code") {
            Some(Value::String(s)) => short(s, 60),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        Some(Self {
            line: u32::try_from(start.get("line")?.as_u64()?).ok()?,
            utf16: u32::try_from(start.get("character").and_then(Value::as_u64).unwrap_or(0)).unwrap_or(0),
            severity,
            code,
            source: v.get("source").and_then(Value::as_str).and_then(|s| short(s, 40)),
            message: clean_message(v.get("message").and_then(Value::as_str).unwrap_or("")),
        })
    }

    /// With 1-based positions, the column counted in characters of `text`'s line.
    fn resolve(&self, path: &Path, text: Option<&str>) -> Diag {
        let column = text
            .and_then(|t| t.lines().nth(self.line as usize))
            .map(|line| utf16_to_chars(line, self.utf16))
            .unwrap_or(self.utf16 as usize);
        Diag {
            path: path.to_path_buf(),
            line: self.line + 1,
            column: u32::try_from(column).unwrap_or(u32::MAX).saturating_add(1),
            severity: self.severity,
            code: self.code.clone(),
            source: self.source.clone(),
            message: self.message.clone(),
        }
    }
}

/// How many characters of `line` the first `units` UTF-16 code units cover.
fn utf16_to_chars(line: &str, units: u32) -> usize {
    let mut seen = 0u32;
    for (i, c) in line.chars().enumerate() {
        if seen >= units {
            return i;
        }
        seen += c.len_utf16() as u32;
    }
    line.chars().count()
}

#[derive(Clone, Debug)]
struct Doc {
    path: PathBuf,
    uri: String,
    version: i32,
    stamp: Option<(SystemTime, u64)>,
    used: Instant,
}

#[derive(Clone, Debug)]
struct Published {
    path: PathBuf,
    version: Option<i64>,
    /// The publish count when this arrived (`State::seq`).
    seq: u64,
    items: Vec<RawDiag>,
}

#[derive(Default)]
struct State {
    docs: HashMap<PathBuf, Doc>,
    diags: HashMap<PathBuf, Published>,
    /// Publishes so far.
    seq: u64,
    /// Work the server began and has not ended (`$/progress`): token → title.
    progress: HashMap<String, String>,
    /// rust-analyzer's `experimental/serverStatus`.
    quiescent: Option<bool>,
    /// The server has shown it finished loading at least once (a publish, quiescence, or all of
    /// its begun work ended).
    ready: bool,
    log: VecDeque<String>,
    /// Usual time from a change to the file's publish (running average), in milliseconds.
    typical_ms: f64,
    slow_streak: u32,
    checks: u64,
}

impl State {
    fn busy(&self) -> bool {
        !self.progress.is_empty() || self.quiescent == Some(false)
    }

    fn busy_detail(&self) -> Option<String> {
        let mut titles: Vec<&str> = self.progress.values().map(String::as_str).filter(|t| !t.is_empty()).collect();
        titles.sort_unstable();
        titles.dedup();
        if titles.is_empty() {
            return (self.quiescent == Some(false)).then(|| "loading the project".to_owned());
        }
        let mut text = titles[..titles.len().min(BUSY_TITLES)].join(", ");
        if titles.len() > BUSY_TITLES {
            text.push_str(&format!(" and {} more", titles.len() - BUSY_TITLES));
        }
        if text.chars().count() > BUSY_CHARS {
            text = text.chars().take(BUSY_CHARS - 1).collect::<String>() + "…";
        }
        Some(text)
    }

    /// Keeps a file's diagnostics, within [`MAX_DIAG_FILES`]: a new file over the cap first drops
    /// the oldest result of a file that is not open.
    fn keep_diags(&mut self, key: PathBuf, published: Published) {
        if !self.diags.contains_key(&key) && self.diags.len() >= MAX_DIAG_FILES {
            let oldest = self.diags.iter().filter(|(k, _)| !self.docs.contains_key(*k)).min_by_key(|(_, p)| p.seq).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.diags.remove(&k);
                }
                None => return,
            }
        }
        self.diags.insert(key, published);
    }

    fn errors_of(&self, key: &Path) -> Vec<(u32, String)> {
        self.diags.get(key).map_or_else(Vec::new, |p| {
            p.items.iter().filter(|d| d.severity == Severity::Error).map(|d| (d.line, d.message.clone())).collect()
        })
    }
}

/// What the reader task and the waits share.
struct Shared {
    state: Mutex<State>,
    /// Bumped on every publish, progress change or status change.
    events: watch::Sender<u64>,
    settings: Value,
    folders: Value,
    /// The workspace root, as given and with symlinks followed: diagnostics for files outside it
    /// are ignored.
    root: PathBuf,
    real_root: PathBuf,
}

impl Shared {
    fn new(settings: Value, folders: Value, root: &Path) -> Self {
        Self {
            state: Mutex::new(State { typical_ms: 400.0, ..State::default() }),
            events: watch::channel(0).0,
            settings,
            folders,
            root: root.to_path_buf(),
            real_root: crate::real_path(root),
        }
    }

    fn bump(&self) {
        self.events.send_modify(|n| *n = n.wrapping_add(1));
    }
}

struct ServerHandler(Arc<Shared>);

impl Handler for ServerHandler {
    fn request(&self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "workspace/configuration" => {
                let items = params.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                Ok(Value::Array(
                    items.iter().map(|i| settings_section(&self.0.settings, i.get("section").and_then(Value::as_str))).collect(),
                ))
            }
            "workspace/workspaceFolders" => Ok(self.0.folders.clone()),
            "workspace/applyEdit" => Ok(json!({ "applied": false, "failureReason": "codado does not apply edits from language servers" })),
            "window/showDocument" => Ok(json!({ "success": false })),
            "window/workDoneProgress/create" | "client/registerCapability" | "client/unregisterCapability" | "window/showMessageRequest" => {
                Ok(Value::Null)
            }
            m if m.ends_with("/refresh") => Ok(Value::Null),
            _ => Err((rpc::METHOD_NOT_FOUND, format!("codado does not handle {method}"))),
        }
    }

    fn notification(&self, method: &str, params: Value) {
        let shared = &self.0;
        match method {
            "textDocument/publishDiagnostics" => {
                let Some(path) = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .and_then(uri_to_path)
                    .and_then(|p| accept_path(p, &shared.root, &shared.real_root))
                else {
                    return;
                };
                let items: Vec<RawDiag> = params
                    .get("diagnostics")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(RawDiag::parse).take(MAX_DIAGS_PER_FILE).collect())
                    .unwrap_or_default();
                let mut s = lock(&shared.state);
                s.seq += 1;
                let seq = s.seq;
                s.ready = true;
                let version = params.get("version").and_then(Value::as_i64);
                s.keep_diags(key_of(&path), Published { path, version, seq, items });
            }
            "$/progress" => {
                let token = match params.get("token") {
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                    None => return,
                };
                if token.len() > 256 {
                    return;
                }
                let value = params.get("value").cloned().unwrap_or(Value::Null);
                let mut s = lock(&shared.state);
                match value.get("kind").and_then(Value::as_str) {
                    Some("begin") => {
                        if s.progress.len() >= MAX_PROGRESS && !s.progress.contains_key(&token) {
                            return;
                        }
                        let title = clean_message(value.get("title").and_then(Value::as_str).unwrap_or("")).chars().take(80).collect();
                        s.progress.insert(token, title);
                    }
                    Some("end") => {
                        s.progress.remove(&token);
                        if s.progress.is_empty() {
                            s.ready = true;
                        }
                    }
                    _ => return,
                }
            }
            "experimental/serverStatus" => {
                let quiescent = params.get("quiescent").and_then(Value::as_bool);
                let mut s = lock(&shared.state);
                s.quiescent = quiescent;
                if quiescent == Some(true) {
                    s.ready = true;
                }
            }
            "window/logMessage" | "window/showMessage" => {
                let text: String = params.get("message").and_then(Value::as_str).unwrap_or("").chars().take(500).collect();
                let mut s = lock(&shared.state);
                if s.log.len() == 50 {
                    s.log.pop_front();
                }
                s.log.push_back(text);
                return;
            }
            _ => return,
        }
        shared.bump();
    }
}

/// The process behind a server (absent for a server on an in-memory stream in tests).
pub(crate) struct Process {
    pub tree: crate::process::ProcessTree,
    pub pid: u32,
    /// The last lines the server wrote to stderr.
    pub stderr: Arc<Mutex<VecDeque<String>>>,
    /// Cancelled when the process exited.
    pub exited: CancellationToken,
    pub exit_status: Arc<Mutex<Option<String>>>,
}

impl Process {
    pub(crate) fn stderr_tail(&self) -> String {
        lock(&self.stderr).iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

/// Text sync details the server announced.
#[derive(Clone, Copy, Debug, Default)]
struct Caps {
    save_include_text: bool,
}

/// One running language server.
pub(crate) struct Server {
    pub lang: Lang,
    pub name: String,
    rpc: Rpc,
    shared: Arc<Shared>,
    /// One document sync at a time (versions go up in order).
    sync: tokio::sync::Mutex<()>,
    caps: Caps,
    pub started_at: Instant,
    pub process: Option<Process>,
}

/// The parameters of one check.
pub(crate) struct CheckOpts {
    pub wait: Duration,
    /// The file did not exist before this change.
    pub created: bool,
    pub cancel: CancellationToken,
}

/// What a check found, before it becomes a report.
pub(crate) struct Outcome {
    pub status: Status,
    pub detail: Option<String>,
    pub items: Vec<Diag>,
    pub others: Vec<(PathBuf, Vec<Diag>)>,
}

impl Server {
    /// Starts the protocol on an already running server: `initialize`, then `initialized`.
    /// `Err` carries a reason for the user (the server's stderr when it died).
    pub(crate) async fn start<R, W>(lang: Lang, name: &str, root: &Path, reader: R, writer: W, process: Option<Process>) -> Result<Self, String>
    where
        R: tokio::io::AsyncBufRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let root_uri = path_to_uri(root);
        let folder_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string());
        let folders = json!([{ "uri": root_uri, "name": folder_name }]);
        let shared = Arc::new(Shared::new(lang.settings(name), folders.clone(), root));
        let rpc = Rpc::start(reader, writer, Arc::new(ServerHandler(shared.clone())));
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "codado", "version": codado_core::VERSION },
            "rootUri": root_uri,
            "rootPath": root.display().to_string(),
            "workspaceFolders": folders,
            "initializationOptions": lang.initialization_options(),
            "capabilities": {
                "workspace": {
                    "configuration": true,
                    "workspaceFolders": true,
                    "didChangeWatchedFiles": { "dynamicRegistration": false },
                },
                "textDocument": {
                    "synchronization": { "didSave": true, "willSave": false, "willSaveWaitUntil": false, "dynamicRegistration": false },
                    "publishDiagnostics": { "relatedInformation": false, "versionSupport": true, "codeDescriptionSupport": false, "dataSupport": false },
                },
                "window": { "workDoneProgress": true },
                "general": { "positionEncodings": ["utf-16"] },
                "experimental": { "serverStatusNotification": true },
            },
        });
        let exited = process.as_ref().map(|p| p.exited.clone()).unwrap_or_default();
        let init = tokio::select! {
            r = rpc.request("initialize", params, INIT_TIMEOUT) => r,
            _ = exited.cancelled() => Err(rpc::RpcError::Closed),
        };
        let init = match init {
            Ok(v) => v,
            Err(e) => {
                let why = match &process {
                    Some(p) => {
                        // Give the exit status and the last stderr lines a moment to arrive.
                        let _ = tokio::time::timeout(Duration::from_millis(500), p.exited.cancelled()).await;
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        let tail = p.stderr_tail();
                        let status = lock(&p.exit_status).clone();
                        match (status, tail.trim()) {
                            (Some(s), "") => format!("{name} {s} while starting"),
                            (Some(s), t) => format!("{name} {s} while starting: {}", last_lines(t, 3)),
                            (None, "") => format!("{name} did not start: {e}"),
                            (None, t) => format!("{name} did not start: {e}: {}", last_lines(t, 3)),
                        }
                    }
                    None => format!("{name} did not start: {e}"),
                };
                if let Some(p) = &process {
                    p.tree.kill();
                }
                return Err(why);
            }
        };
        let sync = init.get("capabilities").and_then(|c| c.get("textDocumentSync"));
        let save_include_text = sync
            .and_then(|s| s.get("save"))
            .and_then(|s| s.get("includeText"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        rpc.notify("initialized", json!({}));
        if shared.settings.as_object().is_some_and(|o| !o.is_empty()) {
            rpc.notify("workspace/didChangeConfiguration", json!({ "settings": shared.settings }));
        }
        Ok(Self {
            lang,
            name: name.to_owned(),
            rpc,
            shared,
            sync: tokio::sync::Mutex::new(()),
            caps: Caps { save_include_text },
            started_at: Instant::now(),
            process,
        })
    }

    /// Ended: the connection closed or the process exited.
    pub(crate) fn is_closed(&self) -> bool {
        self.rpc.closed().is_cancelled() || self.process.as_ref().is_some_and(|p| p.exited.is_cancelled())
    }

    /// Resolves when the server ended.
    pub(crate) async fn closed(&self) {
        match &self.process {
            Some(p) => tokio::select! {
                _ = self.rpc.closed().cancelled() => {}
                _ = p.exited.cancelled() => {}
            },
            None => self.rpc.closed().cancelled().await,
        }
    }

    /// Why the server ended, for the user.
    pub(crate) fn end_reason(&self) -> String {
        match &self.process {
            Some(p) => {
                let status = lock(&p.exit_status).clone().unwrap_or_else(|| "stopped".to_owned());
                let tail = p.stderr_tail();
                if tail.trim().is_empty() { format!("{} {status}", self.name) } else { format!("{} {status}: {}", self.name, last_lines(&tail, 3)) }
            }
            None => format!("{} closed the connection", self.name),
        }
    }

    pub(crate) fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(|p| p.pid)
    }

    /// What the server is busy with, if anything.
    pub(crate) fn busy_detail(&self) -> Option<String> {
        lock(&self.shared.state).busy_detail()
    }

    pub(crate) fn is_ready(&self) -> bool {
        lock(&self.shared.state).ready
    }

    /// Asks the server to stop (`shutdown`, `exit`), then kills what is left.
    pub(crate) async fn stop(&self) {
        if !self.is_closed() {
            let _ = self.rpc.request("shutdown", Value::Null, Duration::from_secs(1)).await;
            self.rpc.notify("exit", Value::Null);
            let _ = tokio::time::timeout(Duration::from_secs(1), self.closed()).await;
        }
        if let Some(p) = &self.process {
            p.tree.kill();
        }
    }

    /// Opens `path` (warm-up after a read): the server analyzes it, so the next edit finds a
    /// result to compare with and breakage in it is reported. Nothing is waited for.
    pub(crate) async fn open(&self, path: &Path, text: &str, language_id: &str) {
        let _g = self.sync.lock().await;
        let key = key_of(path);
        let fresh = {
            let s = lock(&self.shared.state);
            s.docs.get(&key).is_some_and(|d| d.stamp.is_some() && d.stamp == stamp_of(path))
        };
        if !fresh {
            self.sync_doc(path, &key, text, language_id);
        }
    }

    /// Sends the edited file and waits for the server's verdict (see docs/LSP_PLAN.md, "Waiting
    /// for the result"). `None` when the wait was cancelled.
    pub(crate) async fn check(&self, path: &Path, text: &str, language_id: &str, opts: &CheckOpts) -> Option<Outcome> {
        let t0 = Instant::now();
        let deadline = t0 + opts.wait;
        let key = key_of(path);
        let mut rx = self.shared.events.subscribe();
        let (change_seq, version, had_result) = {
            let _g = self.sync.lock().await;
            self.resync_stale(&key);
            let had_result = lock(&self.shared.state).diags.contains_key(&key);
            let (seq, version) = self.sync_doc(path, &key, text, language_id);
            let uri = path_to_uri(path);
            let mut save = json!({ "textDocument": { "uri": uri } });
            if self.caps.save_include_text {
                save["text"] = json!(text);
            }
            self.rpc.notify("textDocument/didSave", save);
            if opts.created {
                self.rpc.notify("workspace/didChangeWatchedFiles", json!({ "changes": [{ "uri": uri, "type": 1 }] }));
            }
            (seq, version, had_result)
        };
        let baseline: HashMap<PathBuf, Vec<(u32, String)>> = {
            let s = lock(&self.shared.state);
            s.diags.keys().filter(|k| **k != key).map(|k| (k.clone(), s.errors_of(k))).collect()
        };
        let (quiet, slow_mode, settle) = {
            let mut s = lock(&self.shared.state);
            s.checks += 1;
            let quiet = Duration::from_millis((s.typical_ms * 2.0) as u64).clamp(MIN_QUIET, opts.wait.max(MIN_QUIET));
            let slow_mode = s.slow_streak >= SLOW_STREAK && !s.checks.is_multiple_of(5);
            (quiet, slow_mode, Duration::from_millis(self.lang.settle_ms()))
        };
        let mut got: Option<Instant> = None;
        let mut last_event = t0;
        let mut seen = *rx.borrow_and_update();
        enum End {
            Done,
            Deadline,
        }
        let end = loop {
            let now = Instant::now();
            let (ours, busy, ready) = {
                let s = lock(&self.shared.state);
                let ours = s.diags.get(&key).is_some_and(|p| p.seq > change_seq && p.version.is_none_or(|v| v >= i64::from(version)));
                (ours, s.busy(), s.ready)
            };
            let current = *rx.borrow_and_update();
            if current != seen {
                seen = current;
                last_event = now;
            }
            if ours && got.is_none() {
                got = Some(now);
                let mut s = lock(&self.shared.state);
                let ms = now.duration_since(t0).as_secs_f64() * 1000.0;
                s.typical_ms = s.typical_ms * 0.7 + ms * 0.3;
            }
            if now >= deadline {
                break End::Deadline;
            }
            let mut wake = deadline;
            if got.is_some() {
                if (!busy || slow_mode) && now.duration_since(last_event) >= settle {
                    break End::Done;
                }
                wake = wake.min(last_event + settle);
            } else if !busy && ready && had_result && self.lang_dedupes() {
                // Nothing new while quiet: the server had nothing to change (rust-analyzer and
                // gopls do not repeat an unchanged result).
                if now.duration_since(t0) >= quiet && now.duration_since(last_event) >= settle {
                    break End::Done;
                }
                wake = wake.min((t0 + quiet).max(last_event + settle));
            }
            tokio::select! {
                _ = rx.changed() => {}
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(wake.max(Instant::now()))) => {}
                _ = opts.cancel.cancelled() => return None,
                _ = self.closed() => break End::Deadline,
            }
        };
        let closed = self.is_closed();
        let mut s = lock(&self.shared.state);
        let busy = s.busy();
        // A result for this change: fresh, or (for servers that do not repeat themselves) the
        // previous one standing.
        let answered = got.is_some() || (had_result && s.ready && self.lang_dedupes());
        let (status, detail) = match end {
            End::Done => (Status::Ok, None),
            End::Deadline if closed => (Status::Unavailable, Some(self.end_reason())),
            End::Deadline if answered && busy => (Status::Partial, s.busy_detail()),
            End::Deadline if answered => (Status::Ok, None),
            End::Deadline => (Status::Loading, s.busy_detail()),
        };
        // Adapt: a server whose background work keeps outlasting the wait is no longer waited for
        // once the file's own result is in.
        match status {
            Status::Partial => s.slow_streak += 1,
            Status::Ok => s.slow_streak = 0,
            _ => {}
        }
        let items = if matches!(status, Status::Ok | Status::Partial) {
            let mut items: Vec<Diag> =
                s.diags.get(&key).map(|p| p.items.iter().map(|d| d.resolve(path, Some(text))).collect()).unwrap_or_default();
            sort_dedup(&mut items);
            items
        } else {
            Vec::new()
        };
        let mut changed: Vec<(PathBuf, Vec<RawDiag>)> = s
            .diags
            .iter()
            .filter(|(k, p)| **k != key && p.seq > change_seq && p.items.iter().any(|d| d.severity == Severity::Error))
            .filter(|(k, _)| baseline.get(*k).is_none_or(|before| *before != s.errors_of(k)))
            .map(|(_, p)| (p.path.clone(), p.items.clone()))
            .collect();
        drop(s);
        changed.sort_by(|a, b| a.0.cmp(&b.0));
        changed.truncate(MAX_OTHER_FILES);
        let others = changed
            .into_iter()
            .map(|(p, raw)| {
                let text = read_small(&p);
                let mut ds: Vec<Diag> = raw.iter().map(|d| d.resolve(&p, text.as_deref())).collect();
                sort_dedup(&mut ds);
                (p, ds)
            })
            .collect();
        Some(Outcome { status, detail, items, others })
    }

    /// Servers that publish nothing when a file's result did not change.
    fn lang_dedupes(&self) -> bool {
        matches!(self.lang, Lang::Rust | Lang::Go)
    }

    /// `didOpen` or a full-text `didChange`; returns the publish count before it and the
    /// document's version.
    fn sync_doc(&self, path: &Path, key: &Path, text: &str, language_id: &str) -> (u64, i32) {
        let uri = path_to_uri(path);
        let stamp = stamp_of(path);
        let mut s = lock(&self.shared.state);
        let seq = s.seq;
        if let Some(doc) = s.docs.get_mut(key) {
            doc.version += 1;
            doc.stamp = stamp;
            doc.used = Instant::now();
            let version = doc.version;
            drop(s);
            self.rpc.notify(
                "textDocument/didChange",
                json!({ "textDocument": { "uri": uri, "version": version }, "contentChanges": [{ "text": text }] }),
            );
            return (seq, version);
        }
        if s.docs.len() >= MAX_OPEN_DOCS
            && let Some(oldest) = s.docs.iter().min_by_key(|(_, d)| d.used).map(|(k, _)| k.clone())
            && let Some(doc) = s.docs.remove(&oldest)
        {
            self.rpc.notify("textDocument/didClose", json!({ "textDocument": { "uri": doc.uri } }));
        }
        s.docs.insert(key.to_path_buf(), Doc { path: path.to_path_buf(), uri: uri.clone(), version: 1, stamp, used: Instant::now() });
        drop(s);
        self.rpc.notify(
            "textDocument/didOpen",
            json!({ "textDocument": { "uri": uri, "languageId": language_id, "version": 1, "text": text } }),
        );
        (seq, 1)
    }

    /// Open documents that changed on disk since they were sent (a shell command, another
    /// program) are sent again; deleted ones are closed.
    fn resync_stale(&self, except: &Path) {
        let docs: Vec<(PathBuf, Doc)> = lock(&self.shared.state).docs.iter().map(|(k, d)| (k.clone(), d.clone())).collect();
        for (key, doc) in docs {
            if key == except {
                continue;
            }
            let now = stamp_of(&doc.path);
            if now == doc.stamp {
                continue;
            }
            match now.and_then(|_| read_small(&doc.path)) {
                Some(text) => {
                    let mut s = lock(&self.shared.state);
                    let Some(d) = s.docs.get_mut(&key) else { continue };
                    d.version += 1;
                    d.stamp = now;
                    let version = d.version;
                    drop(s);
                    self.rpc.notify(
                        "textDocument/didChange",
                        json!({ "textDocument": { "uri": doc.uri, "version": version }, "contentChanges": [{ "text": text }] }),
                    );
                }
                None => {
                    lock(&self.shared.state).docs.remove(&key);
                    self.rpc.notify("textDocument/didClose", json!({ "textDocument": { "uri": doc.uri } }));
                }
            }
        }
    }

    /// Documents open now (tests and status).
    pub(crate) fn open_docs(&self) -> usize {
        lock(&self.shared.state).docs.len()
    }
}

fn sort_dedup(items: &mut Vec<Diag>) {
    items.sort_by(|a, b| (a.line, a.column, a.severity, &a.message).cmp(&(b.line, b.column, b.severity, &b.message)));
    items.dedup_by(|a, b| a.line == b.line && a.message == b.message && a.severity == b.severity);
}

fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// A small text file's content (`None` when missing, large or binary).
pub(crate) fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_DOC_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    if body.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(body).into_owned())
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    clean_message(&lines[start..].join(" / "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_round_trip() {
        let p = if cfg!(windows) { PathBuf::from(r"C:\Users\me\my proj\a#b.rs") } else { PathBuf::from("/home/me/my proj/a#b.rs") };
        let uri = path_to_uri(&p);
        assert!(uri.starts_with("file:///"), "{uri}");
        assert_eq!(uri_to_path(&uri).unwrap(), p);
        if cfg!(windows) {
            // typescript-language-server's spelling.
            assert_eq!(key_of(&uri_to_path("file:///c%3A/Users/me/x.ts").unwrap()), key_of(Path::new(r"C:\Users\me\x.ts")));
        }
        assert!(uri_to_path("untitled:1").is_none());
    }

    #[test]
    fn columns_count_characters_not_utf16_units() {
        assert_eq!(utf16_to_chars("let x = 1;", 4), 4);
        // "é" is one unit, "😀" two.
        assert_eq!(utf16_to_chars("é😀x", 3), 2);
        assert_eq!(utf16_to_chars("ab", 10), 2);
        let raw = RawDiag { line: 1, utf16: 3, severity: Severity::Error, code: None, source: None, message: "m".into() };
        let d = raw.resolve(Path::new("f"), Some("first\n😀ab"));
        assert_eq!((d.line, d.column), (2, 3));
    }

    #[test]
    fn what_a_server_sends_is_bounded_and_cleaned() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let handler = ServerHandler(Arc::new(Shared::new(json!({}), json!([]), &root)));
        let diag = json!([{"range": {"start": {"line": 0, "character": 0}}, "severity": 1, "code": "E\n1\u{1b}", "source": "rustc\r", "message": "bad"}]);
        let publish = |uri: String| handler.notification("textDocument/publishDiagnostics", json!({"uri": uri, "diagnostics": diag}));
        let inside = root.join("a.rs");
        publish(path_to_uri(&inside));
        // Outside the workspace, a network path, a relative one, a decoded newline: ignored.
        publish(path_to_uri(&t.path().join("other.rs")));
        publish("file:////server/share/x.rs".to_owned());
        publish("file://server/share/x.rs".to_owned());
        publish(format!("{}%0Aevil.rs", path_to_uri(&root.join("a"))));
        {
            let s = lock(&handler.0.state);
            assert_eq!(s.diags.len(), 1, "{:?}", s.diags.keys().collect::<Vec<_>>());
            let p = &s.diags[&key_of(&inside)];
            assert_eq!((p.items[0].code.as_deref(), p.items[0].source.as_deref()), (Some("E 1"), Some("rustc")));
        }
        // Files beyond the cap push out the oldest result of a file that is not open.
        for i in 0..MAX_DIAG_FILES + 5 {
            publish(path_to_uri(&root.join(format!("f{i}.rs"))));
        }
        let s = lock(&handler.0.state);
        assert_eq!(s.diags.len(), MAX_DIAG_FILES);
        assert!(!s.diags.contains_key(&key_of(&inside)), "the oldest went first");
        assert!(s.diags.contains_key(&key_of(&root.join(format!("f{}.rs", MAX_DIAG_FILES + 4)))));
        drop(s);

        // Work in progress: a bounded number of tokens, titles cleaned, a short busy text.
        for i in 0..MAX_PROGRESS + 10 {
            let title = format!("Indexing\npart {i} {}", "x".repeat(100));
            handler.notification("$/progress", json!({"token": format!("t{i}"), "value": {"kind": "begin", "title": title}}));
        }
        handler.notification("$/progress", json!({"token": "x".repeat(300), "value": {"kind": "begin", "title": "long token"}}));
        let s = lock(&handler.0.state);
        assert_eq!(s.progress.len(), MAX_PROGRESS);
        assert!(s.progress.values().all(|t| !t.contains('\n') && t.chars().count() <= 80));
        let busy = s.busy_detail().unwrap();
        assert!(busy.chars().count() <= BUSY_CHARS, "{busy}");
        assert!(!busy.contains('\n'), "{busy}");
    }

    #[test]
    fn diagnostics_parse_and_skip_hints() {
        let ok = json!({"range": {"start": {"line": 4, "character": 2}}, "severity": 1, "code": 308, "source": "rustc", "message": "bad\n  more"});
        let d = RawDiag::parse(&ok).unwrap();
        assert_eq!((d.line, d.utf16, d.code.as_deref(), d.message.as_str()), (4, 2, Some("308"), "bad more"));
        assert!(RawDiag::parse(&json!({"range": {"start": {"line": 0, "character": 0}}, "severity": 4, "message": "hint"})).is_none());
        assert!(RawDiag::parse(&json!({"severity": 1, "message": "no range"})).is_none());
        let no_severity = RawDiag::parse(&json!({"range": {"start": {"line": 0, "character": 0}}, "message": "x"})).unwrap();
        assert_eq!(no_severity.severity, Severity::Error);
    }
}
