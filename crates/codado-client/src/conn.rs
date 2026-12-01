//! One WebSocket connection to a daemon: a writer task, a reader task, request/response
//! correlation and an event gate that holds events back until the owner has finished its
//! (re)connect handshake.
//!
//! Responses travel on per-request oneshots and events on the client's event channel, so the
//! socket order between them would be lost. Every response therefore carries its *stream
//! position*: how many `ClientEvent`s precede it in socket order (counting every event the
//! channel delivers, including `Disconnected` and `Reconnected`). The daemon guarantees that a
//! `get_session` snapshot reflects exactly the events sent before its response, so a consumer
//! can tell which queued events a snapshot already contains.

use crate::util::lock;
use crate::{ClientError, ClientEvent, Result};
use codado_core::protocol::{Command, DaemonInfo, ErrorInfo, Event, HelloResult, PROTOCOL_VERSION, ServerFrame};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header::AUTHORIZATION};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Reply = oneshot::Sender<Result<Answer>>;

/// A successful response.
pub(crate) struct Answer {
    pub(crate) value: Value,
    /// Number of `ClientEvent`s delivered on the event channel before this response, in socket
    /// order (events still held by a buffering gate count: they are delivered first).
    pub(crate) stream_pos: u64,
}

/// The client's event channel plus a count of the events put into it. The count is updated
/// under the same lock as the send, so it always equals the stream position of the last event.
pub(crate) struct EventSink {
    tx: mpsc::UnboundedSender<ClientEvent>,
    sent: Mutex<u64>,
}

impl EventSink {
    pub(crate) fn new(tx: mpsc::UnboundedSender<ClientEvent>) -> Self {
        Self { tx, sent: Mutex::new(0) }
    }

    pub(crate) fn send(&self, event: ClientEvent) {
        let mut sent = lock(&self.sent);
        if self.tx.send(event).is_ok() {
            *sent += 1;
        }
    }

    pub(crate) fn position(&self) -> u64 {
        *lock(&self.sent)
    }
}

/// Session snapshots of very long sessions can be large; the daemon is local and trusted.
const MAX_MESSAGE_BYTES: usize = 1 << 30;

/// Same wire shape as `ClientFrame`, without cloning the command.
#[derive(Serialize)]
struct FrameRef<'a> {
    id: u64,
    cmd: &'a Command,
}

pub(crate) enum RequestError {
    /// The connection died before the frame was handed to the writer; safe to retry elsewhere.
    NotSent,
    Failed(ClientError),
}

#[derive(Default)]
struct Pending {
    closed: bool,
    map: HashMap<u64, Reply>,
}

enum Gate {
    /// Handshake in progress: events are held so the owner can announce the connection first.
    /// With `reconnect`, `ClientEvent::Reconnected` is delivered before the held events when the
    /// gate opens.
    Buffering { reconnect: bool, held: Vec<Event> },
    Open,
    /// The connection is dead as far as the owner is concerned; late events are dropped so
    /// nothing from it is delivered after `ClientEvent::Disconnected`.
    Sealed,
}

pub(crate) struct Conn {
    pub(crate) info: DaemonInfo,
    out: mpsc::UnboundedSender<Message>,
    pending: Mutex<Pending>,
    gate: Mutex<Gate>,
    events: Arc<EventSink>,
    cancel: CancellationToken,
}

/// Closes the connection on drop unless disarmed, so an abandoned handshake never leaks tasks.
pub(crate) struct ConnGuard(Option<Arc<Conn>>);

impl ConnGuard {
    pub(crate) fn new(conn: Arc<Conn>) -> Self {
        Self(Some(conn))
    }

    pub(crate) fn conn(&self) -> &Arc<Conn> {
        self.0.as_ref().expect("ConnGuard used after disarm")
    }

    pub(crate) fn disarm(mut self) -> Arc<Conn> {
        self.0.take().expect("ConnGuard disarmed twice")
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.0.take() {
            conn.close();
        }
    }
}

/// The token is not part of the URL: it goes in the upgrade request's `Authorization` header.
pub(crate) fn ws_url(info: &DaemonInfo) -> String {
    format!("ws://127.0.0.1:{}/v1/ws", info.port)
}

/// The upgrade request, carrying the token as a (sensitive) bearer credential.
fn upgrade_request(info: &DaemonInfo) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut request = ws_url(info)
        .into_client_request()
        .map_err(|e| ClientError::Connect(format!("cannot build the WebSocket request: {e}")))?;
    let mut bearer = HeaderValue::from_str(&format!("Bearer {}", info.token))
        .map_err(|_| ClientError::Connect("the token in daemon.json cannot be sent as an HTTP header".into()))?;
    bearer.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, bearer);
    Ok(request)
}

impl Conn {
    /// Connects, starts the reader/writer tasks and performs the `hello` handshake. The returned
    /// connection's event gate is still closed; call `open_gate` once the owner is ready, which
    /// delivers `Reconnected` (when `reconnect`) and then the events that arrived meanwhile.
    pub(crate) async fn open(
        info: DaemonInfo,
        events: Arc<EventSink>,
        ids: &AtomicU64,
        client_name: &str,
        timeout: Duration,
        reconnect: bool,
    ) -> Result<ConnGuard> {
        let deadline = Instant::now() + timeout;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let connect = tokio_tungstenite::connect_async_with_config(upgrade_request(&info)?, Some(config), true);
        let ws = match tokio::time::timeout_at(deadline, connect).await {
            Err(_) => {
                return Err(ClientError::Connect(format!(
                    "timed out connecting to the daemon at 127.0.0.1:{}",
                    info.port
                )));
            }
            Ok(Err(e)) => {
                return Err(ClientError::Connect(format!("daemon at 127.0.0.1:{}: {e}", info.port)));
            }
            Ok(Ok((ws, _response))) => ws,
        };

        let (sink, stream) = ws.split();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let conn = Arc::new(Conn {
            info,
            out: out_tx,
            pending: Mutex::new(Pending::default()),
            gate: Mutex::new(Gate::Buffering { reconnect, held: Vec::new() }),
            events,
            cancel: CancellationToken::new(),
        });
        let guard = ConnGuard::new(conn.clone());
        tokio::spawn(write_loop(sink, out_rx, conn.clone()));
        tokio::spawn(read_loop(stream, conn.clone()));

        // The upgrade request already carried the token; nothing more to prove in the frame.
        let hello = Command::Hello { protocol_version: PROTOCOL_VERSION, client: client_name.to_owned(), token: None };
        let port = conn.info.port;
        let result = match conn.request(ids, &hello, deadline).await {
            Ok(answer) => answer.value,
            Err(RequestError::NotSent | RequestError::Failed(ClientError::Disconnected)) => {
                return Err(ClientError::Connect(format!(
                    "daemon at 127.0.0.1:{port} closed the connection during the handshake (stale token?)"
                )));
            }
            Err(RequestError::Failed(ClientError::Timeout)) => {
                return Err(ClientError::Connect(format!("daemon at 127.0.0.1:{port} did not answer hello")));
            }
            Err(RequestError::Failed(e)) => return Err(e),
        };
        let hello: HelloResult = serde_json::from_value(result)
            .map_err(|e| ClientError::Protocol(format!("invalid hello result: {e}")))?;
        // Whoever answered must also be the process daemon.json names (the identity proof already
        // showed it knows the token; this ties it to the recorded process).
        if hello.pid != conn.info.pid {
            return Err(ClientError::Connect(format!(
                "the daemon at 127.0.0.1:{port} reports pid {}, but daemon.json names pid {} (stale daemon.json?)",
                hello.pid, conn.info.pid
            )));
        }
        if hello.protocol_version != PROTOCOL_VERSION {
            warn!(
                daemon = hello.protocol_version,
                client = PROTOCOL_VERSION,
                daemon_version = %hello.daemon_version,
                "daemon speaks a different protocol version; some features may not work"
            );
        }
        debug!(port, pid = hello.pid, "connected to daemon");
        Ok(guard)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub(crate) async fn closed(&self) {
        self.cancel.cancelled().await
    }

    /// Stops both tasks and fails every in-flight request with `Disconnected`. Idempotent.
    pub(crate) fn close(&self) {
        self.cancel.cancel();
        let drained: Vec<Reply> = {
            let mut pending = lock(&self.pending);
            pending.closed = true;
            pending.map.drain().map(|(_, reply)| reply).collect()
        };
        for reply in drained {
            let _ = reply.send(Err(ClientError::Disconnected));
        }
    }

    /// Delivers `Reconnected` (for a reconnect) and the held events, then lets later events
    /// through directly.
    pub(crate) fn open_gate(&self) {
        let mut gate = lock(&self.gate);
        match std::mem::replace(&mut *gate, Gate::Open) {
            Gate::Buffering { reconnect, held } => {
                if reconnect {
                    self.events.send(ClientEvent::Reconnected);
                }
                for event in held {
                    self.events.send(ClientEvent::Event(event));
                }
            }
            Gate::Open => {}
            Gate::Sealed => *gate = Gate::Sealed,
        }
    }

    /// The stream position of a response read now: events already delivered plus those the gate
    /// still holds (they precede the response on the socket and are delivered before anything
    /// that follows it). Read under the gate lock so no event of this connection slips in between.
    fn stream_pos(&self) -> u64 {
        let gate = lock(&self.gate);
        let held = match &*gate {
            Gate::Buffering { reconnect, held } => u64::from(*reconnect) + held.len() as u64,
            Gate::Open | Gate::Sealed => 0,
        };
        self.events.position() + held
    }

    pub(crate) fn seal(&self) {
        *lock(&self.gate) = Gate::Sealed;
    }

    pub(crate) async fn request(
        &self,
        ids: &AtomicU64,
        cmd: &Command,
        deadline: Instant,
    ) -> std::result::Result<Answer, RequestError> {
        let id = ids.fetch_add(1, Ordering::Relaxed);
        let text = serde_json::to_string(&FrameRef { id, cmd })
            .map_err(|e| RequestError::Failed(ClientError::Protocol(format!("cannot encode command: {e}"))))?;
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = lock(&self.pending);
            if pending.closed {
                return Err(RequestError::NotSent);
            }
            pending.map.insert(id, tx);
        }
        if self.out.send(Message::text(text)).is_err() {
            lock(&self.pending).map.remove(&id);
            self.close();
            return Err(RequestError::NotSent);
        }
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(result)) => result.map_err(RequestError::Failed),
            Ok(Err(_)) => Err(RequestError::Failed(ClientError::Disconnected)),
            Err(_) => {
                lock(&self.pending).map.remove(&id);
                Err(RequestError::Failed(ClientError::Timeout))
            }
        }
    }

    fn forward(&self, event: Event) {
        let mut gate = lock(&self.gate);
        match &mut *gate {
            Gate::Open => self.events.send(ClientEvent::Event(event)),
            Gate::Buffering { held, .. } => held.push(event),
            Gate::Sealed => {}
        }
    }

    fn dispatch(&self, text: &str) {
        match serde_json::from_str::<ServerFrame>(text) {
            Ok(ServerFrame::Response { id, ok, result, error }) => {
                let reply = lock(&self.pending).map.remove(&id);
                match reply {
                    Some(reply) => {
                        let outcome = if ok {
                            Ok(Answer { value: result, stream_pos: self.stream_pos() })
                        } else {
                            Err(daemon_error(error))
                        };
                        let _ = reply.send(outcome);
                    }
                    None => debug!(id, "response for an unknown or timed-out request"),
                }
            }
            Ok(ServerFrame::Event { event }) => self.forward(event),
            Err(e) => self.dispatch_malformed(text, e),
        }
    }

    /// A response we cannot decode must still release its caller instead of letting it time out.
    fn dispatch_malformed(&self, text: &str, err: serde_json::Error) {
        let id = serde_json::from_str::<Value>(text)
            .ok()
            .filter(|v| v.get("type").and_then(Value::as_str) == Some("response"))
            .and_then(|v| v.get("id").and_then(Value::as_u64));
        match id.and_then(|id| lock(&self.pending).map.remove(&id)) {
            Some(reply) => {
                let _ = reply.send(Err(ClientError::Protocol(format!("malformed response from daemon: {err}"))));
            }
            None => warn!("ignoring malformed frame from daemon: {err}"),
        }
    }
}

fn daemon_error(error: Option<ErrorInfo>) -> ClientError {
    match error {
        Some(ErrorInfo { code, message }) => ClientError::Daemon { code, message },
        None => ClientError::Daemon {
            code: "unknown".into(),
            message: "the daemon reported an error without details".into(),
        },
    }
}

async fn write_loop(mut sink: SplitSink<Ws, Message>, mut rx: mpsc::UnboundedReceiver<Message>, conn: Arc<Conn>) {
    loop {
        tokio::select! {
            biased;
            _ = conn.cancel.cancelled() => {
                let _ = tokio::time::timeout(Duration::from_millis(250), sink.send(Message::Close(None))).await;
                break;
            }
            msg = rx.recv() => {
                let Some(msg) = msg else { break };
                if let Err(e) = write_batch(&mut sink, &mut rx, msg).await {
                    debug!("websocket write failed: {e}");
                    break;
                }
            }
        }
    }
    conn.close();
}

/// Writes everything already queued before a single flush.
async fn write_batch(
    sink: &mut SplitSink<Ws, Message>,
    rx: &mut mpsc::UnboundedReceiver<Message>,
    first: Message,
) -> std::result::Result<(), tokio_tungstenite::tungstenite::Error> {
    sink.feed(first).await?;
    while let Ok(next) = rx.try_recv() {
        sink.feed(next).await?;
    }
    sink.flush().await
}

async fn read_loop(mut stream: SplitStream<Ws>, conn: Arc<Conn>) {
    loop {
        let msg = tokio::select! {
            _ = conn.cancel.cancelled() => break,
            msg = stream.next() => msg,
        };
        match msg {
            Some(Ok(Message::Text(text))) => conn.dispatch(text.as_str()),
            Some(Ok(Message::Close(frame))) => {
                debug!(?frame, "daemon closed the connection");
                break;
            }
            Some(Ok(_)) => {}
            Some(Err(e)) => {
                debug!("websocket read failed: {e}");
                break;
            }
            None => break,
        }
    }
    conn.close();
}
