//! One connection to one server: request/response matching, the `initialize` handshake,
//! cancellation and timeouts, and the server's notifications.

use crate::jsonrpc::{self, Incoming, RpcError};
use crate::transport::{Transport, TransportError, TransportEvent, log_line};
use crate::types::{CallToolResult, Completion, GetPromptResult, Implementation, InitializeResult, PROTOCOL_VERSION, Prompt, ReadResourceResult, Resource, ResourceTemplate, SUPPORTED_VERSIONS, ToolDef};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Something the server told the client's owner.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientEvent {
    ToolsChanged,
    ResourcesChanged,
    PromptsChanged,
    /// A line for the server's log (its stderr, `notifications/message`, transport notes).
    Log(String),
    /// The connection ended.
    Closed(String),
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum McpError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// The server answered with a JSON-RPC error.
    #[error("the server answered with an error: {0}")]
    Rpc(RpcError),
    #[error("the server did not answer within {} s", .0.as_secs())]
    Timeout(Duration),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Closed(String),
    #[error("{0}")]
    Protocol(String),
}

/// Answers the server's `roots/list`: the folders (`file:` URIs and names) as they are when it asks.
pub type Roots = Arc<dyn Fn() -> Vec<Root> + Send + Sync>;

/// One folder of a `roots/list` answer.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Root {
    pub uri: String,
    pub name: String,
}

type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, RpcError>>>>>;

struct Inner {
    transport: Arc<dyn Transport>,
    pending: Pending,
    next_id: AtomicI64,
    closed: CancellationToken,
    close_reason: Mutex<Option<String>>,
    roots: Option<Roots>,
}

/// A connected, initialized server. Cheap to clone.
#[derive(Clone)]
pub struct McpClient {
    inner: Arc<Inner>,
    init: Arc<InitializeResult>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl McpClient {
    /// Reads `events` from `transport`'s server and runs the `initialize` handshake within
    /// `timeout`. On failure the transport is closed.
    pub async fn start(
        transport: Arc<dyn Transport>,
        events: UnboundedReceiver<TransportEvent>,
        client_info: Implementation,
        timeout: Duration,
        out: UnboundedSender<ClientEvent>,
    ) -> Result<Self, McpError> {
        Self::start_with_roots(transport, events, client_info, timeout, out, None).await
    }

    /// [`Self::start`], offering the server the `roots` capability when `roots` is given.
    pub async fn start_with_roots(
        transport: Arc<dyn Transport>,
        events: UnboundedReceiver<TransportEvent>,
        client_info: Implementation,
        timeout: Duration,
        out: UnboundedSender<ClientEvent>,
        roots: Option<Roots>,
    ) -> Result<Self, McpError> {
        // Sampling and elicitation are not offered: requests for them are answered "method not
        // found".
        let capabilities = if roots.is_some() { json!({ "roots": { "listChanged": true } }) } else { json!({}) };
        let inner = Arc::new(Inner {
            transport: transport.clone(),
            pending: Default::default(),
            next_id: AtomicI64::new(1),
            closed: CancellationToken::new(),
            close_reason: Mutex::new(None),
            roots,
        });
        tokio::spawn(read_loop(inner.clone(), events, out));
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": capabilities,
            "clientInfo": { "name": client_info.name, "version": client_info.version, "title": client_info.title },
        });
        let handshake = async {
            let v = request(&inner, "initialize", Some(params), timeout, &CancellationToken::new()).await?;
            let init: InitializeResult =
                serde_json::from_value(v).map_err(|e| McpError::Protocol(format!("the server's `initialize` answer is malformed: {e}")))?;
            if !SUPPORTED_VERSIONS.contains(&init.protocol_version.as_str()) {
                return Err(McpError::Protocol(format!(
                    "the server speaks MCP {}, which codado does not support ({})",
                    log_line(&init.protocol_version),
                    SUPPORTED_VERSIONS.join(", ")
                )));
            }
            transport.initialized(&init.protocol_version).await;
            transport.send(jsonrpc::notification("notifications/initialized", None)).await?;
            Ok(init)
        };
        match handshake.await {
            Ok(init) => Ok(Self { inner, init: Arc::new(init) }),
            Err(e) => {
                transport.close().await;
                Err(e)
            }
        }
    }

    pub fn init(&self) -> &InitializeResult {
        &self.init
    }

    pub fn pid(&self) -> Option<u32> {
        self.inner.transport.pid()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.is_cancelled()
    }

    /// Fires when the connection ends.
    pub fn closed(&self) -> CancellationToken {
        self.inner.closed.clone()
    }

    /// One request, answered within `timeout` or cancelled with `cancel` (the server is told with
    /// `notifications/cancelled`).
    pub async fn request(&self, method: &str, params: Option<Value>, timeout: Duration, cancel: &CancellationToken) -> Result<Value, McpError> {
        request(&self.inner, method, params, timeout, cancel).await
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        self.inner.transport.send(jsonrpc::notification(method, params)).await.map_err(McpError::from)
    }

    /// Every tool (following `nextCursor`, at most 50 pages).
    pub async fn list_tools(&self, timeout: Duration) -> Result<Vec<ToolDef>, McpError> {
        self.list_all("tools/list", "tools", timeout, false).await
    }

    pub async fn list_resources(&self, timeout: Duration) -> Result<Vec<Resource>, McpError> {
        self.list_all("resources/list", "resources", timeout, true).await
    }

    pub async fn list_resource_templates(&self, timeout: Duration) -> Result<Vec<ResourceTemplate>, McpError> {
        self.list_all("resources/templates/list", "resourceTemplates", timeout, true).await
    }

    pub async fn list_prompts(&self, timeout: Duration) -> Result<Vec<Prompt>, McpError> {
        self.list_all("prompts/list", "prompts", timeout, true).await
    }

    /// Every page of a list. `timeout` is for all of them together (`whole`), or for each.
    async fn list_all<T: serde::de::DeserializeOwned>(&self, method: &str, key: &str, timeout: Duration, whole: bool) -> Result<Vec<T>, McpError> {
        let deadline = deadline_after(timeout);
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let left = if whole { deadline.saturating_duration_since(tokio::time::Instant::now()) } else { timeout };
            let v = match self.request(method, params, left, &CancellationToken::new()).await {
                Err(McpError::Timeout(_)) => return Err(McpError::Timeout(timeout)),
                r => r?,
            };
            if let Some(items) = v.get(key).and_then(Value::as_array) {
                for item in items {
                    match serde_json::from_value::<T>(item.clone()) {
                        Ok(t) => out.push(t),
                        Err(e) => tracing::debug!("skipping a malformed {key} entry: {e}"),
                    }
                }
            }
            cursor = v.get("nextCursor").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub async fn call_tool(&self, name: &str, arguments: Value, timeout: Duration, cancel: &CancellationToken) -> Result<CallToolResult, McpError> {
        let v = self.request("tools/call", Some(json!({ "name": name, "arguments": arguments })), timeout, cancel).await?;
        serde_json::from_value(v).map_err(|e| McpError::Protocol(format!("the server's tool result is malformed: {e}")))
    }

    pub async fn read_resource(&self, uri: &str, timeout: Duration) -> Result<ReadResourceResult, McpError> {
        let v = self.request("resources/read", Some(json!({ "uri": uri })), timeout, &CancellationToken::new()).await?;
        serde_json::from_value(v).map_err(|e| McpError::Protocol(format!("the server's resource is malformed: {e}")))
    }

    pub async fn get_prompt(&self, name: &str, arguments: Value, timeout: Duration) -> Result<GetPromptResult, McpError> {
        let v = self.request("prompts/get", Some(json!({ "name": name, "arguments": arguments })), timeout, &CancellationToken::new()).await?;
        serde_json::from_value(v).map_err(|e| McpError::Protocol(format!("the server's prompt is malformed: {e}")))
    }

    /// Values for one argument of a prompt (`{"type":"ref/prompt","name":…}`) or a resource
    /// template (`{"type":"ref/resource","uri":…}`); `known`: the arguments filled in so far.
    pub async fn complete(&self, reference: Value, argument: &str, value: &str, known: Value, timeout: Duration) -> Result<Completion, McpError> {
        let params = json!({ "ref": reference, "argument": { "name": argument, "value": value }, "context": { "arguments": known } });
        let v = self.request("completion/complete", Some(params), timeout, &CancellationToken::new()).await?;
        serde_json::from_value(v.get("completion").cloned().unwrap_or(Value::Null))
            .map_err(|e| McpError::Protocol(format!("the server's completion is malformed: {e}")))
    }

    /// Tells the server its roots changed (nothing for a connection that offered none).
    pub async fn roots_changed(&self) -> Result<(), McpError> {
        if self.inner.roots.is_none() {
            return Ok(());
        }
        self.notify("notifications/roots/list_changed", None).await
    }

    pub async fn ping(&self, timeout: Duration) -> Result<(), McpError> {
        self.request("ping", None, timeout, &CancellationToken::new()).await.map(|_| ())
    }

    /// Ends the connection.
    pub async fn close(&self) {
        self.inner.transport.close().await;
        shut(&self.inner, "closed");
    }
}

async fn request(inner: &Arc<Inner>, method: &str, params: Option<Value>, timeout: Duration, cancel: &CancellationToken) -> Result<Value, McpError> {
    if inner.closed.is_cancelled() {
        return Err(McpError::Closed(closed_reason(inner)));
    }
    let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    lock(&inner.pending).insert(id, tx);
    let deadline = deadline_after(timeout);
    let cancelled = |reason: &str| {
        lock(&inner.pending).remove(&id);
        let transport = inner.transport.clone();
        let note = jsonrpc::notification("notifications/cancelled", Some(json!({ "requestId": id, "reason": reason })));
        tokio::spawn(async move {
            let _ = transport.send(note).await;
        });
    };
    // Sending can itself take long (an HTTP server that answers a POST with JSON only once the
    // call is done): the timeout and cancellation apply to it too.
    let sent = tokio::select! {
        r = inner.transport.send(jsonrpc::request(id, method, params)) => r,
        _ = tokio::time::sleep_until(deadline) => {
            cancelled("timed out");
            return Err(McpError::Timeout(timeout));
        }
        _ = cancel.cancelled() => {
            cancelled("cancelled by the user");
            return Err(McpError::Cancelled);
        }
    };
    if let Err(e) = sent {
        lock(&inner.pending).remove(&id);
        return Err(e.into());
    }
    tokio::select! {
        r = rx => match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(McpError::Rpc(e)),
            Err(_) => Err(McpError::Closed(closed_reason(inner))),
        },
        _ = tokio::time::sleep_until(deadline) => {
            cancelled("timed out");
            Err(McpError::Timeout(timeout))
        }
        _ = cancel.cancelled() => {
            cancelled("cancelled by the user");
            Err(McpError::Cancelled)
        }
    }
}

/// `now + timeout`, or about a year from now for a timeout too large to add (a configured value
/// near `u64::MAX` seconds would make the addition panic).
pub fn deadline_after(timeout: Duration) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    now.checked_add(timeout).unwrap_or_else(|| now + Duration::from_secs(365 * 24 * 3600))
}

fn closed_reason(inner: &Inner) -> String {
    lock(&inner.close_reason).clone().unwrap_or_else(|| "the connection to the server is closed".to_owned())
}

/// Marks the connection closed and fails every request still waiting.
fn shut(inner: &Inner, reason: &str) {
    {
        let mut r = lock(&inner.close_reason);
        if r.is_none() {
            *r = Some(reason.to_owned());
        }
    }
    inner.closed.cancel();
    let waiting: Vec<_> = lock(&inner.pending).drain().collect();
    for (_, tx) in waiting {
        let _ = tx.send(Err(RpcError::new(RpcError::CONNECTION_CLOSED, reason)));
    }
}

async fn read_loop(inner: Arc<Inner>, mut events: UnboundedReceiver<TransportEvent>, out: UnboundedSender<ClientEvent>) {
    let reason = loop {
        let Some(ev) = events.recv().await else { break "the connection ended".to_owned() };
        match ev {
            TransportEvent::Message(v) => {
                for msg in jsonrpc::parse(v) {
                    handle(&inner, msg, &out);
                }
            }
            TransportEvent::Log(line) => {
                let _ = out.send(ClientEvent::Log(line));
            }
            TransportEvent::Closed(reason) => break reason,
        }
    };
    shut(&inner, &reason);
    let _ = out.send(ClientEvent::Closed(reason));
}

fn handle(inner: &Arc<Inner>, msg: Incoming, out: &UnboundedSender<ClientEvent>) {
    match msg {
        Incoming::Response { id, result } => {
            let tx = jsonrpc::numeric_id(&id).and_then(|n| lock(&inner.pending).remove(&n));
            if let Some(tx) = tx {
                let _ = tx.send(result);
            }
        }
        Incoming::Request { id, method, .. } => {
            let answer = match method.as_str() {
                "ping" => jsonrpc::response(id, json!({})),
                "roots/list" if inner.roots.is_some() => {
                    let roots = inner.roots.as_ref().map(|f| f()).unwrap_or_default();
                    jsonrpc::response(id, json!({ "roots": roots }))
                }
                // No sampling or elicitation: codado declared none of them.
                _ => jsonrpc::error_response(id, &RpcError::new(RpcError::METHOD_NOT_FOUND, format!("codado does not support `{}`", log_line(&method)))),
            };
            let transport = inner.transport.clone();
            tokio::spawn(async move {
                let _ = transport.send(answer).await;
            });
        }
        Incoming::Notification { method, params } => {
            let ev = match method.as_str() {
                "notifications/tools/list_changed" => Some(ClientEvent::ToolsChanged),
                "notifications/resources/list_changed" => Some(ClientEvent::ResourcesChanged),
                "notifications/prompts/list_changed" => Some(ClientEvent::PromptsChanged),
                "notifications/message" => {
                    let level = params.get("level").and_then(Value::as_str).unwrap_or("info");
                    let data = match params.get("data") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => other.to_string(),
                        None => String::new(),
                    };
                    Some(ClientEvent::Log(log_line(&format!("[{level}] {data}"))))
                }
                _ => None,
            };
            if let Some(ev) = ev {
                let _ = out.send(ev);
            }
        }
    }
}
