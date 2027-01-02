//! One SSH connection per server, shared by every command of every agent.
//!
//! An agent types `ssh`, as it always did. In codado's shells that name is a stand-in
//! ([`shim`]) that hands the command to the daemon, which runs it over a connection it keeps
//! open ([`pool`]). Whatever the stand-in does not know (a terminal, forwarding, a key with a
//! passphrase, a server seen for the first time) goes to the real `ssh` unchanged, so nothing works
//! worse than before. PuTTY's `plink` and `pscp` have stand-ins too, on Windows ([`putty`]).
//!
//! The real `ssh` also reads the configuration (`ssh -G`), and it alone learns new host keys.

mod agent;
pub mod args;
pub mod config;
pub mod pool;
#[cfg(windows)]
mod pscp;
pub mod putty;
pub mod secret;
pub mod serve;
pub mod shim;
#[cfg(windows)]
pub mod win;
pub mod wire;

pub use pool::{Limits, Pool};
pub use serve::serve;

/// Where the stand-in finds the daemon: `<address>/<secret>`.
pub const ENV: &str = "CODADO_SSH";
