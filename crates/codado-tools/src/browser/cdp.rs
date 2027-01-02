//! A minimal Chrome DevTools Protocol client over the browser's debugging pipe
//! (`--remote-debugging-pipe`): JSON messages separated by NUL bytes, one stream each way.
//!
//! Two threads per connection (the pipes are plain blocking handles on Windows): one writes the
//! queued messages, one reads replies and events. A reply completes the call that sent the request
//! with the same id; an event goes to the handler given at creation (called on the reader thread,
//! so it must be quick). When the browser goes away every pending call fails with `Closed`.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use tokio::sync::oneshot;

/// How long one call may take before it fails (navigations wait for their load separately).
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A message the browser sent on its own.
#[derive(Clone, Debug)]
pub(crate) struct Event {
    /// The CDP session it belongs to (`None`: the browser itself).
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CdpError {
    /// The browser answered with an error.
    Protocol { code: i64, message: String },
    /// The browser is gone (closed, crashed or killed).
    Closed,
    Timeout(String),
}

impl std::fmt::Display for CdpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CdpError::Protocol { message, .. } => f.write_str(message),
            CdpError::Closed => f.write_str("the browser closed"),
            CdpError::Timeout(method) => write!(f, "the browser did not answer {method} within {} s", CALL_TIMEOUT.as_secs()),
        }
    }
}

pub(crate) type EventHandler = Arc<dyn Fn(Event) + Send + Sync>;

type Pending = Mutex<HashMap<u64, oneshot::Sender<Result<Value, CdpError>>>>;

pub(crate) struct Connection {
    out: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    pending: Arc<Pending>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
}

impl Connection {
    /// Starts the reader and writer threads on the two ends of the pipe.
    pub(crate) fn new(reader: Box<dyn Read + Send>, writer: Box<dyn Write + Send>, on_event: EventHandler) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let pending: Arc<Pending> = Arc::default();
        let closed = Arc::new(AtomicBool::new(false));
        let conn = Arc::new(Self { out: Mutex::new(Some(tx)), pending: pending.clone(), next_id: AtomicU64::new(1), closed: closed.clone() });
        let _ = std::thread::Builder::new().name("codado-cdp-write".into()).spawn(move || write_loop(writer, rx));
        let _ = std::thread::Builder::new().name("codado-cdp-read".into()).spawn(move || {
            read_loop(reader, &pending, &on_event);
            closed.store(true, Ordering::SeqCst);
            fail_all(&pending);
            on_event(Event { session: None, method: CLOSED_EVENT.to_owned(), params: Value::Null });
        });
        conn
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Sends a request and waits for its reply.
    pub(crate) async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value, CdpError> {
        self.call_with_timeout(method, params, session, CALL_TIMEOUT).await
    }

    pub(crate) async fn call_with_timeout(&self, method: &str, params: Value, session: Option<&str>, timeout: Duration) -> Result<Value, CdpError> {
        if self.is_closed() {
            return Err(CdpError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        if !self.send_raw(id, method, params, session) {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(CdpError::Closed);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err(CdpError::Timeout(method.to_owned()))
            }
        }
    }

    /// Sends a request whose reply nobody waits for (used from the event handler, which must not
    /// block). Returns whether it was queued.
    pub(crate) fn notify(&self, method: &str, params: Value, session: Option<&str>) -> bool {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send_raw(id, method, params, session)
    }

    fn send_raw(&self, id: u64, method: &str, params: Value, session: Option<&str>) -> bool {
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let mut bytes = serde_json::to_vec(&msg).unwrap_or_default();
        bytes.push(0);
        let out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        out.as_ref().is_some_and(|tx| tx.send(bytes).is_ok())
    }

    /// Stops sending: the writer thread ends and closes its end of the pipe, which makes the
    /// browser exit.
    pub(crate) fn shut(&self) {
        self.out.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// The pseudo-event delivered once when the connection ends.
pub(crate) const CLOSED_EVENT: &str = "codado.closed";

fn write_loop(mut writer: Box<dyn Write + Send>, rx: mpsc::Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        if writer.write_all(&bytes).and_then(|()| writer.flush()).is_err() {
            break;
        }
    }
}

fn fail_all(pending: &Pending) {
    let waiting: Vec<_> = pending.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
    for (_, tx) in waiting {
        let _ = tx.send(Err(CdpError::Closed));
    }
}

fn read_loop(mut reader: Box<dyn Read + Send>, pending: &Pending, on_event: &EventHandler) {
    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let mut start = buf.len();
        buf.extend_from_slice(&chunk[..n]);
        let mut consumed = 0;
        while let Some(pos) = memchr::memchr(0, &buf[start..]) {
            let end = start + pos;
            dispatch(&buf[consumed..end], pending, on_event);
            consumed = end + 1;
            start = consumed;
        }
        if consumed > 0 {
            buf.drain(..consumed);
        }
    }
}

/// Handles one message: a reply completes its call, anything else is an event.
pub(crate) fn dispatch(bytes: &[u8], pending: &Pending, on_event: &EventHandler) {
    let Ok(msg) = serde_json::from_slice::<Value>(bytes) else { return };
    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
        let Some(tx) = pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) else { return };
        let result = match msg.get("error") {
            Some(err) => Err(CdpError::Protocol {
                code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                message: err.get("message").and_then(Value::as_str).unwrap_or("protocol error").to_owned(),
            }),
            None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = tx.send(result);
        return;
    }
    if let Some(method) = msg.get("method").and_then(Value::as_str) {
        on_event(Event {
            session: msg.get("sessionId").and_then(Value::as_str).map(str::to_owned),
            method: method.to_owned(),
            params: msg.get("params").cloned().unwrap_or(Value::Null),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    /// A fake browser on the other ends of two OS pipes: answers `Echo` with its params, fails
    /// `Fail`, emits an event before answering `Ping`, and closes on `Close`.
    fn fake_browser() -> (Arc<Connection>, Arc<Mutex<Vec<Event>>>) {
        let (our_read, their_write) = std::io::pipe().unwrap();
        let (their_read, our_write) = std::io::pipe().unwrap();
        std::thread::spawn(move || {
            let mut r = BufReader::new(their_read);
            let mut w = their_write;
            loop {
                let mut msg = Vec::new();
                if r.read_until(0, &mut msg).unwrap_or(0) == 0 {
                    return;
                }
                msg.pop();
                let v: Value = serde_json::from_slice(&msg).unwrap();
                let id = v["id"].clone();
                let reply = match v["method"].as_str().unwrap() {
                    "Echo" => json!({"id": id, "result": v["params"], "sessionId": v["sessionId"]}),
                    "Fail" => json!({"id": id, "error": {"code": -32000, "message": "No node with given id"}}),
                    "Ping" => {
                        // An event split across two writes, then the reply.
                        let ev = serde_json::to_vec(&json!({"method": "Page.loadEventFired", "params": {"t": 1}, "sessionId": "S1"})).unwrap();
                        w.write_all(&ev[..5]).unwrap();
                        w.flush().unwrap();
                        w.write_all(&ev[5..]).unwrap();
                        w.write_all(&[0]).unwrap();
                        json!({"id": id, "result": {}})
                    }
                    "Close" => return,
                    _ => json!({"id": id, "error": {"code": -32601, "message": "unknown"}}),
                };
                let mut bytes = serde_json::to_vec(&reply).unwrap();
                bytes.push(0);
                w.write_all(&bytes).unwrap();
            }
        });
        let events: Arc<Mutex<Vec<Event>>> = Arc::default();
        let sink = events.clone();
        let conn = Connection::new(Box::new(our_read), Box::new(our_write), Arc::new(move |e| sink.lock().unwrap().push(e)));
        (conn, events)
    }

    #[tokio::test]
    async fn replies_errors_events_and_close() {
        let (conn, events) = fake_browser();
        let (a, b) = tokio::join!(conn.call("Echo", json!({"n": 1}), None), conn.call("Echo", json!({"n": 2}), Some("S9")));
        assert_eq!(a.unwrap()["n"], 1);
        assert_eq!(b.unwrap()["n"], 2);
        let e = conn.call("Fail", json!({}), None).await.unwrap_err();
        assert_eq!(e.to_string(), "No node with given id");
        conn.call("Ping", json!({}), None).await.unwrap();
        {
            let ev = events.lock().unwrap();
            assert_eq!(ev[0].method, "Page.loadEventFired");
            assert_eq!(ev[0].session.as_deref(), Some("S1"));
        }
        let closing = conn.call("Close", json!({}), None).await;
        assert_eq!(closing.unwrap_err(), CdpError::Closed);
        for _ in 0..100 {
            // The event follows the flag.
            if conn.is_closed() && events.lock().unwrap().iter().any(|e| e.method == CLOSED_EVENT) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(conn.is_closed());
        assert_eq!(conn.call("Echo", json!({}), None).await.unwrap_err(), CdpError::Closed);
        assert!(events.lock().unwrap().iter().any(|e| e.method == CLOSED_EVENT));
    }
}
