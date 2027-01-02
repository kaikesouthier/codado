//! Shared types for every codado crate. The only I/O here is in [`paths`]: where codado keeps its
//! files and how the owner-only directories among them are created.

pub mod agent_type;
pub mod blob;
pub mod chat;
pub mod config;
pub mod ids;
pub mod mcp;
pub mod model;
pub mod paths;
pub mod protocol;
pub mod safety;
pub mod shellrule;
pub mod state;

pub use ids::*;
pub use model::*;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
