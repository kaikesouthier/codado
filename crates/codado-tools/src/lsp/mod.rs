//! Language servers that type-check a file after `edit` or `write` changed it, so the model
//! learns about compiler and type errors without a build. Design: docs/LSP_PLAN.md.
//!
//! The daemon owns one [`LspManager`]; after a successful edit it calls [`LspManager::check`] and
//! appends [`Report::model_text`] to the tool output, with [`Report::metadata`] as
//! `metadata.diagnostics`.

mod langs;
mod manager;
mod report;
mod rpc;
mod server;
#[cfg(test)]
mod tests;

pub use langs::Lang;
pub use manager::{CheckRequest, LspManager};
pub use report::{Diag, Report, Severity, Status};
