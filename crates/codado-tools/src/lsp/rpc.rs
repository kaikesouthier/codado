//! JSON-RPC 2.0 over a language server's stdio: `Content-Length` framing, requests matched to
//! their replies, the server's own requests answered, its notifications handed on.
//!
//! The reader is tolerant: lines before a header block that are not headers are skipped (a shim
//! that prints a warning to stdout at start must not kill the connection), and so is any header
//! but `Content-Length`. A message over [`MAX_MESSAGE`] ends the connection.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// The largest message accepted from a server (rust-analyzer's biggest replies are a few MiB).
pub(crate) const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// JSON-RPC "method not found".
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RpcError {
    /// The connection ended (the server exited or closed its stdout).
    Closed,
    Timeout,
    /// The server answered with an error.
    Server { code: i64, message: String },
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("the connection to the server closed"),
            Self::Timeout => f.write_str("the server did not answer in time"),
            Self::Server { code, message } => write!(f, "the server answered with error {code}: {message}"),
        }
    }
}

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, RpcError>>>>>;

/// What the reader does with the server's own requests (`Ok` = the result, `Err` = an error reply)
/// and notifications. Called on the reader task: keep them quick.
pub(crate) trait Handler: Send + Sync + 'static {
    fn request(&self, method: &str, params: &Value) -> Result<Value, (i64, String)>;
    fn notification(&self, method: &str, params: Value);
}

/// The client end of one connection. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Rpc {
    out: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    next_id: Arc<AtomicI64>,
    /// Cancelled when the reader stops (end of stream, bad framing).
    closed: CancellationToken,
}

impl Rpc {
    /// Starts the reader and writer tasks on the server's stdout and stdin.
    pub(crate) fn start<R, W>(reader: R, writer: W, handler: Arc<dyn Handler>) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let pending: Pending = Arc::default();
        let closed = CancellationToken::new();
        tokio::spawn(write_loop(writer, rx, closed.clone()));
        let rpc = Self { out, pending: pending.clone(), next_id: Arc::new(AtomicI64::new(1)), closed: closed.clone() };
        let replies = rpc.out.clone();
        tokio::spawn(async move {
            read_loop(reader, &pending, &replies, &*handler).await;
            closed.cancel();
            // Every request still waiting learns that no answer will come.
            let waiting: Vec<_> = pending.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
            for (_, tx) in waiting {
                let _ = tx.send(Err(RpcError::Closed));
            }
        });
        rpc
    }

    pub(crate) fn closed(&self) -> &CancellationToken {
        &self.closed
    }

    pub(crate) fn notify(&self, method: &str, params: Value) {
        let _ = self.out.send(frame(&json!({ "jsonrpc": "2.0", "method": method, "params": params })));
    }

    pub(crate) async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        if self.closed.is_cancelled() {
            return Err(RpcError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        if self.out.send(frame(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))).is_err() {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(RpcError::Closed);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(RpcError::Closed),
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err(RpcError::Timeout)
            }
        }
    }
}

/// One message with its `Content-Length` header.
pub(crate) fn frame(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    out
}

async fn write_loop<W: AsyncWrite + Unpin>(mut w: W, mut rx: mpsc::UnboundedReceiver<Vec<u8>>, closed: CancellationToken) {
    loop {
        let msg = tokio::select! {
            m = rx.recv() => m,
            _ = closed.cancelled() => None,
        };
        let Some(msg) = msg else { break };
        if w.write_all(&msg).await.is_err() || w.flush().await.is_err() {
            break;
        }
    }
    let _ = w.shutdown().await;
}

/// The longest header line; a longer line is junk, skipped without being kept.
const MAX_HEADER_LINE: usize = 8 * 1024;

/// Reads one line (through `\n`) into `line`, keeping at most [`MAX_HEADER_LINE`] bytes of it;
/// the rest of a longer line is read and dropped. Returns the bytes read (0 at the end of the
/// stream) and whether the line was too long.
async fn read_line_capped<R: AsyncBufRead + Unpin>(r: &mut R, line: &mut Vec<u8>) -> std::io::Result<(usize, bool)> {
    let mut total = 0;
    let mut long = false;
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            return Ok((total, long));
        }
        let (take, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        if !long {
            if line.len() + take > MAX_HEADER_LINE {
                long = true;
                line.clear();
            } else {
                line.extend_from_slice(&buf[..take]);
            }
        }
        r.consume(take);
        total += take;
        if done {
            return Ok((total, long));
        }
    }
}

/// Reads one message body; `None` at the end of the stream or on a framing error.
pub(crate) async fn read_message<R: AsyncBufRead + Unpin>(r: &mut R) -> Option<Vec<u8>> {
    let mut length: Option<usize> = None;
    let mut in_headers = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        let (n, long) = read_line_capped(r, &mut line).await.ok()?;
        if n == 0 {
            return None;
        }
        if long {
            // No header is this long: junk, skipped like any other.
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            if in_headers {
                break;
            }
            continue;
        }
        match text.split_once(':') {
            Some((name, value)) if name.trim().eq_ignore_ascii_case("content-length") => {
                length = value.trim().parse().ok();
                in_headers = true;
            }
            Some((name, _)) if in_headers || name.trim().eq_ignore_ascii_case("content-type") => in_headers = true,
            _ => {
                // Not a header: a stray line on stdout before the message.
                in_headers = false;
                length = None;
            }
        }
    }
    let len = length?;
    if len > MAX_MESSAGE {
        return None;
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await.ok()?;
    Some(body)
}

async fn read_loop<R: AsyncBufRead + Unpin>(mut r: R, pending: &Pending, out: &mpsc::UnboundedSender<Vec<u8>>, handler: &dyn Handler) {
    while let Some(body) = read_message(&mut r).await {
        let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str);
        let id = msg.get("id").filter(|v| !v.is_null());
        match (method, id) {
            (Some(method), Some(id)) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let reply = match handler.request(method, &params) {
                    Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
                };
                let _ = out.send(frame(&reply));
            }
            (Some(method), None) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                handler.notification(method, params);
            }
            (None, Some(id)) => {
                let Some(id) = id.as_i64() else { continue };
                let tx = pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some(tx) = tx {
                    let result = match msg.get("error") {
                        Some(e) if !e.is_null() => Err(RpcError::Server {
                            code: e.get("code").and_then(Value::as_i64).unwrap_or(0),
                            message: e.get("message").and_then(Value::as_str).unwrap_or("").chars().take(500).collect(),
                        }),
                        _ => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(result);
                }
            }
            (None, None) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn framing_skips_stray_lines_and_unknown_headers() {
        let mut bytes = b"running 1 test\nwarning: something\r\n\r\n".to_vec();
        bytes.extend_from_slice(b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 2\r\n\r\n{}");
        bytes.extend_from_slice(&frame(&json!({"a": 1})));
        let mut r = BufReader::new(&bytes[..]);
        assert_eq!(read_message(&mut r).await.unwrap(), b"{}");
        assert_eq!(read_message(&mut r).await.unwrap(), br#"{"a":1}"#);
        assert!(read_message(&mut r).await.is_none());
    }

    #[tokio::test]
    async fn an_endless_line_is_skipped_without_being_kept() {
        // Far past the header limit, in pieces smaller than the reader's buffer.
        let mut bytes = vec![b'x'; 3 * 1024 * 1024];
        bytes.extend_from_slice(b"\r\n");
        bytes.extend_from_slice(&frame(&json!({"ok": 1})));
        let mut r = BufReader::with_capacity(4096, &bytes[..]);
        assert_eq!(read_message(&mut r).await.unwrap(), br#"{"ok":1}"#);
        let mut line = Vec::new();
        let mut r = BufReader::with_capacity(4096, &bytes[..]);
        let (n, long) = read_line_capped(&mut r, &mut line).await.unwrap();
        assert_eq!((n, long), (3 * 1024 * 1024 + 2, true));
        assert!(line.len() <= MAX_HEADER_LINE, "{} bytes kept", line.len());
        // A stream that ends inside such a line ends the connection.
        let endless = vec![b'y'; 100_000];
        assert!(read_message(&mut BufReader::new(&endless[..])).await.is_none());
    }

    #[tokio::test]
    async fn an_oversized_message_ends_the_stream() {
        let bytes = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE + 1).into_bytes();
        let mut r = BufReader::new(&bytes[..]);
        assert!(read_message(&mut r).await.is_none());
    }

    struct Echo;
    impl Handler for Echo {
        fn request(&self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
            if method == "echo" { Ok(params.clone()) } else { Err((METHOD_NOT_FOUND, method.to_owned())) }
        }
        fn notification(&self, _: &str, _: Value) {}
    }

    #[tokio::test]
    async fn requests_get_their_own_replies_and_learn_when_the_stream_ends() {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (cr, cw) = tokio::io::split(client);
        let rpc = Rpc::start(BufReader::new(cr), cw, Arc::new(Echo));
        let (sr, mut sw) = tokio::io::split(server);
        let mut sr = BufReader::new(sr);
        let call = tokio::spawn({
            let rpc = rpc.clone();
            async move { rpc.request("initialize", json!({"x": 1}), Duration::from_secs(5)).await }
        });
        let req: Value = serde_json::from_slice(&read_message(&mut sr).await.unwrap()).unwrap();
        assert_eq!(req["method"], "initialize");
        // The server asks something of its own first; the client answers it.
        sw.write_all(&frame(&json!({"jsonrpc": "2.0", "id": "s1", "method": "echo", "params": [7]}))).await.unwrap();
        sw.write_all(&frame(&json!({"jsonrpc": "2.0", "id": 9, "method": "nope"}))).await.unwrap();
        let echoed: Value = serde_json::from_slice(&read_message(&mut sr).await.unwrap()).unwrap();
        assert_eq!((echoed["id"].clone(), echoed["result"].clone()), (json!("s1"), json!([7])));
        let refused: Value = serde_json::from_slice(&read_message(&mut sr).await.unwrap()).unwrap();
        assert_eq!(refused["error"]["code"], METHOD_NOT_FOUND);
        sw.write_all(&frame(&json!({"jsonrpc": "2.0", "id": req["id"], "result": {"ok": true}}))).await.unwrap();
        assert_eq!(call.await.unwrap().unwrap(), json!({"ok": true}));
        // A request left unanswered when the server goes away fails at once, not at its timeout.
        let call = tokio::spawn({
            let rpc = rpc.clone();
            async move { rpc.request("hover", json!({}), Duration::from_secs(30)).await }
        });
        let _ = read_message(&mut sr).await.unwrap();
        drop(sw);
        drop(sr);
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), call).await.unwrap().unwrap(), Err(RpcError::Closed));
        assert!(rpc.closed().is_cancelled());
    }
}
