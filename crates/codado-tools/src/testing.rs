//! Test support: an in-memory [`BlobStore`] and a [`ToolCtx`] builder, for this crate's tests
//! and for other crates that exercise tools without a real store.

use crate::{FileTimes, JobRegistry, OutputSink, ToolCtx};
use async_trait::async_trait;
use codado_core::blob::BlobStore;
use codado_core::config::{Limits, ShellConfig};
use codado_core::{AttachmentId, AttachmentKind, AttachmentMeta, SessionId};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// In-memory blob store. Keys look like sha256 hex but are a fast non-cryptographic hash.
#[derive(Default)]
pub struct MemoryBlobStore {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    attachments: Mutex<HashMap<AttachmentId, AttachmentMeta>>,
}

impl MemoryBlobStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of distinct blobs stored.
    pub fn blob_count(&self) -> usize {
        self.blobs.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn key(bytes: &[u8]) -> String {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        let a = h.finish();
        bytes.len().hash(&mut h);
        let b = h.finish();
        format!("{a:016x}{b:016x}{a:016x}{b:016x}")
    }
}

#[async_trait]
impl BlobStore for MemoryBlobStore {
    async fn put(&self, bytes: &[u8]) -> io::Result<String> {
        let key = Self::key(bytes);
        self.blobs.lock().unwrap_or_else(|e| e.into_inner()).entry(key.clone()).or_insert_with(|| bytes.to_vec());
        Ok(key)
    }

    async fn get(&self, sha256: &str) -> io::Result<Vec<u8>> {
        self.blobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(sha256)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such blob"))
    }

    async fn create_attachment(
        &self,
        _session_id: Option<&SessionId>,
        name: &str,
        mime: &str,
        bytes: &[u8],
        source_path: Option<&str>,
    ) -> io::Result<AttachmentMeta> {
        let sha256 = self.put(bytes).await?;
        let kind = match imagesize::blob_size(bytes) {
            Ok(d) if d.width > 0 && d.height > 0 => AttachmentKind::Image { width: d.width as u32, height: d.height as u32 },
            _ if std::str::from_utf8(bytes).is_ok() => AttachmentKind::Text,
            _ => AttachmentKind::Binary,
        };
        let meta = AttachmentMeta {
            id: AttachmentId::new(),
            name: name.to_owned(),
            mime: mime.to_owned(),
            size: bytes.len() as u64,
            sha256,
            kind,
            source_path: source_path.map(str::to_owned),
        };
        self.attachments.lock().unwrap_or_else(|e| e.into_inner()).insert(meta.id.clone(), meta.clone());
        Ok(meta)
    }

    async fn attachment(&self, id: &AttachmentId) -> io::Result<Option<AttachmentMeta>> {
        Ok(self.attachments.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned())
    }

    async fn attachment_bytes(&self, id: &AttachmentId) -> io::Result<Vec<u8>> {
        let meta = self
            .attachment(id)
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such attachment"))?;
        self.get(&meta.sha256).await
    }
}

/// A context rooted at `cwd` with default limits, auto shell, a fresh session and an
/// in-memory blob store.
pub fn test_ctx(cwd: &Path) -> ToolCtx {
    ToolCtx {
        session_id: SessionId::new(),
        cwd: cwd.to_path_buf(),
        cancel: CancellationToken::new(),
        detach: CancellationToken::new(),
        wait_over: CancellationToken::new(),
        output: OutputSink::none(),
        files: Arc::new(FileTimes::new()),
        blobs: Arc::new(MemoryBlobStore::new()),
        limits: Limits::default(),
        jobs: Arc::new(JobRegistry::new()),
        shell: ShellConfig::default(),
        supports_images: false,
        policy: Arc::new(crate::ToolPolicy::default()),
        subagent: None,
        user_note: None,
        mode: codado_core::PermissionMode::default(),
        history: None,
        memory: None,
        images: crate::ImageTally::default(),
    }
}
