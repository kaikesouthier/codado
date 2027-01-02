//! HTTP + WebSocket adapter over the `SessionHub`.
//!
//! Every request first passes the router-wide screen in [`guard`] (Host, exact Origin allowlist,
//! CORS for the attachment routes, hardened response headers); the handlers then check the token.
//! [`accept`] is the accept loop with header-read and write-stall timeouts and a connection cap.

mod accept;
mod guard;

use crate::events::WireEvent;
use crate::hub::{HubError, HubResult, NewSession, Reply, SessionHub};
use crate::util::constant_time_eq;
use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message as WsMessage, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use codado_client::{daemon_proof, is_valid_nonce};
use codado_core::protocol::{
    ApiKey, AuthToken, ClientFrame, Command, ConfigResult, DaemonInfo, ErrorInfo, HelloResult, KillJobResult, ListAllowRulesResult,
    ListJobsResult, ListProvidersResult, PROTOCOL_VERSION, SearchSessionsResult, ShutdownMode, UNKNOWN_COMMAND, WatchResult,
};
use codado_core::{AttachmentId, MessageOrigin, SessionId};
use codado_tools::browser::view as browser_view;
use codado_tools::terminal;
use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};
use guard::{Credentials, Guard, OriginPolicy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;

/// How long an authenticated-at-upgrade socket may take to send `hello`.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a socket that has not authenticated yet may take to send `hello` with its token.
const UNAUTHENTICATED_HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Sockets allowed to wait for their token-carrying `hello` at once. The first frame of such a
/// socket is read before anything is known about the peer, so the number of them is bounded.
const MAX_UNAUTHENTICATED_SOCKETS: usize = 8;
/// A `hello` is a few hundred bytes; the first frame of a socket that has not authenticated is
/// not even parsed beyond this size.
const MAX_UNAUTHENTICATED_FRAME_BYTES: usize = 16 << 10;
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_WS_MESSAGE_BYTES: usize = 64 << 20;
/// The message size limit of a socket whose upgrade request carried no credential. The WebSocket
/// layer buffers a whole message before the handler sees it and the limit cannot change once the
/// socket is up, so a stranger that has not shown its token yet must not be allowed 64 MiB per
/// socket (times [`MAX_UNAUTHENTICATED_SOCKETS`]). Commands are small (attachments travel over
/// HTTP), so the cost is that such a socket cannot send a single message above this size.
const MAX_FIRST_FRAME_AUTH_MESSAGE_BYTES: usize = 8 << 20;
const MAX_NAME_CHARS: usize = 255;
/// An upload that delivers no bytes for this long is dropped ...
const UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// ... and no upload may take longer than this overall.
const UPLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(120);
const CROSS_ORIGIN_RESOURCE_POLICY: HeaderName = HeaderName::from_static("cross-origin-resource-policy");

#[derive(Clone)]
pub(crate) struct ServerState {
    pub hub: SessionHub,
    pub info: Arc<DaemonInfo>,
    pub shutdown: mpsc::UnboundedSender<ShutdownMode>,
    /// Fires when the daemon stops: every socket closes.
    pub closing: CancellationToken,
    /// Reported in `hello` (`DaemonOptions::build`).
    pub build: Option<codado_core::protocol::BuildInfo>,
    /// Reported in `hello` (`DaemonOptions::exe`).
    pub exe: Option<String>,
    /// Reported in `hello` (`DaemonOptions::app_container`).
    pub app_container: Option<String>,
}

/// What the handlers share: the daemon's state plus the cap on sockets that have not yet shown
/// their token.
#[derive(Clone)]
struct AppState {
    server: ServerState,
    unauthenticated: Arc<Semaphore>,
}

impl Deref for AppState {
    type Target = ServerState;

    fn deref(&self) -> &ServerState {
        &self.server
    }
}

/// Serves `app` with the daemon's connection limits until `closing` fires.
pub(crate) async fn serve(listener: tokio::net::TcpListener, app: Router, closing: CancellationToken) -> std::io::Result<()> {
    accept::serve(listener, app, closing, accept::Limits::default()).await
}

pub(crate) fn router(state: ServerState) -> Router {
    let guard = Guard { port: state.info.port, origins: OriginPolicy::from_env() };
    let app = AppState { server: state, unauthenticated: Arc::new(Semaphore::new(MAX_UNAUTHENTICATED_SOCKETS)) };
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/ws", get(ws_upgrade))
        .route("/v1/attachments", post(upload))
        .route("/v1/attachments/{id}", get(download))
        .with_state(app)
        // Applied last, so it wraps every route above and the fallback: a route added later is
        // covered by default.
        .layer(middleware::from_fn_with_state(guard, guard::screen))
}

fn error_response(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (status, Json(ErrorInfo::new(code, message))).into_response()
}

fn unauthorized() -> Response {
    error_response(StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid token")
}

#[derive(Deserialize, Default)]
struct TokenQuery {
    token: Option<String>,
}

/// The token check of the HTTP routes: `Authorization: Bearer`, or (non-browser clients only)
/// `?token=`.
fn http_authorized(app: &AppState, headers: &HeaderMap, query_token: Option<&str>) -> bool {
    guard::credentials(&app.info.token, headers, query_token, false) == Credentials::Valid
}

#[derive(Deserialize, Default)]
struct HealthQuery {
    /// A fresh challenge from a client that wants proof of the daemon's identity.
    nonce: Option<String>,
}

/// Liveness plus the identity proof; the details (pid, version, session count) are for callers
/// that hold the token. The route needs no token because a client must be able to challenge the
/// listener before it hands that listener the token.
async fn health(State(app): State<AppState>, headers: HeaderMap, Query(q): Query<HealthQuery>) -> Json<Value> {
    let mut body = json!({ "ok": true });
    if let Some(nonce) = q.nonce.as_deref().filter(|n| is_valid_nonce(n)) {
        body["proof"] = json!(daemon_proof(&app.info.token, nonce));
    }
    // Header only: no query token on this route.
    let holds_token = guard::bearer_token(&headers).is_some_and(|t| constant_time_eq(t.as_bytes(), app.info.token.as_bytes()));
    if holds_token {
        body["version"] = json!(app.info.version);
        body["pid"] = json!(app.info.pid);
        body["sessions"] = json!(app.hub.inner.session_count());
    }
    Json(body)
}

/// How a WebSocket connection established its right to talk to the daemon.
enum WsAuth {
    /// The upgrade request carried a valid token.
    Done,
    /// It carried none: the first frame must be `hello` with the token. The slot bounds how many
    /// sockets may wait like this; it is released when the socket has authenticated.
    Hello { _slot: OwnedSemaphorePermit },
}

async fn ws_upgrade(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    // Browsers cannot set headers on a WebSocket, so `?token=` stays valid here whatever the Origin.
    let auth = match guard::credentials(&app.info.token, &headers, q.token.as_deref(), true) {
        Credentials::Valid => WsAuth::Done,
        Credentials::Invalid => return unauthorized(),
        Credentials::Absent => match app.unauthenticated.clone().try_acquire_owned() {
            Ok(slot) => WsAuth::Hello { _slot: slot },
            Err(_) => {
                return error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "busy",
                    "too many connections are waiting to authenticate",
                );
            }
        },
    };
    let state = app.server.clone();
    let limit = match auth {
        WsAuth::Done => MAX_WS_MESSAGE_BYTES,
        WsAuth::Hello { .. } => MAX_FIRST_FRAME_AUTH_MESSAGE_BYTES,
    };
    ws.max_message_size(limit)
        .max_frame_size(limit)
        .on_failed_upgrade(|e| tracing::warn!("websocket upgrade failed: {e}"))
        .on_upgrade(move |socket| Connection::run(socket, state, auth))
}

#[derive(Deserialize)]
struct UploadQuery {
    token: Option<String>,
    name: Option<String>,
    session_id: Option<String>,
}

pub(crate) fn sanitize_name(name: Option<&str>) -> String {
    let raw = name.unwrap_or("").trim();
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let clean: String = base.chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect();
    if clean.is_empty() || clean == "." || clean == ".." { "attachment".to_owned() } else { clean }
}

fn mime_of(headers: &HeaderMap) -> String {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_owned())
}

/// Host and Origin were checked by the router-wide layer and the token is checked here, all from
/// the request head; the body is read only afterwards (and only then does hyper answer
/// `Expect: 100-continue`), so nobody without the token can make the daemon buffer megabytes.
async fn upload(State(app): State<AppState>, headers: HeaderMap, Query(q): Query<UploadQuery>, body: Body) -> Response {
    if !http_authorized(&app, &headers, q.token.as_deref()) {
        return unauthorized();
    }
    let session_id = q.session_id.filter(|s| !s.is_empty()).map(SessionId::from);
    if let Some(sid) = &session_id {
        match app.hub.session_exists(sid).await {
            Ok(true) => {}
            Ok(false) => return error_response(StatusCode::NOT_FOUND, "session_not_found", format!("session not found: {sid}")),
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, e.code(), e.to_string()),
        }
    }
    // The largest upload accepted, as the settings say now (`limits.max_attachment_bytes`).
    let max_upload = usize::try_from(app.hub.inner.config().limits.max_attachment_bytes).unwrap_or(usize::MAX);
    let too_large = || {
        error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!("attachments are limited to {max_upload} bytes (limits.max_attachment_bytes)"),
        )
    };
    let declared = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|n| n > max_upload as u64) {
        return too_large();
    }
    let body = match read_body(body, max_upload, UPLOAD_IDLE_TIMEOUT, UPLOAD_TOTAL_TIMEOUT).await {
        BodyRead::Complete(b) => b,
        BodyRead::TooLarge => return too_large(),
        BodyRead::TimedOut => {
            return error_response(StatusCode::REQUEST_TIMEOUT, "timeout", "the upload stalled or took too long");
        }
        BodyRead::Failed(e) => return error_response(StatusCode::BAD_REQUEST, "bad_request", format!("cannot read the upload: {e}")),
    };
    let name = sanitize_name(q.name.as_deref());
    let mime = mime_of(&headers);
    match app.hub.inner.blobs.create_attachment(session_id.as_ref(), &name, &mime, &body, None).await {
        Ok(meta) => Json(meta).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", format!("cannot store attachment: {e}")),
    }
}

enum BodyRead {
    Complete(Vec<u8>),
    /// The body grew past the limit.
    TooLarge,
    /// No bytes for `idle`, or `total` elapsed.
    TimedOut,
    Failed(axum::Error),
}

/// Reads a request body of at most `limit` bytes that must keep flowing (`idle`) and finish
/// within `total`.
async fn read_body(body: Body, limit: usize, idle: Duration, total: Duration) -> BodyRead {
    let mut stream = body.into_data_stream();
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + total;
    loop {
        let next = match tokio::time::timeout_at(deadline, tokio::time::timeout(idle, stream.next())).await {
            Ok(Ok(next)) => next,
            Ok(Err(_)) | Err(_) => return BodyRead::TimedOut,
        };
        match next {
            None => return BodyRead::Complete(out),
            Some(Err(e)) => return BodyRead::Failed(e),
            Some(Ok(chunk)) => {
                if out.len() + chunk.len() > limit {
                    return BodyRead::TooLarge;
                }
                out.extend_from_slice(&chunk);
            }
        }
    }
}

/// `Content-Disposition` for a download, with the name in both the plain and the RFC 5987 form.
fn disposition(inline: bool, name: &str) -> String {
    let kind = if inline { "inline" } else { "attachment" };
    let ascii: String =
        name.chars().map(|c| if (c.is_ascii_graphic() && c != '"' && c != '\\') || c == ' ' { c } else { '_' }).collect();
    let mut encoded = String::with_capacity(name.len() * 3);
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// The raster image type the leading bytes of a file prove, if any. Only these are ever served
/// with an image type (and inline); the type an uploader declared is never replayed.
fn sniff_raster(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Headers of an attachment download. Everything is served as an opaque download that no browser
/// renders or sniffs, except sniffed raster images, which are shown inline; nothing here can run
/// script in the daemon's origin (`sandbox` gives the document an opaque origin and
/// `default-src 'none'` forbids every load).
fn download_response(mut resp: Response, image_type: Option<&'static str>, name: &str) -> Response {
    let inline = image_type.is_some();
    let content_type = HeaderValue::from_static(image_type.unwrap_or("application/octet-stream"));
    let disposition =
        HeaderValue::from_str(&disposition(inline, name)).unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, content_type);
    h.insert(header::CONTENT_DISPOSITION, disposition);
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'"));
    h.insert(CROSS_ORIGIN_RESOURCE_POLICY, HeaderValue::from_static("same-origin"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    resp
}

async fn download(
    State(app): State<AppState>,
    headers: HeaderMap,
    AxPath(id): AxPath<String>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !http_authorized(&app, &headers, q.token.as_deref()) {
        return unauthorized();
    }
    let id = AttachmentId::from(id);
    let meta = match app.hub.inner.store.attachment(&id).await {
        Ok(Some(m)) => m,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "not_found", format!("no such attachment: {id}")),
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()),
    };
    // Streaming from disk bypasses the digest check of `BlobStore::get`: a damaged file must not be
    // served as the content its name promises. A missing file is not an error here; the fallback
    // below reports it.
    if let Err(codado_store::StoreError::Io(e)) = app.hub.inner.store.verify_blob(&meta.sha256).await
        && e.kind() == std::io::ErrorKind::InvalidData
    {
        return corrupt_blob_response(&e);
    }
    if let Some(path) = app.hub.inner.store.blob_path(&meta.sha256)
        && let Ok(mut file) = tokio::fs::File::open(&path).await
    {
        let len = file.metadata().await.map(|m| m.len()).ok();
        let mut head = [0u8; 16];
        let mut filled = 0;
        while filled < head.len() {
            match file.read(&mut head[filled..]).await {
                Ok(0) | Err(_) => break,
                Ok(n) => filled += n,
            }
        }
        if file.seek(std::io::SeekFrom::Start(0)).await.is_ok() {
            let image_type = sniff_raster(&head[..filled]).filter(|_| meta.kind.is_image());
            let body = Body::from_stream(tokio_util::io::ReaderStream::new(file));
            let mut resp = download_response(body.into_response(), image_type, &meta.name);
            if let Some(len) = len
                && let Ok(v) = HeaderValue::from_str(&len.to_string())
            {
                resp.headers_mut().insert(header::CONTENT_LENGTH, v);
            }
            return resp;
        }
    }
    match app.hub.inner.blobs.attachment_bytes(&id).await {
        Ok(bytes) => {
            let image_type = sniff_raster(&bytes[..bytes.len().min(16)]).filter(|_| meta.kind.is_image());
            download_response(bytes.into_response(), image_type, &meta.name)
        }
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => corrupt_blob_response(&e),
        Err(e) => error_response(StatusCode::NOT_FOUND, "not_found", format!("attachment data unavailable: {e}")),
    }
}

/// A stored file that no longer hashes to its name: the attachment exists but its data is damaged,
/// which is not the same as missing. The store's message ("blob <sha> is corrupt") is passed on.
fn corrupt_blob_response(e: &std::io::Error) -> Response {
    error_response(StatusCode::INTERNAL_SERVER_ERROR, "blob_corrupt", format!("attachment data is damaged: {e}"))
}

/// A frame queued for the socket by a command task.
enum Outgoing {
    Frame(Utf8Bytes),
    /// A `get_session` response: events of that session up to `seq` are already in it.
    Snapshot { session_id: SessionId, seq: u64, frame: Utf8Bytes },
}

#[derive(Serialize)]
struct ResponseFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: u64,
    ok: bool,
    result: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a ErrorInfo>,
}

fn response_frame(id: u64, result: Result<Value, ErrorInfo>) -> Utf8Bytes {
    let null = Value::Null;
    let frame = match &result {
        Ok(v) => ResponseFrame { kind: "response", id, ok: true, result: v, error: None },
        Err(e) => ResponseFrame { kind: "response", id, ok: false, result: &null, error: Some(e) },
    };
    Utf8Bytes::from(serde_json::to_string(&frame).unwrap_or_else(|e| {
        format!(r#"{{"type":"response","id":{id},"ok":false,"result":null,"error":{{"code":"internal","message":"cannot serialize result: {e}"}}}}"#)
    }))
}

fn hub_err(e: HubError) -> ErrorInfo {
    ErrorInfo::new(e.code(), e.to_string())
}

fn to_value<T: Serialize>(v: T) -> Result<Value, ErrorInfo> {
    serde_json::to_value(v).map_err(|e| ErrorInfo::new("internal", format!("cannot serialize result: {e}")))
}

/// Whether the token in a `hello` frame is the daemon token.
fn hello_token_valid(expected: &str, presented: Option<&AuthToken>) -> bool {
    presented.is_some_and(|t| constant_time_eq(t.as_str().as_bytes(), expected.as_bytes()))
}

/// Sends a close frame with `code` and `reason`, without waiting long for the peer.
async fn close_with<S>(sink: &mut S, code: u16, reason: &'static str)
where
    S: SinkExt<WsMessage> + Unpin,
{
    let close = WsMessage::Close(Some(CloseFrame { code, reason: Utf8Bytes::from_static(reason) }));
    let _ = tokio::time::timeout(Duration::from_secs(2), sink.send(close)).await;
}

struct Connection {
    state: ServerState,
    subscriptions: HashSet<SessionId>,
    /// Per session: events up to this seq are already part of a snapshot the client received.
    skip: HashMap<SessionId, u64>,
    out_tx: mpsc::UnboundedSender<Outgoing>,
    /// Commands that act on sessions go through one ordered lane (see `run_lane`), so commands
    /// written in order on this socket reach the sessions in that order.
    lane_tx: mpsc::UnboundedSender<(u64, Command)>,
    /// Commands handed to the lane, and how many of them the lane has passed to their sessions.
    lane_sent: u64,
    lane_done: watch::Receiver<u64>,
    /// This client shows browser pages in a pane of its own (`browser_client`).
    dock: Option<browser_view::DockClaim>,
    /// Its live view of a session's browser (`browser_view`).
    viewer: Option<browser_view::Viewer>,
    /// The terminals it shows (`terminal_attach`), by id.
    terminals: HashMap<String, terminal::Viewer>,
}

enum Flow {
    Continue,
    Close(Option<CloseFrame>),
}

impl Connection {
    async fn run(socket: WebSocket, state: ServerState, auth: WsAuth) {
        let (mut sink, mut stream) = socket.split();
        // Subscribe before the handshake so no event emitted after hello is missed. A socket that
        // has not shown its token yet subscribes only once it has.
        let early_events = matches!(auth, WsAuth::Done).then(|| state.hub.inner.subscribe_wire());
        let hello_timeout = if early_events.is_some() { HELLO_TIMEOUT } else { UNAUTHENTICATED_HELLO_TIMEOUT };
        let hello = tokio::select! {
            _ = state.closing.cancelled() => return,
            r = tokio::time::timeout(hello_timeout, stream.next()) => r,
        };
        let first = match hello {
            Ok(Some(Ok(WsMessage::Text(t)))) if early_events.is_some() || t.len() <= MAX_UNAUTHENTICATED_FRAME_BYTES => {
                serde_json::from_str::<ClientFrame>(t.as_str()).ok()
            }
            _ => None,
        };
        let mut events = match first {
            Some(ClientFrame { id, cmd: Command::Hello { token, .. } }) => {
                if matches!(auth, WsAuth::Hello { .. }) && !hello_token_valid(&state.info.token, token.as_ref()) {
                    let err = ErrorInfo::new("unauthorized", "missing or invalid token in hello");
                    let _ = Self::send(&mut sink, response_frame(id, Err(err))).await;
                    close_with(&mut sink, 1008, "unauthorized").await;
                    return;
                }
                // Authenticated: the slot reserved for sockets still waiting on their token is free again.
                drop(auth);
                let events = early_events.unwrap_or_else(|| state.hub.inner.subscribe_wire());
                let result = to_value(HelloResult {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: state.info.version.clone(),
                    pid: state.info.pid,
                    features: codado_core::protocol::FEATURES.iter().map(|f| (*f).to_owned()).collect(),
                    build: state.build.clone(),
                    exe: state.exe.clone(),
                    app_container: state.app_container.clone(),
                });
                if let Flow::Close(_) = Self::send(&mut sink, response_frame(id, result)).await {
                    return;
                }
                events
            }
            _ => {
                close_with(&mut sink, 1008, "the first command must be hello").await;
                return;
            }
        };

        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (lane_tx, lane_rx) = mpsc::unbounded_channel();
        let (done_tx, lane_done) = watch::channel(0u64);
        tokio::spawn(run_lane(state.hub.clone(), lane_rx, out_tx.clone(), done_tx));
        let mut conn = Connection {
            state: state.clone(),
            subscriptions: HashSet::new(),
            skip: HashMap::new(),
            out_tx,
            lane_tx,
            lane_sent: 0,
            lane_done,
            dock: None,
            viewer: None,
            terminals: HashMap::new(),
        };
        let close = loop {
            let flow = tokio::select! {
                biased;
                _ = state.closing.cancelled() => {
                    Flow::Close(Some(CloseFrame { code: 1001, reason: Utf8Bytes::from_static("daemon stopping") }))
                }
                Some(out) = out_rx.recv() => conn.send_outgoing(&mut sink, out).await,
                msg = stream.next() => match msg {
                    Some(Ok(WsMessage::Text(t))) => conn.on_text(&mut sink, t.as_str()).await,
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => Flow::Close(None),
                    Some(Ok(_)) => Flow::Continue,
                },
                ev = events.recv() => match ev {
                    Ok(ev) => conn.forward(&mut sink, &ev).await,
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("websocket client lagged by {n} events; closing so it re-syncs");
                        Flow::Close(Some(CloseFrame { code: 1013, reason: Utf8Bytes::from_static("lagged; reconnect and re-sync") }))
                    }
                    Err(broadcast::error::RecvError::Closed) => Flow::Close(None),
                },
            };
            if let Flow::Close(frame) = flow {
                break frame;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            if let Some(frame) = close {
                let _ = sink.send(WsMessage::Close(Some(frame))).await;
            }
            let _ = sink.close().await;
        })
        .await;
    }

    async fn send<S>(sink: &mut S, frame: Utf8Bytes) -> Flow
    where
        S: SinkExt<WsMessage> + Unpin,
    {
        // A client that stops reading must not pin this task (and the daemon's shutdown) forever.
        match tokio::time::timeout(SEND_TIMEOUT, sink.send(WsMessage::Text(frame))).await {
            Ok(Ok(())) => Flow::Continue,
            Ok(Err(_)) => Flow::Close(None),
            Err(_) => {
                tracing::debug!("websocket client stopped reading; closing");
                Flow::Close(None)
            }
        }
    }

    async fn send_outgoing<S>(&mut self, sink: &mut S, out: Outgoing) -> Flow
    where
        S: SinkExt<WsMessage> + Unpin,
    {
        match out {
            Outgoing::Frame(f) => Self::send(sink, f).await,
            Outgoing::Snapshot { session_id, seq, frame } => {
                let entry = self.skip.entry(session_id).or_insert(0);
                *entry = (*entry).max(seq);
                Self::send(sink, frame).await
            }
        }
    }

    async fn forward<S>(&mut self, sink: &mut S, ev: &Arc<WireEvent>) -> Flow
    where
        S: SinkExt<WsMessage> + Unpin,
    {
        let sid = ev.event.session_id();
        // Only events a snapshot reflects can be "already in the snapshot". Activity and job
        // events are not emitted in step with the session's own events either, so they must not
        // end the skip window.
        if ev.event.in_snapshot()
            && let Some(sid) = sid
            && let Some(&upto) = self.skip.get(sid)
        {
            if ev.seq <= upto {
                return Flow::Continue;
            }
            self.skip.remove(sid);
        }
        let wanted = ev.event.is_session_level() || sid.is_some_and(|s| self.subscriptions.contains(s));
        if !wanted {
            return Flow::Continue;
        }
        Self::send(sink, ev.frame()).await
    }

    /// Starts a live view whose frames and state go out on this socket.
    fn start_viewer(&self, req: browser_view::ViewRequest) -> browser_view::Viewer {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let out = self.out_tx.clone();
        tokio::spawn(async move {
            while let Some(v) = rx.recv().await {
                let event = match v {
                    browser_view::ViewOut::Frame { session, tab, frame, data, width, height } => {
                        codado_core::protocol::Event::BrowserFrame { session_id: session, tab, frame, data, width, height }
                    }
                    browser_view::ViewOut::State(state) => codado_core::protocol::Event::BrowserViewState { state },
                };
                let Ok(json) = serde_json::to_string(&codado_core::protocol::ServerFrame::Event { event }) else { continue };
                if out.send(Outgoing::Frame(Utf8Bytes::from(json))).is_err() {
                    break;
                }
            }
        });
        browser_view::Viewer::start(req, tx)
    }

    /// Shows a terminal on this socket (again from the start of what is kept, if it did already).
    fn attach_terminal(&mut self, id: &str, cols: u16, rows: u16) -> Result<Value, ErrorInfo> {
        let (tx, mut rx) = mpsc::unbounded_channel::<terminal::Output>();
        self.terminals.remove(id);
        let (viewer, info) = terminal::view(id, cols, rows, tx).map_err(|e| ErrorInfo::new("terminal", e))?;
        let out = self.out_tx.clone();
        tokio::spawn(async move {
            use base64::Engine as _;
            while let Some(p) = rx.recv().await {
                let data = base64::engine::general_purpose::STANDARD.encode(&p.data);
                let event = codado_core::protocol::Event::TerminalOutput { terminal_id: p.id, data, offset: p.offset, reset: p.reset, replay: p.replay };
                let Ok(json) = serde_json::to_string(&codado_core::protocol::ServerFrame::Event { event }) else { continue };
                if out.send(Outgoing::Frame(Utf8Bytes::from(json))).is_err() {
                    break;
                }
            }
        });
        self.terminals.insert(id.to_owned(), viewer);
        to_value(info)
    }

    async fn on_text<S>(&mut self, sink: &mut S, text: &str) -> Flow
    where
        S: SinkExt<WsMessage> + Unpin,
    {
        let frame: ClientFrame = match serde_json::from_str(text) {
            Ok(f) => f,
            Err(e) => {
                let raw = serde_json::from_str::<Value>(text).ok();
                let id = raw.as_ref().and_then(|v| v.get("id").and_then(Value::as_u64));
                return match id {
                    Some(id) => {
                        // A command this daemon does not know (a newer client): a stable code the
                        // client hides the dependent UI on, instead of a malformed-frame error.
                        let err = match raw.as_ref().and_then(codado_core::protocol::unknown_command_type) {
                            Some(ty) => ErrorInfo::new(UNKNOWN_COMMAND, format!("unknown command `{}`", display_safe_name(&ty))),
                            None => ErrorInfo::new("bad_request", format!("invalid command: {e}")),
                        };
                        Self::send(sink, response_frame(id, Err(err))).await
                    }
                    None => {
                        tracing::debug!("ignoring malformed websocket frame: {e}");
                        Flow::Continue
                    }
                };
            }
        };
        let id = frame.id;
        let hub = self.state.hub.clone();
        match frame.cmd {
            Command::Hello { .. } => {
                let result = to_value(HelloResult {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: self.state.info.version.clone(),
                    pid: self.state.info.pid,
                    features: codado_core::protocol::FEATURES.iter().map(|f| (*f).to_owned()).collect(),
                    build: self.state.build.clone(),
                    exe: self.state.exe.clone(),
                    app_container: self.state.app_container.clone(),
                });
                Self::send(sink, response_frame(id, result)).await
            }
            Command::Subscribe { session_id } => {
                let result = match hub.session_exists(&session_id).await {
                    Ok(true) => {
                        self.subscriptions.insert(session_id);
                        Ok(json!({}))
                    }
                    Ok(false) => Err(hub_err(HubError::SessionNotFound(session_id))),
                    Err(e) => Err(hub_err(e)),
                };
                Self::send(sink, response_frame(id, result)).await
            }
            Command::Unsubscribe { session_id } => {
                self.subscriptions.remove(&session_id);
                Self::send(sink, response_frame(id, Ok(json!({})))).await
            }
            Command::Shutdown { mode } => {
                let flow = Self::send(sink, response_frame(id, Ok(json!({})))).await;
                let _ = sink.flush().await;
                let _ = self.state.shutdown.send(mode);
                flow
            }
            Command::GetSession { session_id } => {
                // Commands written before this one are reflected in the snapshot too.
                let sent = self.lane_sent;
                let _ = self.lane_done.wait_for(|&done| done >= sent).await;
                // Handled inline so that every event sent before the response is reflected in the
                // snapshot and (thanks to `skip`) every event sent after it is not.
                match hub.inner.snapshot_with_seq(&session_id).await {
                    Ok((snap, seq)) => {
                        let frame = match tokio::task::spawn_blocking(move || response_frame(id, to_value(&snap))).await {
                            Ok(frame) => frame,
                            Err(e) => response_frame(id, Err(ErrorInfo::new("internal", format!("snapshot task failed: {e}")))),
                        };
                        self.send_outgoing(sink, Outgoing::Snapshot { session_id, seq, frame }).await
                    }
                    Err(e) => Self::send(sink, response_frame(id, Err(hub_err(e)))).await,
                }
            }
            Command::BrowserClient { dock, home } => {
                if let Some(home) = home.filter(|p| p.x.is_finite() && p.y.is_finite()) {
                    browser_view::set_home(home);
                }
                if !dock {
                    self.dock = None;
                } else if self.dock.is_none() {
                    self.dock = Some(browser_view::claim_dock());
                }
                Self::send(sink, response_frame(id, Ok(json!({})))).await
            }
            Command::BrowserView { session_id, tab, width, height, scale } => {
                let state = browser_view::state_of(session_id.as_ref(), None);
                if session_id.is_none() {
                    self.viewer = None;
                } else {
                    let req = browser_view::ViewRequest { session: session_id, tab, width, height, scale };
                    match &self.viewer {
                        Some(v) => v.update(req),
                        None => self.viewer = Some(self.start_viewer(req)),
                    }
                }
                Self::send(sink, response_frame(id, to_value(state))).await
            }
            Command::BrowserViewAck { frame } => {
                if let Some(v) = &self.viewer {
                    v.ack(frame);
                }
                Self::send(sink, response_frame(id, Ok(json!({})))).await
            }
            Command::BrowserInput { session_id, tab, input } => {
                let out = self.out_tx.clone();
                tokio::spawn(async move {
                    let result = browser_view::input(&session_id, tab.as_deref(), input).await.map(|()| json!({})).map_err(|e| ErrorInfo::new("browser", e));
                    let _ = out.send(Outgoing::Frame(response_frame(id, result)));
                });
                Flow::Continue
            }
            Command::BrowserWindow { session_id, popped } => {
                let out = self.out_tx.clone();
                tokio::spawn(async move {
                    let state = browser_view::set_popped(&session_id, popped).await;
                    let _ = out.send(Outgoing::Frame(response_frame(id, to_value(state))));
                });
                Flow::Continue
            }
            // In order, on this task: what is typed must arrive as it was typed.
            Command::TerminalAttach { terminal_id, cols, rows } => {
                let result = self.attach_terminal(&terminal_id, cols, rows);
                Self::send(sink, response_frame(id, result)).await
            }
            Command::TerminalDetach { terminal_id } => {
                match terminal_id {
                    Some(t) => drop(self.terminals.remove(&t)),
                    None => self.terminals.clear(),
                }
                Self::send(sink, response_frame(id, Ok(json!({})))).await
            }
            Command::TerminalAck { terminal_id, offset } => {
                if let Some(v) = self.terminals.get(&terminal_id) {
                    v.ack(offset);
                }
                Self::send(sink, response_frame(id, Ok(json!({})))).await
            }
            Command::TerminalInput { terminal_id, data } => {
                let result = terminal::input(&terminal_id, &data).map(|()| json!({})).map_err(|e| ErrorInfo::new("terminal", e));
                Self::send(sink, response_frame(id, result)).await
            }
            Command::TerminalResize { terminal_id, cols, rows } => {
                let result = terminal::resize(&terminal_id, cols, rows).map(|()| json!({})).map_err(|e| ErrorInfo::new("terminal", e));
                Self::send(sink, response_frame(id, result)).await
            }
            Command::TerminalClose { terminal_id } => {
                self.terminals.remove(&terminal_id);
                let result = terminal::close(&terminal_id).map(|()| json!({})).map_err(|e| ErrorInfo::new("terminal", e));
                Self::send(sink, response_frame(id, result)).await
            }
            cmd @ (Command::SendMessage { .. }
            | Command::Abort { .. }
            | Command::DeleteSession { .. }
            | Command::RenameSession { .. }
            | Command::SetModel { .. }
            | Command::SetPermissionMode { .. }
            | Command::RespondPermission { .. }
            | Command::UpdateQueued { .. }
            | Command::RemoveQueued { .. }
            | Command::PromoteQueued { .. }
            | Command::ListAllowRules { .. }
            | Command::RemoveAllowRule { .. }
            | Command::RetryTurn { .. }
            | Command::CompactSession { .. }
            | Command::DiscardMessages { .. }
            | Command::RestoreMessages { .. }
            | Command::EraseMessages { .. }
            | Command::RewindFiles { .. }
            | Command::SetWatch { .. }
            | Command::ClearWatch { .. }) => {
                if let Command::DeleteSession { session_id } = &cmd {
                    self.subscriptions.remove(session_id);
                }
                self.lane_sent += 1;
                let _ = self.lane_tx.send((id, cmd));
                Flow::Continue
            }
            cmd => {
                let out = self.out_tx.clone();
                tokio::spawn(async move {
                    let result = execute(&hub, cmd).await;
                    let _ = out.send(Outgoing::Frame(response_frame(id, result)));
                });
                Flow::Continue
            }
        }
    }
}

/// Passes session commands to their sessions strictly in arrival order (validation and the
/// hand-over to the session actor are awaited one command at a time); waiting for the answers
/// happens concurrently, so a slow `abort` or `delete_session` holds nothing up.
async fn run_lane(
    hub: SessionHub,
    mut rx: mpsc::UnboundedReceiver<(u64, Command)>,
    out: mpsc::UnboundedSender<Outgoing>,
    done: watch::Sender<u64>,
) {
    let mut handed = 0u64;
    while let Some((id, cmd)) = rx.recv().await {
        match dispatch_ordered(&hub, cmd).await {
            Ordered::Answered(result) => {
                let _ = out.send(Outgoing::Frame(response_frame(id, result)));
            }
            Ordered::Pending(answer) => {
                let out = out.clone();
                tokio::spawn(async move {
                    let result = answer.await;
                    let _ = out.send(Outgoing::Frame(response_frame(id, result)));
                });
            }
        }
        handed += 1;
        let _ = done.send(handed);
    }
}

enum Ordered {
    Answered(Result<Value, ErrorInfo>),
    /// The session has the command; this resolves to its answer.
    Pending(BoxFuture<'static, Result<Value, ErrorInfo>>),
}

fn pending<T: Send + 'static>(
    dispatched: HubResult<Reply<T>>,
    answer: impl FnOnce(T) -> Result<Value, ErrorInfo> + Send + 'static,
) -> Ordered {
    match dispatched {
        Err(e) => Ordered::Answered(Err(hub_err(e))),
        Ok(reply) => Ordered::Pending(Box::pin(async move { reply.wait().await.map_err(hub_err).and_then(answer) })),
    }
}

async fn dispatch_ordered(hub: &SessionHub, cmd: Command) -> Ordered {
    let unit = |()| Ok(json!({}));
    match cmd {
        Command::SendMessage { session_id, text, attachments, delivery, origin, client_msg_id, keep_tools } => {
            let origin = origin.unwrap_or(MessageOrigin::User);
            pending(hub.dispatch_send(&session_id, text, attachments, delivery, origin, client_msg_id, keep_tools).await, to_value)
        }
        Command::Abort { session_id, keep_agents } => pending(hub.dispatch_abort(&session_id, keep_agents).await, |returned| {
            Ok(json!({ "returned_queue": to_value(returned)? }))
        }),
        Command::DeleteSession { session_id } => pending(hub.dispatch_delete(&session_id).await, unit),
        Command::RenameSession { session_id, title } => pending(hub.dispatch_rename(&session_id, title).await, unit),
        Command::SetModel { session_id, model, effort } => pending(hub.dispatch_set_model(&session_id, model, effort).await, unit),
        Command::SetPermissionMode { session_id, mode } => {
            pending(hub.dispatch_set_permission_mode(&session_id, mode).await, unit)
        }
        Command::RespondPermission { request_id, decision, note, pattern } => Ordered::Answered(
            hub.respond_permission_with(&request_id, decision, note, pattern).await.map(|()| json!({})).map_err(hub_err),
        ),
        Command::UpdateQueued { session_id, message_id, text } => pending(
            hub.dispatch_queue_edit(&session_id, message_id, crate::actor::QueueEdit::Text(text)).await,
            unit,
        ),
        Command::RemoveQueued { session_id, message_id } => {
            pending(hub.dispatch_queue_edit(&session_id, message_id, crate::actor::QueueEdit::Remove).await, unit)
        }
        Command::PromoteQueued { session_id, message_id } => {
            pending(hub.dispatch_queue_edit(&session_id, message_id, crate::actor::QueueEdit::Promote).await, unit)
        }
        Command::RemoveAllowRule { session_id, rule_id } => pending(hub.dispatch_remove_allow_rule(&session_id, rule_id).await, unit),
        Command::RetryTurn { session_id } => pending(hub.dispatch_retry_turn(&session_id).await, unit),
        Command::CompactSession { session_id, focus } => pending(hub.dispatch_compact_session(&session_id, focus).await, to_value),
        Command::DiscardMessages { session_id, message_id, scope, allow_summary_reset } => {
            pending(hub.dispatch_discard_messages(&session_id, message_id, scope, allow_summary_reset).await, to_value)
        }
        Command::RestoreMessages { session_id, message_ids, allow_summary_reset } => {
            pending(hub.dispatch_restore_messages(&session_id, message_ids, allow_summary_reset).await, to_value)
        }
        Command::EraseMessages { session_id, message_ids } => pending(hub.dispatch_erase_messages(&session_id, message_ids).await, to_value),
        Command::RewindFiles { session_id, message_id, rewind_id, overwrite, skip, conversation, allow_summary_reset } => {
            let request =
                crate::hub::RewindRequest { message_id, rewind_id, overwrite, skip, conversation, allow_summary_reset };
            pending(hub.dispatch_rewind_files(&session_id, request).await, to_value)
        }
        other => Ordered::Answered(execute(hub, other).await),
    }
}

/// A command type name a client sent, fit for an error message (it is echoed back).
fn display_safe_name(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).take(64).collect()
}

/// Commands that map directly onto the hub and need no ordering.
async fn execute(hub: &SessionHub, cmd: Command) -> Result<Value, ErrorInfo> {
    match cmd {
        Command::ListSessions => to_value(hub.list_sessions().await.map_err(hub_err)?),
        Command::PreviewFileRewind { session_id, message_id, rewind_id } => {
            to_value(hub.preview_file_rewind(&session_id, message_id, rewind_id).await.map_err(hub_err)?)
        }
        Command::ForkSession { session_id, message_id, position, title, model, effort } => {
            let req = crate::forks::ForkRequest { message_id, position, title, model, effort };
            to_value(hub.fork_session(&session_id, req).await.map_err(hub_err)?)
        }
        Command::StartPromptHelper { session_id, cwd, draft, attachments, model } => {
            to_value(hub.start_prompt_helper(session_id, cwd, draft, attachments, model).await.map_err(hub_err)?)
        }
        Command::ClosePromptHelper { helper_id } => {
            hub.close_prompt_helper(&helper_id).await.map_err(hub_err)?;
            Ok(Value::Object(serde_json::Map::new()))
        }
        Command::ArchiveSession { session_id, archived } => {
            hub.archive_session(&session_id, archived).await.map_err(hub_err)?;
            Ok(Value::Object(serde_json::Map::new()))
        }
        Command::AgentWorktreeDiff { session_id } => to_value(hub.agent_worktree_diff(&session_id).await.map_err(hub_err)?),
        Command::ResolveAgentWorktree { session_id, action } => to_value(hub.resolve_agent_worktree(&session_id, action).await.map_err(hub_err)?),
        Command::SetAgentOptions { session_id, worktrees, manager, models } => {
            if let Some(models) = models {
                hub.set_agent_models(&session_id, models).await.map_err(hub_err)?;
            }
            to_value(hub.set_agent_options(&session_id, worktrees, manager).await.map_err(hub_err)?)
        }
        Command::TerminalOpen { session_id, shell, cols, rows } => {
            let spec = hub.terminal_spec(&session_id, shell, cols, rows).await.map_err(hub_err)?;
            let info = tokio::task::spawn_blocking(move || terminal::open(spec)).await.map_err(|e| ErrorInfo::new("internal", e.to_string()))?;
            to_value(info.map_err(|e| ErrorInfo::new("terminal", e))?)
        }
        Command::TerminalRun { session_id, command, shell, cols, rows } => {
            let spec = hub.terminal_spec(&session_id, shell, cols, rows).await.map_err(hub_err)?;
            to_value(terminal::run(spec, &command).await.map_err(|e| ErrorInfo::new("terminal", e))?)
        }
        Command::ListMemories => {
            let dir = hub.memory_dir();
            let notes = tokio::task::spawn_blocking(move || codado_tools::memory::all(&dir)).await.map_err(|e| ErrorInfo::new("internal", e.to_string()))?;
            to_value(codado_core::protocol::ListMemoriesResult { notes })
        }
        Command::SaveMemory { project, name, description, kind, text } => {
            let dir = hub.memory_dir();
            let note = codado_core::protocol::MemoryNote { project: None, name, description, kind, text, updated_at: 0 };
            let saved = tokio::task::spawn_blocking(move || codado_tools::memory::save(&dir, project.as_deref().map(std::path::Path::new), note)).await;
            to_value(saved.map_err(|e| ErrorInfo::new("internal", e.to_string()))?.map_err(|e| ErrorInfo::new("invalid", e))?)
        }
        Command::DeleteMemory { project, name } => {
            let dir = hub.memory_dir();
            let gone = tokio::task::spawn_blocking(move || codado_tools::memory::delete(&dir, project.as_deref().map(std::path::Path::new), &name)).await;
            match gone.map_err(|e| ErrorInfo::new("internal", e.to_string()))?.map_err(|e| ErrorInfo::new("invalid", e))? {
                true => Ok(json!({})),
                false => Err(ErrorInfo::new("not_found", "there is no such note")),
            }
        }
        Command::ListAgentTypes { project } => to_value(hub.list_agent_types(project.as_deref()).await.map_err(hub_err)?),
        Command::SaveAgentType { project, replaces, path, agent_type } => to_value(hub.save_agent_type(project, replaces, path, *agent_type).await.map_err(hub_err)?),
        Command::DeleteAgentType { project, name, path } => {
            hub.delete_agent_type(project, name, path).await.map_err(hub_err)?;
            Ok(json!({}))
        }
        Command::TrustAgentType { project, name, path, allow, fingerprint } => to_value(hub.trust_agent_type(project, name, path, allow, fingerprint).await.map_err(hub_err)?),
        Command::TerminalList { session_id } => to_value(codado_core::protocol::TerminalListResult {
            terminals: match &session_id {
                Some(id) => terminal::list(id),
                None => tokio::task::spawn_blocking(terminal::list_busy).await.unwrap_or_default(),
            },
            shells: terminal::shells(),
        }),
        Command::GetAgentGroup { session_id } => to_value(hub.get_agent_group(&session_id).await.map_err(hub_err)?),
        Command::CreateSession { cwd, model, title, effort, permission_mode, parent_id, group_id, tags } => {
            let params = NewSession { cwd, model, title, effort, permission_mode, parent_id, group_id, tags };
            to_value(hub.create_session(params).await.map_err(hub_err)?)
        }
        Command::ListModels => to_value(hub.list_models()),
        Command::RefreshModels => to_value(hub.refresh_models().await.map_err(hub_err)?),
        Command::ScrubStore => hub.scrub_store().await.map(|()| json!({})).map_err(hub_err),
        Command::ListFiles { session_id, cwd, query, limit } => {
            to_value(hub.list_files(session_id.as_ref(), cwd.as_deref(), &query, limit).await.map_err(hub_err)?)
        }
        Command::GetConfig => to_value(ConfigResult { config: hub.get_config().await }),
        Command::UpdateConfig { patch, base_revision } => {
            to_value(ConfigResult { config: hub.update_config_at(patch, base_revision).await.map_err(hub_err)? })
        }
        Command::DismissConfigNotice { id } => to_value(ConfigResult { config: hub.dismiss_config_notice(&id).map_err(hub_err)? }),
        Command::SetApiKey { provider, key } => {
            to_value(hub.set_api_key(&provider, key.as_ref().map(ApiKey::as_str)).await.map_err(hub_err)?)
        }
        Command::TestProvider { provider } => to_value(hub.test_provider(&provider).await.map_err(hub_err)?),
        Command::ListSearchEngines => to_value(hub.list_search_engines()),
        Command::ListMcpServers { cwd } => to_value(hub.list_mcp_servers(cwd.as_deref())),
        Command::AddMcpServer { name, server } => to_value(hub.add_mcp_server(&name, server).await.map_err(hub_err)?),
        Command::UpdateMcpServer { name, server } => to_value(hub.update_mcp_server(&name, server).await.map_err(hub_err)?),
        Command::RemoveMcpServer { name } => hub.remove_mcp_server(&name).await.map(|()| json!({})).map_err(hub_err),
        Command::RestartMcpServer { name, project } => to_value(hub.restart_mcp_server(&name, project.as_deref()).await.map_err(hub_err)?),
        Command::McpServerLog { name, project } => to_value(hub.mcp_server_log(&name, project.as_deref()).map_err(hub_err)?),
        Command::TrustMcpServer { project, name, allow, fingerprint } => {
            to_value(hub.trust_mcp_server(&project, &name, allow, fingerprint.as_deref()).await.map_err(hub_err)?)
        }
        Command::McpSignIn { name, project } => to_value(hub.mcp_sign_in(&name, project.as_deref()).await.map_err(hub_err)?),
        Command::McpSignOut { name, project } => hub.mcp_sign_out(&name, project.as_deref()).await.map(|()| json!({})).map_err(hub_err),
        Command::ListMcpContext { session_id, cwd } => to_value(hub.list_mcp_context(session_id.as_ref(), cwd.as_deref()).await.map_err(hub_err)?),
        Command::GetMcpPrompt { session_id, cwd, server, name, arguments } => {
            to_value(hub.get_mcp_prompt(session_id.as_ref(), cwd.as_deref(), &server, &name, &arguments).await.map_err(hub_err)?)
        }
        Command::ReadMcpResource { session_id, cwd, server, uri } => {
            to_value(hub.read_mcp_resource(session_id.as_ref(), cwd.as_deref(), &server, &uri).await.map_err(hub_err)?)
        }
        Command::CompleteMcpArgument { session_id, cwd, server, prompt, template, argument, value, arguments } => {
            let of = codado_core::mcp::McpCompletionOf { prompt, template, argument, value, arguments };
            to_value(hub.complete_mcp_argument(session_id.as_ref(), cwd.as_deref(), &server, of).await.map_err(hub_err)?)
        }
        Command::SetSearchKey { engine, key } => {
            to_value(hub.set_search_key(&engine, key.as_ref().map(ApiKey::as_str)).await.map_err(hub_err)?)
        }
        Command::TestSearchEngine { engine } => to_value(hub.test_search_engine(&engine).await.map_err(hub_err)?),
        Command::BrowserStatus => to_value(hub.browser_status().await.map_err(hub_err)?),
        Command::InstallBrowser => to_value(hub.install_browser().await.map_err(hub_err)?),
        Command::ClearBrowserProfile => to_value(hub.clear_browser_profile().await.map_err(hub_err)?),
        Command::SetSolverKey { service, key } => to_value(hub.set_solver_key(&service, key.as_ref().map(ApiKey::as_str)).await.map_err(hub_err)?),
        Command::TestSolver { service } => to_value(hub.test_solver(&service).await.map_err(hub_err)?),
        Command::SetBrowserLogin { name, site, username, password } => {
            to_value(hub.set_browser_login(&name, &site, &username, password.as_ref().map(ApiKey::as_str)).await.map_err(hub_err)?)
        }
        Command::RemoveBrowserLogin { name } => to_value(hub.remove_browser_login(&name).await.map_err(hub_err)?),
        Command::RevealBrowserLogin { name } => to_value(hub.reveal_browser_login(&name).await.map_err(hub_err)?),
        Command::LspStatus => to_value(hub.lsp_status()),
        Command::DesktopActivity => to_value(hub.desktop_activity()),
        Command::SearchSessions { query, limit } => {
            to_value(SearchSessionsResult { results: hub.search_sessions(&query, limit).await.map_err(hub_err)? })
        }
        Command::UsageSummary { since } => to_value(hub.usage_summary(since).await.map_err(hub_err)?),
        Command::ListProviders => to_value(ListProvidersResult { providers: hub.list_providers() }),
        Command::ListProviderPresets => to_value(codado_core::protocol::ListProviderPresetsResult { presets: hub.list_provider_presets() }),
        Command::AddProvider { id, preset, base_url, api_key, force } => to_value(
            hub.add_provider(&id, preset.as_deref(), base_url.as_deref(), api_key.as_ref().map(ApiKey::as_str), force)
                .await
                .map_err(hub_err)?,
        ),
        Command::RemoveProvider { id } => hub.remove_provider(&id).await.map(|()| json!({})).map_err(hub_err),
        Command::UpdateProvider { id, edit, api_key, force } => {
            to_value(hub.update_provider(&id, &edit, api_key.as_ref().map(ApiKey::as_str), force).await.map_err(hub_err)?)
        }
        Command::GetWorkspaceInfo { cwd } => to_value(hub.workspace_info(&cwd).await.map_err(hub_err)?),
        Command::ListAllowRules { session_id } => {
            to_value(ListAllowRulesResult { rules: hub.list_allow_rules(&session_id).await.map_err(hub_err)? })
        }
        Command::ListJobs { session_id } => to_value(ListJobsResult { jobs: hub.list_jobs(session_id.as_ref()).await.map_err(hub_err)? }),
        Command::KillJob { job_id } => to_value(KillJobResult { job: hub.kill_job(&job_id).await.map_err(hub_err)? }),
        Command::SetWatch { session_id, objective, settings } => {
            to_value(WatchResult { watch: Some(hub.set_watch(&session_id, &objective, settings).await.map_err(hub_err)?) })
        }
        Command::ClearWatch { session_id } => hub.clear_watch(&session_id).await.map(|()| json!({})).map_err(hub_err),
        Command::GetWatch { session_id } => to_value(WatchResult { watch: hub.get_watch(&session_id).await.map_err(hub_err)? }),
        _ => Err(ErrorInfo::new("internal", "command handled by the connection")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(k.clone(), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn raster_sniffing_trusts_bytes_not_declarations() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        assert_eq!(sniff_raster(&png), Some("image/png"));
        assert_eq!(sniff_raster(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff_raster(b"GIF89a\x01\x00"), Some("image/gif"));
        assert_eq!(sniff_raster(b"GIF87a"), Some("image/gif"));
        assert_eq!(sniff_raster(b"RIFF\x00\x00\x00\x00WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_raster(b"RIFF\x00\x00\x00\x00WAVEfmt "), None);
        for active in [&b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..], b"<!doctype html><p>x</p>", b"<?xml version=\"1.0\"?>", b"", b"\x89PNG"] {
            assert_eq!(sniff_raster(active), None, "{:?}", String::from_utf8_lossy(active));
        }
    }

    #[test]
    fn downloads_are_inert_whatever_the_name_or_type() {
        let resp = download_response(Response::new(Body::empty()), None, "page.html");
        let h = resp.headers();
        assert_eq!(h[header::CONTENT_TYPE], "application/octet-stream");
        assert!(h[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("attachment;"));
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(h[header::CONTENT_SECURITY_POLICY], "sandbox; default-src 'none'");
        assert_eq!(h[CROSS_ORIGIN_RESOURCE_POLICY], "same-origin");
        assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(h[header::CACHE_CONTROL], "private, no-store");
        let image = download_response(Response::new(Body::empty()), Some("image/png"), "shot.png");
        assert_eq!(image.headers()[header::CONTENT_TYPE], "image/png");
        assert!(image.headers()[header::CONTENT_DISPOSITION].to_str().unwrap().starts_with("inline;"));
        assert_eq!(image.headers()[header::CONTENT_SECURITY_POLICY], "sandbox; default-src 'none'");
        assert_eq!(image.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn hello_tokens_are_compared_exactly() {
        assert!(hello_token_valid("secret", Some(&AuthToken::new("secret"))));
        assert!(!hello_token_valid("secret", Some(&AuthToken::new("secreT"))));
        assert!(!hello_token_valid("secret", Some(&AuthToken::new(""))));
        assert!(!hello_token_valid("secret", None));
    }

    #[tokio::test]
    async fn upload_bodies_are_bounded_and_must_keep_flowing() {
        use futures::stream;
        let chunks = |parts: Vec<&'static [u8]>| {
            Body::from_stream(stream::iter(parts.into_iter().map(|p| Ok::<_, std::io::Error>(bytes::Bytes::from_static(p)))))
        };
        let wait = Duration::from_secs(5);
        match read_body(chunks(vec![b"ab", b"cd"]), 4, wait, wait).await {
            BodyRead::Complete(b) => assert_eq!(b, b"abcd"),
            _ => panic!("a body at the limit is accepted"),
        }
        assert!(matches!(read_body(chunks(vec![b"ab", b"cde"]), 4, wait, wait).await, BodyRead::TooLarge));
        // A body that stops flowing is dropped after the idle timeout ...
        let stalled = Body::from_stream(stream::once(async { Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"a")) }).chain(stream::pending()));
        assert!(matches!(read_body(stalled, 1 << 20, Duration::from_millis(100), wait).await, BodyRead::TimedOut));
        // ... and one that trickles is dropped at the overall deadline.
        let trickle = Body::from_stream(stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Some((Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"x")), ()))
        }));
        assert!(matches!(read_body(trickle, 1 << 20, Duration::from_secs(1), Duration::from_millis(200)).await, BodyRead::TimedOut));
    }

    #[test]
    fn names_and_mimes() {
        assert_eq!(sanitize_name(Some(r"C:\Users\me\shot 1.png")), "shot 1.png");
        assert_eq!(sanitize_name(Some("../../etc/passwd")), "passwd");
        assert_eq!(sanitize_name(Some("..")), "attachment");
        assert_eq!(sanitize_name(None), "attachment");
        assert_eq!(sanitize_name(Some("a\u{0}b\nc.txt")), "abc.txt");
        assert_eq!(sanitize_name(Some(&"é".repeat(400))).chars().count(), MAX_NAME_CHARS);
        assert_eq!(mime_of(&headers(&[(header::CONTENT_TYPE, "Text/Plain; charset=utf-8")])), "text/plain");
        assert_eq!(mime_of(&HeaderMap::new()), "application/octet-stream");
    }

    #[test]
    fn response_frames_match_protocol() {
        let f = response_frame(7, Ok(json!({"a": 1})));
        let parsed: codado_core::protocol::ServerFrame = serde_json::from_str(f.as_str()).unwrap();
        assert_eq!(
            parsed,
            codado_core::protocol::ServerFrame::Response { id: 7, ok: true, result: json!({"a": 1}), error: None }
        );
        let f = response_frame(8, Err(ErrorInfo::new("invalid", "nope")));
        let parsed: codado_core::protocol::ServerFrame = serde_json::from_str(f.as_str()).unwrap();
        assert_eq!(
            parsed,
            codado_core::protocol::ServerFrame::Response {
                id: 8,
                ok: false,
                result: Value::Null,
                error: Some(ErrorInfo::new("invalid", "nope"))
            }
        );
    }
}
