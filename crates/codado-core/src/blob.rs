//! Content-addressed storage for attachment bytes and full tool outputs. Implemented by
//! `codado-store`; consumed by tools (e.g. `read` on an image) and the daemon.

use crate::ids::{AttachmentId, SessionId};
use crate::model::AttachmentMeta;
use async_trait::async_trait;
use std::io;

#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Stores bytes, returns their sha256 (lowercase hex). Idempotent.
    async fn put(&self, bytes: &[u8]) -> io::Result<String>;

    async fn get(&self, sha256: &str) -> io::Result<Vec<u8>>;

    /// Stores bytes and records attachment metadata. Detects image dimensions / text vs binary.
    async fn create_attachment(
        &self,
        session_id: Option<&SessionId>,
        name: &str,
        mime: &str,
        bytes: &[u8],
        source_path: Option<&str>,
    ) -> io::Result<AttachmentMeta>;

    async fn attachment(&self, id: &AttachmentId) -> io::Result<Option<AttachmentMeta>>;

    async fn attachment_bytes(&self, id: &AttachmentId) -> io::Result<Vec<u8>>;
}
