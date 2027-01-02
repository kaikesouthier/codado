//! The daemon's shared SSH connections (crate `codado-ssh`), offered to the agents' shells.

use anyhow::Context;
use codado_daemon::{DaemonModule, ModuleCtx};
use codado_ssh::{Limits, Pool, shim};
use codado_tools::ssh_front::{self, Front};
use std::path::PathBuf;
use std::sync::Arc;

pub struct SharedSsh {
    pub data_dir: PathBuf,
}

#[async_trait::async_trait]
impl DaemonModule for SharedSsh {
    fn name(&self) -> &'static str {
        "shared-ssh"
    }

    async fn run(self: Arc<Self>, ctx: ModuleCtx) -> anyhow::Result<()> {
        if !ctx.config.ssh.share {
            return Ok(());
        }
        let exe = std::env::current_exe().context("cannot locate the codado executable")?;
        let dir = shim::install(&self.data_dir.join("ssh"), &exe).context("writing the ssh scripts")?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        // Only the commands of this daemon's agents know it.
        let secret = format!("{:032x}{:032x}", rand::random::<u128>(), rand::random::<u128>());
        let env = (codado_ssh::ENV.to_owned(), format!("{}/{secret}", listener.local_addr()?));
        ssh_front::set(Some(Front { posix: shim::shell_path(&dir), dir, env }));
        tokio::select! {
            () = codado_ssh::serve(listener, secret, Pool::new(Limits::default())) => {}
            () = ctx.shutdown.cancelled() => {}
        }
        ssh_front::set(None);
        Ok(())
    }
}
