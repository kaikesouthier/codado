//! Streamable HTTP (MCP 2025-03-26 and later): each message is a `POST`; the server answers with
//! one JSON message or an SSE stream. Server messages outside a request come on an optional `GET`
//! stream. The session id the server assigns is sent back on every request.
//!
//! codado's network rules apply: no redirect is followed, no system proxy is used, errors never
//! carry the URL (only [`codado_provider::redact_url`]'s form of it) and text from the server is
//! cut and made printable before it is logged.

use super::{MAX_MESSAGE_BYTES, MAX_STREAM_BYTES, Transport, TransportError, TransportEvent, log_line};
use crate::jsonrpc;
use async_trait::async_trait;
use codado_provider::sse::SseParser;
use futures::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

pub const SESSION_HEADER: &str = "mcp-session-id";
pub const VERSION_HEADER: &str = "mcp-protocol-version";

/// Tokens of a server that uses OAuth (see `crate::oauth`).
#[async_trait]
pub trait Auth: Send + Sync {
    /// The access token to send now, if any.
    async fn token(&self) -> Option<String>;
    /// The server refused `rejected` (HTTP 401). True when a new token is ready to try once more
    /// (it was refreshed).
    async fn refresh(&self, rejected: Option<&str>) -> bool;
}

/// Where a remote server is and what every request carries.
#[derive(Clone)]
pub struct HttpSpec {
    pub url: url::Url,
    pub headers: HeaderMap,
    pub auth: Option<Arc<dyn Auth>>,
}

impl HttpSpec {
    /// Checks the address (`http` or `https`, no user name or password in it) and the headers.
    pub fn new(url: &str, headers: &[(String, String)], auth: Option<Arc<dyn Auth>>) -> Result<Self, TransportError> {
        let url = check_url(url)?;
        let mut map = HeaderMap::new();
        for (k, v) in headers {
            let name = HeaderName::from_bytes(k.trim().as_bytes())
                .map_err(|_| TransportError::Http(format!("`{}` is not a valid header name", log_line(k))))?;
            let mut value = HeaderValue::from_str(v.trim())
                .map_err(|_| TransportError::Http(format!("the value of header `{name}` is not valid (line breaks or control characters)")))?;
            value.set_sensitive(true);
            map.insert(name, value);
        }
        Ok(Self { url, headers: map, auth })
    }
}

/// An `http`/`https` URL without credentials.
pub fn check_url(raw: &str) -> Result<url::Url, TransportError> {
    let url = url::Url::parse(raw.trim()).map_err(|_| TransportError::Http(format!("`{}` is not a valid URL", codado_provider::redact_url(raw))))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(TransportError::Http("the server's URL must start with http:// or https://".to_owned()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(TransportError::Http("the server's URL may not carry a user name or password; use headers".to_owned()));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(TransportError::Http("the server's URL has no host".to_owned()));
    }
    Ok(url)
}

/// The HTTP client of every MCP connection: no redirects, no system proxy.
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("codado/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default()
}

/// A network failure, without the URL reqwest puts in its errors.
pub(crate) fn net_error(e: reqwest::Error, url: &url::Url) -> TransportError {
    let kind = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else {
        "request failed"
    };
    let detail = e.without_url().to_string();
    TransportError::Http(format!("{} {kind}: {}", codado_provider::redact_url(url.as_str()), log_line(&detail)))
}

/// `resource_metadata` and `scope` of a `WWW-Authenticate: Bearer ...` header.
pub fn parse_www_authenticate(headers: &HeaderMap) -> (Option<String>, Option<String>) {
    let mut metadata = None;
    let mut scope = None;
    for v in headers.get_all(WWW_AUTHENTICATE) {
        let Ok(text) = v.to_str() else { continue };
        for (k, v) in auth_params(text) {
            match k.to_ascii_lowercase().as_str() {
                "resource_metadata" => metadata = Some(v),
                "scope" => scope = Some(v),
                _ => {}
            }
        }
    }
    (metadata, scope)
}

/// `key="value"` and `key=value` pairs of an authentication challenge.
fn auth_params(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text.trim();
    if let Some((scheme, after)) = rest.split_once(' ')
        && !scheme.contains('=')
    {
        rest = after;
    }
    while !rest.is_empty() {
        rest = rest.trim_start_matches([' ', ',']);
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_owned();
        rest = &rest[eq + 1..];
        let value;
        if let Some(stripped) = rest.strip_prefix('"') {
            let mut v = String::new();
            let mut chars = stripped.char_indices();
            let mut end = stripped.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        if let Some((_, n)) = chars.next() {
                            v.push(n);
                        }
                    }
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    c => v.push(c),
                }
            }
            value = v;
            rest = &stripped[end.min(stripped.len())..];
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim().to_owned();
            rest = &rest[end..];
        }
        out.push((key, value));
    }
    out
}

/// Sends a request built by `make` with the spec's headers and the current token; on 401 asks
/// [`Auth::refresh`] once and tries again.
pub(crate) async fn send_authed(
    spec: &HttpSpec,
    extra: HeaderMap,
    make: impl Fn(HeaderMap) -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, TransportError> {
    let mut retried = false;
    loop {
        let token = match &spec.auth {
            Some(a) => a.token().await,
            None => None,
        };
        let mut headers = spec.headers.clone();
        for (k, v) in &extra {
            headers.insert(k.clone(), v.clone());
        }
        if let Some(t) = &token
            && let Ok(mut v) = HeaderValue::from_str(&format!("Bearer {t}"))
        {
            v.set_sensitive(true);
            headers.insert(AUTHORIZATION, v);
        }
        let resp = make(headers).send().await.map_err(|e| net_error(e, &spec.url))?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            let (resource_metadata, scope) = parse_www_authenticate(resp.headers());
            if !retried
                && let Some(a) = &spec.auth
                && a.refresh(token.as_deref()).await
            {
                retried = true;
                continue;
            }
            return Err(TransportError::Unauthorized { resource_metadata, scope });
        }
        return Ok(resp);
    }
}

/// Reads a whole body, refusing more than [`MAX_MESSAGE_BYTES`].
pub(crate) async fn read_body(mut resp: reqwest::Response, url: &url::Url) -> Result<Vec<u8>, TransportError> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| net_error(e, url))? {
        if out.len() + chunk.len() > MAX_MESSAGE_BYTES {
            return Err(TransportError::Http(format!("the server's answer is larger than {} MiB", MAX_MESSAGE_BYTES >> 20)));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// A short, printable piece of an error body.
pub(crate) fn snippet(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let cut: String = text.chars().take(300).collect();
    format!(": {}", log_line(&cut.replace(['\r', '\n'], " ")))
}

fn is_event_stream(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("text/event-stream"))
}

/// The answer a request gets when the server cannot give one (so the caller does not wait for
/// its timeout).
fn synthetic_error(id: &Value, message: &str) -> Value {
    jsonrpc::error_response(id.clone(), &jsonrpc::RpcError::new(jsonrpc::RpcError::CONNECTION_CLOSED, message))
}

/// Whether `v` (a message or a batch) answers the request `id`.
fn answers(v: &Value, id: &Value) -> bool {
    let one = |m: &Value| m.get("method").is_none() && m.get("id") == Some(id);
    match v {
        Value::Array(items) => items.iter().any(one),
        other => one(other),
    }
}

/// Reads an SSE response, delivering each message; returns whether it answered `request`.
pub(crate) async fn pump_sse(
    resp: reqwest::Response,
    events: &UnboundedSender<TransportEvent>,
    closed: &CancellationToken,
    request: Option<&Value>,
) -> bool {
    let stream = resp.bytes_stream().map(|r| r.map_err(|e| log_line(&e.without_url().to_string())));
    pump_events(stream, events, closed, request, MAX_MESSAGE_BYTES, MAX_STREAM_BYTES).await
}

/// [`pump_sse`] over any byte stream: drops the stream when one event grows past `max_event`
/// bytes before it is complete (the parser would buffer it whole) or when the stream carried
/// `max_total` bytes in all.
pub(crate) async fn pump_events<S>(
    mut stream: S,
    events: &UnboundedSender<TransportEvent>,
    closed: &CancellationToken,
    request: Option<&Value>,
    max_event: usize,
    max_total: usize,
) -> bool
where
    S: futures::Stream<Item = Result<bytes::Bytes, String>> + Unpin,
{
    let mut parser = SseParser::new();
    let mut answered = false;
    let mut size = 0usize;
    let mut dropped = false;
    let mut deliver = |data: &str, event: Option<&str>| {
        if !matches!(event, None | Some("message")) || data.trim().is_empty() {
            return;
        }
        match serde_json::from_str::<Value>(data) {
            Ok(v) => {
                if request.is_some_and(|id| answers(&v, id)) {
                    answered = true;
                }
                let _ = events.send(TransportEvent::Message(v));
            }
            Err(_) => {
                let _ = events.send(TransportEvent::Log(format!("event stream: {}", log_line(data))));
            }
        }
    };
    loop {
        let chunk = tokio::select! {
            _ = closed.cancelled() => return answered,
            c = stream.next() => c,
        };
        match chunk {
            Some(Ok(bytes)) => {
                size += bytes.len();
                if size > max_total {
                    let _ = events.send(TransportEvent::Log(format!("dropped an event stream past {} MiB", max_total >> 20)));
                    dropped = true;
                    break;
                }
                for ev in parser.push(&bytes) {
                    deliver(&ev.data, ev.event.as_deref());
                }
                if parser.buffered_bytes() > max_event {
                    let _ = events.send(TransportEvent::Log(format!("dropped an event stream: one event passed {} MiB", max_event >> 20)));
                    dropped = true;
                    break;
                }
            }
            Some(Err(e)) => {
                let _ = events.send(TransportEvent::Log(format!("event stream ended: {e}")));
                break;
            }
            None => break,
        }
    }
    // What is left of a dropped stream is a piece of an event, not a message.
    if !dropped && let Some(ev) = parser.finish() {
        deliver(&ev.data, ev.event.as_deref());
    }
    answered
}

struct Inner {
    spec: HttpSpec,
    client: reqwest::Client,
    session: Mutex<Option<String>>,
    protocol: Mutex<Option<String>>,
    events: UnboundedSender<TransportEvent>,
    closed: CancellationToken,
}

pub struct HttpTransport {
    inner: Arc<Inner>,
}

impl HttpTransport {
    pub fn new(spec: HttpSpec, events: UnboundedSender<TransportEvent>) -> Self {
        Self {
            inner: Arc::new(Inner {
                spec,
                client: client(),
                session: Mutex::new(None),
                protocol: Mutex::new(None),
                events,
                closed: CancellationToken::new(),
            }),
        }
    }

    /// The session id the server assigned, if any.
    pub fn session_id(&self) -> Option<String> {
        self.inner.session.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Inner {
    /// Session id and protocol version headers.
    fn session_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(s) = self.session.lock().unwrap_or_else(|e| e.into_inner()).as_deref()
            && let Ok(v) = HeaderValue::from_str(s)
        {
            h.insert(SESSION_HEADER, v);
        }
        if let Some(p) = self.protocol.lock().unwrap_or_else(|e| e.into_inner()).as_deref()
            && let Ok(v) = HeaderValue::from_str(p)
        {
            h.insert(VERSION_HEADER, v);
        }
        h
    }

    /// Server messages outside requests, on a `GET` stream. A server that offers none answers 405.
    async fn listen(self: Arc<Self>) {
        let mut failures = 0u32;
        while !self.closed.is_cancelled() {
            let mut extra = self.session_headers();
            extra.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
            let resp = send_authed(&self.spec, extra, |h| self.client.get(self.spec.url.clone()).headers(h)).await;
            match resp {
                Ok(r) if r.status() == StatusCode::METHOD_NOT_ALLOWED || r.status() == StatusCode::NOT_FOUND => return,
                Ok(r) if r.status().is_success() && is_event_stream(&r) => {
                    failures = 0;
                    pump_sse(r, &self.events, &self.closed, None).await;
                }
                Ok(r) => {
                    failures += 1;
                    if failures == 1 {
                        let _ = self.events.send(TransportEvent::Log(format!("the server's event stream answered HTTP {}", r.status().as_u16())));
                    }
                }
                Err(TransportError::Unauthorized { .. }) => return,
                Err(e) => {
                    failures += 1;
                    if failures == 1 {
                        let _ = self.events.send(TransportEvent::Log(format!("the server's event stream failed: {e}")));
                    }
                }
            }
            if failures >= 5 {
                let _ = self.events.send(TransportEvent::Log("gave up on the server's event stream (it keeps failing)".to_owned()));
                return;
            }
            let wait = Duration::from_millis(500u64 << failures.min(6));
            tokio::select! {
                _ = self.closed.cancelled() => return,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn send(&self, msg: Value) -> Result<(), TransportError> {
        let me = &self.inner;
        if me.closed.is_cancelled() {
            return Err(TransportError::Closed);
        }
        let request = jsonrpc::request_id(&msg);
        let had_session = me.session.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let mut extra = me.session_headers();
        extra.insert(ACCEPT, HeaderValue::from_static("application/json, text/event-stream"));
        let resp = send_authed(&me.spec, extra, |h| me.client.post(me.spec.url.clone()).headers(h).json(&msg)).await?;
        let status = resp.status();
        if let Some(id) = resp.headers().get(SESSION_HEADER).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty()) {
            *me.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_owned());
        }
        if status == StatusCode::NOT_FOUND && had_session {
            return Err(TransportError::SessionExpired);
        }
        if status == StatusCode::ACCEPTED || status == StatusCode::NO_CONTENT {
            if let Some(id) = &request {
                let _ = me.events.send(TransportEvent::Message(synthetic_error(id, "the server accepted the request without answering it")));
            }
            return Ok(());
        }
        if !status.is_success() {
            let body = read_body(resp, &me.spec.url).await.unwrap_or_default();
            return Err(TransportError::Http(format!("the server answered HTTP {}{}", status.as_u16(), snippet(&body))));
        }
        if is_event_stream(&resp) {
            let inner = me.clone();
            tokio::spawn(async move {
                let answered = pump_sse(resp, &inner.events, &inner.closed, request.as_ref()).await;
                if !answered
                    && let Some(id) = &request
                    && !inner.closed.is_cancelled()
                {
                    let _ = inner.events.send(TransportEvent::Message(synthetic_error(id, "the server closed the stream before answering")));
                }
            });
            return Ok(());
        }
        let body = read_body(resp, &me.spec.url).await?;
        if body.iter().all(u8::is_ascii_whitespace) {
            if let Some(id) = &request {
                let _ = me.events.send(TransportEvent::Message(synthetic_error(id, "the server sent an empty answer")));
            }
            return Ok(());
        }
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) => {
                let _ = me.events.send(TransportEvent::Message(v));
                Ok(())
            }
            Err(_) => Err(TransportError::Http(format!("the server's answer is not JSON{}", snippet(&body)))),
        }
    }

    async fn initialized(&self, protocol_version: &str) {
        *self.inner.protocol.lock().unwrap_or_else(|e| e.into_inner()) = Some(protocol_version.to_owned());
        tokio::spawn(self.inner.clone().listen());
    }

    async fn close(&self) {
        let me = &self.inner;
        if me.closed.is_cancelled() {
            return;
        }
        me.closed.cancel();
        if me.session.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            let extra = me.session_headers();
            let delete = send_authed(&me.spec, extra, |h| me.client.delete(me.spec.url.clone()).headers(h));
            let _ = tokio::time::timeout(Duration::from_secs(3), delete).await;
        }
        let _ = me.events.send(TransportEvent::Closed("closed".to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn challenges_are_read() {
        let mut h = HeaderMap::new();
        h.insert(
            WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Bearer error="invalid_token", resource_metadata="https://x.example/.well-known/oauth-protected-resource", scope="read write""#),
        );
        let (m, s) = parse_www_authenticate(&h);
        assert_eq!(m.as_deref(), Some("https://x.example/.well-known/oauth-protected-resource"));
        assert_eq!(s.as_deref(), Some("read write"));
        assert_eq!(auth_params(r#"Bearer a=1, b="x\"y""#), vec![("a".into(), "1".into()), ("b".into(), "x\"y".into())]);
    }

    #[test]
    fn urls_and_headers_are_checked() {
        assert!(check_url("https://mcp.example.com/mcp").is_ok());
        assert!(check_url("ftp://x").is_err());
        assert!(check_url("https://user:pw@x.example/").is_err());
        assert!(HttpSpec::new("https://x.example", &[("X-Key".into(), "a\nb".into())], None).is_err());
        assert!(HttpSpec::new("https://x.example", &[("bad name".into(), "v".into())], None).is_err());
        let s = HttpSpec::new("https://x.example", &[("Authorization".into(), "Bearer t".into())], None).unwrap();
        assert!(s.headers.get(AUTHORIZATION).unwrap().is_sensitive());
    }

    fn chunks(parts: Vec<Vec<u8>>) -> impl futures::Stream<Item = Result<bytes::Bytes, String>> + Unpin {
        futures::stream::iter(parts.into_iter().map(|p| Ok(bytes::Bytes::from(p))))
    }

    fn logs(rx: &mut tokio::sync::mpsc::UnboundedReceiver<TransportEvent>) -> (Vec<Value>, Vec<String>) {
        let (mut msgs, mut lines) = (Vec::new(), Vec::new());
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TransportEvent::Message(v) => msgs.push(v),
                TransportEvent::Log(l) => lines.push(l),
                TransportEvent::Closed(_) => {}
            }
        }
        (msgs, lines)
    }

    #[tokio::test]
    async fn an_event_that_never_ends_is_dropped_not_buffered_whole() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ok = br#"data: {"jsonrpc":"2.0","method":"a"}"#.to_vec();
        // A complete event, then one that keeps growing without a blank line.
        let mut parts = vec![[ok.clone(), b"\n\n".to_vec()].concat(), b"data: ".to_vec()];
        parts.extend(std::iter::repeat_n(vec![b'x'; 1024], 64));
        pump_events(chunks(parts), &tx, &CancellationToken::new(), None, 16 * 1024, 1 << 30).await;
        let (msgs, lines) = logs(&mut rx);
        assert_eq!(msgs.len(), 1, "the complete event was delivered");
        assert!(lines.iter().any(|l| l.contains("one event passed")), "{lines:?}");
    }

    #[tokio::test]
    async fn a_stream_past_its_total_is_dropped() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ev = b"data: {\"jsonrpc\":\"2.0\",\"method\":\"a\"}\n\n".to_vec();
        let parts = std::iter::repeat_n(ev, 1000).collect();
        pump_events(chunks(parts), &tx, &CancellationToken::new(), None, 1 << 20, 4 * 1024).await;
        let (msgs, lines) = logs(&mut rx);
        assert!(msgs.len() < 200, "{}", msgs.len());
        assert!(lines.iter().any(|l| l.contains("dropped an event stream past")), "{lines:?}");
    }

    #[test]
    fn answers_are_matched_by_id() {
        assert!(answers(&json!({"jsonrpc": "2.0", "id": 3, "result": {}}), &json!(3)));
        assert!(!answers(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}), &json!(3)));
        assert!(answers(&json!([{"jsonrpc": "2.0", "method": "x"}, {"jsonrpc": "2.0", "id": 3, "error": {}}]), &json!(3)));
    }
}
