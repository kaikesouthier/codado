//! How messages reach a server: a child process on stdio, Streamable HTTP, or the legacy HTTP+SSE
//! transport. Every transport delivers what it receives as [`TransportEvent`]s on a channel the
//! client reads.

pub mod http;
pub mod legacy_sse;
pub mod stdio;

use async_trait::async_trait;
use serde_json::Value;
use std::time::Duration;

/// Something a transport received or noticed.
#[derive(Debug)]
pub enum TransportEvent {
    /// One JSON value from the server (a message or a batch).
    Message(Value),
    /// A line for the server's log (stderr, stray stdout, a dropped stream).
    Log(String),
    /// The connection ended; no more events follow.
    Closed(String),
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum TransportError {
    #[error("the connection to the server is closed")]
    Closed,
    /// HTTP 401: the server wants a token (or a fresh one). `resource_metadata` comes from the
    /// `WWW-Authenticate` header (RFC 9728).
    #[error("the server needs you to sign in")]
    Unauthorized { resource_metadata: Option<String>, scope: Option<String> },
    /// HTTP 404 for a request that carried a session id: the server forgot the session.
    #[error("the server ended the session")]
    SessionExpired,
    #[error("{0}")]
    Http(String),
    #[error("{0}")]
    Io(String),
}

/// A connection to one server.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Sends one message. The answer to a request arrives later as an event.
    async fn send(&self, msg: Value) -> Result<(), TransportError>;
    /// `initialize` succeeded with this protocol revision (HTTP then sends
    /// `MCP-Protocol-Version` and opens its stream for server messages).
    async fn initialized(&self, protocol_version: &str) {
        let _ = protocol_version;
    }
    /// Ends the connection (stdio: closes stdin, then kills the process tree; HTTP: `DELETE`).
    async fn close(&self);
    /// The process id of a stdio server.
    fn pid(&self) -> Option<u32> {
        None
    }
}

/// The longest message codado reads (a tool result with images can be large); also the most one
/// event of an event stream may hold before it is complete.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// The most one event stream may carry in all: a Streamable HTTP answer, or the legacy transport's
/// one long-lived stream (dropped past it, so the server is connected again).
pub const MAX_STREAM_BYTES: usize = 4 * MAX_MESSAGE_BYTES;
/// The longest log line kept (in characters).
pub const MAX_LOG_LINE_CHARS: usize = 2_000;

/// How long `close` waits for a server to exit on its own before killing it.
pub const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// Cuts a log line to [`MAX_LOG_LINE_CHARS`] and makes control characters visible.
pub fn log_line(text: &str) -> String {
    let mut out = String::new();
    for (i, c) in text.trim_end_matches(['\r', '\n']).chars().enumerate() {
        if i >= MAX_LOG_LINE_CHARS {
            out.push('…');
            break;
        }
        match c {
            '\t' => out.push(' '),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_lines_are_cut_and_never_carry_escapes() {
        assert_eq!(super::log_line("a\u{1b}[31mred\r\n"), "a\\u{1b}[31mred");
        let long = "x".repeat(5000);
        assert_eq!(super::log_line(&long).chars().count(), super::MAX_LOG_LINE_CHARS + 1);
    }
}
