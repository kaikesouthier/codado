//! Live model catalog: seeded from a cache file at start (so startup never waits on the
//! network), refreshed in the background and on demand.

use crate::hub::HubInner;
use crate::util;
use codado_core::ModelInfo;
use codado_core::protocol::{Event, NoticeLevel};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const REFRESH_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const CACHE_FILE: &str = "models-cache.json";

pub(crate) fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_FILE)
}

/// Reads the cached catalog; a missing or corrupt file yields nothing.
pub(crate) fn load_cache(path: &Path) -> Option<Vec<ModelInfo>> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice::<Vec<ModelInfo>>(&bytes) {
        Ok(models) if !models.is_empty() => Some(models),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("ignoring corrupt model cache {}: {e}", path.display());
            None
        }
    }
}

pub(crate) fn write_cache(path: &Path, models: &[ModelInfo]) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(models).map_err(std::io::Error::other)?;
    util::write_atomic(path, &json)
}

/// Refreshes every provider (one refresh at a time), writes the cache, announces the result.
pub(crate) async fn refresh(hub: &Arc<HubInner>) -> Vec<ModelInfo> {
    let _guard = hub.refresh_lock().lock().await;
    let warnings = hub.providers().refresh_all().await;
    for w in warnings {
        hub.bus.emit(Event::Notice { session_id: None, level: NoticeLevel::Warn, message: format!("Model discovery: {w}") });
    }
    persist_and_announce(hub).await
}

/// Writes the current catalog to the cache file, sends `models_updated`, and a `provider_status`
/// for every provider whose model count (or anything else) changed.
pub(crate) async fn persist_and_announce(hub: &Arc<HubInner>) -> Vec<ModelInfo> {
    let models = hub.providers().list_models();
    let path = cache_path(&hub.data_dir);
    let to_write = models.clone();
    match tokio::task::spawn_blocking(move || write_cache(&path, &to_write)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("cannot write the model cache: {e}"),
        Err(e) => tracing::warn!("model cache task failed: {e}"),
    }
    hub.bus.emit(Event::ModelsUpdated { count: u32::try_from(models.len()).unwrap_or(u32::MAX) });
    for status in hub.provider_statuses() {
        hub.publish_provider_status(&status.id);
    }
    models
}

/// Refreshes now and then every `REFRESH_EVERY` until `stop` fires.
pub(crate) fn spawn_refresh_loop(hub: Arc<HubInner>, stop: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = refresh(&hub) => {}
            }
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(REFRESH_EVERY) => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> ModelInfo {
        ModelInfo {
            provider: "deepseek".into(),
            id: id.into(),
            display_name: id.into(),
            context_window: 1,
            max_output_tokens: 1,
            supports_images: false,
            supports_reasoning: false,
            supports_tools: true,
            effort_levels: vec![],
            pricing: None,
            source: "discovered".into(),
            context_source: None,
        }
    }

    #[test]
    fn cache_round_trip_and_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        assert!(load_cache(&path).is_none());
        write_cache(&path, &[model("a"), model("b")]).unwrap();
        let loaded = load_cache(&path).unwrap();
        assert_eq!(loaded.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        std::fs::write(&path, b"{not json").unwrap();
        assert!(load_cache(&path).is_none());
        std::fs::write(&path, b"[]").unwrap();
        assert!(load_cache(&path).is_none());
    }
}
