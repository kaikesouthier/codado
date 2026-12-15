//! JSON-RPC 2.0 messages as MCP uses them.

use serde_json::{Value, json};

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// MCP: the request was cancelled (also used by codado for its own local failures).
    pub const REQUEST_CANCELLED: i64 = -32800;
    /// MCP 2025-06-18: elicitation / URL required; codado declares no such capability.
    pub const CONNECTION_CLOSED: i64 = -32000;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    fn from_value(v: &Value) -> Self {
        Self {
            code: v.get("code").and_then(Value::as_i64).unwrap_or(Self::INTERNAL_ERROR),
            message: v.get("message").and_then(Value::as_str).unwrap_or("error without a message").to_owned(),
            data: v.get("data").cloned(),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut e = json!({ "code": self.code, "message": self.message });
        if let Some(d) = &self.data {
            e["data"] = d.clone();
        }
        e
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

/// A message received from the other side.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// A request we must answer (`ping`, `roots/list`, ...).
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    /// The answer to one of our requests.
    Response { id: Value, result: Result<Value, RpcError> },
}

/// Reads one JSON value (a message or a batch) into messages. Malformed entries are dropped; the
/// caller logs what it could not read.
pub fn parse(v: Value) -> Vec<Incoming> {
    match v {
        Value::Array(items) => items.into_iter().filter_map(parse_one).collect(),
        other => parse_one(other).into_iter().collect(),
    }
}

fn parse_one(v: Value) -> Option<Incoming> {
    let Value::Object(mut map) = v else { return None };
    let id = map.remove("id").filter(|id| id.is_string() || id.is_number());
    match map.remove("method").and_then(|m| m.as_str().map(str::to_owned)) {
        Some(method) => {
            let params = map.remove("params").unwrap_or(Value::Null);
            Some(match id {
                Some(id) => Incoming::Request { id, method, params },
                None => Incoming::Notification { method, params },
            })
        }
        None => {
            let id = id?;
            if let Some(err) = map.get("error") {
                return Some(Incoming::Response { id, result: Err(RpcError::from_value(err)) });
            }
            Some(Incoming::Response { id, result: Ok(map.remove("result").unwrap_or(Value::Null)) })
        }
    }
}

pub fn request(id: i64, method: &str, params: Option<Value>) -> Value {
    let mut m = json!({ "jsonrpc": "2.0", "id": id, "method": method });
    if let Some(p) = params {
        m["params"] = p;
    }
    m
}

pub fn notification(method: &str, params: Option<Value>) -> Value {
    let mut m = json!({ "jsonrpc": "2.0", "method": method });
    if let Some(p) = params {
        m["params"] = p;
    }
    m
}

pub fn response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn error_response(id: Value, error: &RpcError) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": error.to_value() })
}

/// The id of a request we sent, as the number we keyed it by (servers may echo it as a string).
pub fn numeric_id(id: &Value) -> Option<i64> {
    id.as_i64().or_else(|| id.as_str().and_then(|s| s.parse().ok()))
}

/// Whether a message we are about to send is a request, and its id.
pub fn request_id(msg: &Value) -> Option<Value> {
    if msg.get("method").is_some() { msg.get("id").cloned() } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_of_every_kind_and_batches_are_read() {
        let got = parse(json!([
            {"jsonrpc": "2.0", "id": 1, "result": {"ok": true}},
            {"jsonrpc": "2.0", "id": "2", "error": {"code": -32601, "message": "nope"}},
            {"jsonrpc": "2.0", "method": "notifications/tools/list_changed"},
            {"jsonrpc": "2.0", "id": 7, "method": "ping"},
            "garbage",
            {"jsonrpc": "2.0"}
        ]));
        assert_eq!(got.len(), 4);
        assert!(matches!(&got[0], Incoming::Response { id, result: Ok(_) } if numeric_id(id) == Some(1)));
        assert!(matches!(&got[1], Incoming::Response { id, result: Err(e) } if numeric_id(id) == Some(2) && e.code == -32601));
        assert!(matches!(&got[2], Incoming::Notification { method, .. } if method == "notifications/tools/list_changed"));
        assert!(matches!(&got[3], Incoming::Request { method, .. } if method == "ping"));
    }

    #[test]
    fn requests_are_told_from_notifications() {
        assert_eq!(request_id(&request(5, "tools/list", None)), Some(json!(5)));
        assert_eq!(request_id(&notification("notifications/initialized", None)), None);
        assert_eq!(request_id(&response(json!(1), json!({}))), None);
    }
}
