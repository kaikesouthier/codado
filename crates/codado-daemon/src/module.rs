//! Extension point for in-daemon modules (watchguard, orchestrator, schedulers...).

use crate::hub::SessionHub;
use async_trait::async_trait;
use codado_core::config::Config;
use codado_store::Store;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct ModuleCtx {
    pub hub: SessionHub,
    pub config: Arc<Config>,
    /// Fires when the daemon begins shutting down; modules should return soon after.
    pub shutdown: CancellationToken,
    /// Direct store access for module state that does not belong in `Session.meta`.
    pub store: Store,
}

#[async_trait]
pub trait DaemonModule: Send + Sync {
    fn name(&self) -> &'static str;
    async fn run(self: Arc<Self>, ctx: ModuleCtx) -> anyhow::Result<()>;
}
