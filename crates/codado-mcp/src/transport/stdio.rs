//! A server codado starts as a child process, speaking newline-delimited JSON-RPC on stdin and
//! stdout. The process runs as a killable tree (`codado_tools::spawn_tree`: a Job Object with
//! kill-on-close on Windows, a process group on Unix), so it dies with the daemon.

use super::{CLOSE_GRACE, MAX_MESSAGE_BYTES, Transport, TransportError, TransportEvent, log_line};
use async_trait::async_trait;
use codado_tools::ProcessTree;
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// What to start.
#[derive(Clone)]
pub struct StdioSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Variables set for the server (after `env_remove`).
    pub env: Vec<(String, String)>,
    /// Variables the server must not inherit from the daemon (provider keys, credentials).
    pub env_remove: Vec<OsString>,
    pub cwd: PathBuf,
}

/// A line for the server's stdin, and where its writer reports how the write went.
type Outgoing = (Vec<u8>, oneshot::Sender<Result<(), TransportError>>);

pub struct StdioTransport {
    /// Lines for the server's stdin, written whole and in order by one task (`write_stdin`): a
    /// caller that stops waiting (a cancelled call) never cuts a line in half, which would garble
    /// the next message, and a cancel never overtakes the request it cancels. `None` once closed.
    stdin: std::sync::Mutex<Option<UnboundedSender<Outgoing>>>,
    tree: ProcessTree,
    /// Fires when stdout ended and the process exited (or was given up on).
    exited: CancellationToken,
}

impl StdioTransport {
    /// Starts the server. Its messages, log lines and exit arrive on `events`.
    pub fn spawn(spec: &StdioSpec, events: UnboundedSender<TransportEvent>) -> Result<Self, TransportError> {
        if !spec.cwd.is_dir() {
            return Err(TransportError::Io(format!("the working directory {} does not exist", spec.cwd.display())));
        }
        let program = resolve_program(&spec.program, &spec.cwd);
        let mut cmd = Command::new(&program);
        cmd.args(&spec.args).current_dir(&spec.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for name in &spec.env_remove {
            cmd.env_remove(name);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        let (mut child, tree) = codado_tools::spawn_tree(&mut cmd)
            .map_err(|e| TransportError::Io(format!("could not start `{}`: {e}", spec.program)))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        if let Some(err) = stderr {
            tokio::spawn(read_stderr(err, events.clone()));
        }
        let exited = CancellationToken::new();
        tokio::spawn(read_stdout(stdout, child, events, exited.clone()));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        if let Some(stdin) = stdin {
            tokio::spawn(write_stdin(stdin, rx));
        }
        Ok(Self { stdin: std::sync::Mutex::new(Some(tx)), tree, exited })
    }
}

/// The program to run. On Windows a bare name (`npx`) is looked up on `PATH` with the extensions
/// of `PATHEXT`, so `npx.cmd` and `uvx.exe` are found as a shell would (the standard library runs
/// a `.cmd` or `.bat` through `cmd.exe` with safe quoting). A relative path with a directory part
/// is taken from the server's working directory.
pub fn resolve_program(program: &str, cwd: &Path) -> PathBuf {
    let p = Path::new(program);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    if p.components().count() > 1 {
        return cwd.join(p);
    }
    #[cfg(windows)]
    {
        if p.extension().is_none()
            && let Some(path) = std::env::var_os("PATH")
        {
            let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
            for dir in std::env::split_paths(&path) {
                for ext in exts.split(';').map(str::trim).filter(|e| !e.is_empty()) {
                    let candidate = dir.join(format!("{program}{}", ext.to_ascii_lowercase()));
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
    }
    p.to_path_buf()
}

async fn read_stderr<R: AsyncRead + Unpin>(r: R, events: UnboundedSender<TransportEvent>) {
    let mut lines = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match read_line_capped(&mut lines, &mut buf, 64 * 1024).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                if !line.trim().is_empty() && events.send(TransportEvent::Log(log_line(&line))).is_err() {
                    break;
                }
            }
        }
    }
}

async fn read_stdout(
    out: Option<tokio::process::ChildStdout>,
    mut child: Child,
    events: UnboundedSender<TransportEvent>,
    exited: CancellationToken,
) {
    if let Some(out) = out {
        let mut reader = BufReader::with_capacity(64 * 1024, out);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match read_line_capped(&mut reader, &mut buf, MAX_MESSAGE_BYTES).await {
                Ok(0) => break,
                Ok(n) if n > MAX_MESSAGE_BYTES => {
                    let _ = events.send(TransportEvent::Log(format!("dropped a message of more than {} MiB", MAX_MESSAGE_BYTES >> 20)));
                }
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf);
                    let line = text.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let event = match serde_json::from_str::<Value>(line) {
                        Ok(v) if v.is_object() || v.is_array() => TransportEvent::Message(v),
                        // Servers that print banners or logs on stdout: logged, not fatal.
                        _ => TransportEvent::Log(format!("stdout: {}", log_line(line))),
                    };
                    let _ = events.send(event);
                }
                Err(e) => {
                    let _ = events.send(TransportEvent::Log(format!("reading the server's output failed: {e}")));
                    break;
                }
            }
        }
    }
    let status = match tokio::time::timeout(CLOSE_GRACE, child.wait()).await {
        Ok(Ok(s)) => format!("the server exited ({})", describe_status(s)),
        Ok(Err(e)) => format!("the server's output ended ({e})"),
        Err(_) => "the server closed its output".to_owned(),
    };
    exited.cancel();
    let _ = events.send(TransportEvent::Closed(status));
}

fn describe_status(s: std::process::ExitStatus) -> String {
    match s.code() {
        Some(c) => format!("exit code {c}"),
        None => "killed by a signal".to_owned(),
    }
}

/// Reads up to and including `\n`. Past `cap` bytes the rest of the line is skipped and the
/// returned count is larger than `cap` (the caller drops it).
async fn read_line_capped<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R, buf: &mut Vec<u8>, cap: usize) -> std::io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = r.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        let (used, done) = match memchr(b'\n', available) {
            Some(i) => (i + 1, true),
            None => (available.len(), false),
        };
        if total < cap {
            let keep = used.min(cap - total);
            buf.extend_from_slice(&available[..keep]);
        }
        total += used;
        r.consume(used);
        if done {
            return Ok(total);
        }
    }
}

fn memchr(needle: u8, hay: &[u8]) -> Option<usize> {
    hay.iter().position(|&b| b == needle)
}

/// Writes the queued lines to the server's stdin, each whole and in order. Ends when the transport
/// closes (dropping stdin, which asks the server to exit) or the pipe breaks.
async fn write_stdin(mut stdin: ChildStdin, mut lines: UnboundedReceiver<Outgoing>) {
    while let Some((line, done)) = lines.recv().await {
        let written = async {
            stdin.write_all(&line).await?;
            stdin.flush().await
        }
        .await;
        let broke = written.is_err();
        // A broken pipe means the server is gone (its exit is reported on the event channel).
        let _ = done.send(written.map_err(|_| TransportError::Closed));
        if broke {
            return;
        }
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn send(&self, msg: Value) -> Result<(), TransportError> {
        let mut line = serde_json::to_vec(&msg).map_err(|e| TransportError::Io(e.to_string()))?;
        line.push(b'\n');
        let (done, written) = oneshot::channel();
        let queued = match self.stdin.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            Some(lines) => lines.send((line, done)).is_ok(),
            None => false,
        };
        if !queued {
            return Err(TransportError::Closed);
        }
        // Once queued the line is written even if this caller stops waiting.
        written.await.unwrap_or(Err(TransportError::Closed))
    }

    async fn close(&self) {
        // Closing stdin asks a well-behaved server to exit (the writer drops it after the lines
        // already queued); the tree is killed after a grace period.
        self.stdin.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let _ = tokio::time::timeout(CLOSE_GRACE, self.exited.cancelled()).await;
        self.tree.kill();
    }

    fn pid(&self) -> Option<u32> {
        Some(self.tree.pid()).filter(|&p| p != 0)
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.tree.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_with_a_directory_part_come_from_the_working_directory() {
        let cwd = std::env::temp_dir();
        assert_eq!(resolve_program("tools/srv", &cwd), cwd.join("tools/srv"));
        let abs = cwd.join("srv");
        assert_eq!(resolve_program(abs.to_str().unwrap(), Path::new("/elsewhere")), abs);
    }

    #[cfg(windows)]
    #[test]
    fn bare_names_are_found_with_pathext_on_windows() {
        // `cmd` is always on PATH as cmd.exe.
        let found = resolve_program("cmd", Path::new("C:\\"));
        assert!(found.to_string_lossy().to_ascii_lowercase().ends_with("cmd.exe"), "{}", found.display());
    }

    #[tokio::test]
    async fn long_lines_are_skipped_without_losing_the_next_one() {
        let data = format!("{}\nnext\n", "x".repeat(100));
        let mut r = BufReader::with_capacity(16, data.as_bytes());
        let mut buf = Vec::new();
        let n = read_line_capped(&mut r, &mut buf, 10).await.unwrap();
        assert!(n > 10);
        assert_eq!(buf.len(), 10);
        buf.clear();
        assert_eq!(read_line_capped(&mut r, &mut buf, 10).await.unwrap(), 5);
        assert_eq!(buf, b"next\n");
    }
}
