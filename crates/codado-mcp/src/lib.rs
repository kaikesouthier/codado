//! codado's Model Context Protocol client (see `docs/MCP_PLAN.md`).
//!
//! - [`transport`]: stdio (a child process in a killable tree), Streamable HTTP and legacy SSE.
//! - [`client::McpClient`]: the `initialize` handshake, requests with timeouts and cancellation,
//!   tools, resources, prompts, and the server's notifications.
//! - [`oauth`]: the MCP authorization flow for remote servers (discovery, dynamic registration,
//!   PKCE, refresh).
//! - [`names`]: the `mcp__<server>__<tool>` names the model sees, and `${VAR}` expansion.
//!
//! The daemon owns the servers' lifecycle (`codado-daemon/src/mcp/`); this crate only talks.

pub mod client;
pub mod jsonrpc;
pub mod names;
pub mod oauth;
pub mod transport;
pub mod types;

#[cfg(feature = "testserver")]
pub mod testserver;

pub use client::{ClientEvent, McpClient, McpError};
pub use transport::{Transport, TransportError, TransportEvent};
