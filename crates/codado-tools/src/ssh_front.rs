//! Where an agent's shell finds codado's `ssh`, `scp`, `plink` and `pscp` (the shared connections,
//! crate `codado-ssh`). The daemon sets it once they can be served; without it nothing changes.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Front {
    /// The folder with the scripts. On Windows, `win` in it has programs of the same names,
    /// and `putty` only PuTTY's, for Git Bash.
    pub dir: PathBuf,
    /// The same as a POSIX shell writes it.
    pub posix: String,
    /// The variable the scripts read, and its value.
    pub env: (String, String),
}

static FRONT: Mutex<Option<Front>> = Mutex::new(None);

pub fn set(front: Option<Front>) {
    *FRONT.lock().unwrap_or_else(PoisonError::into_inner) = front;
}

pub(crate) fn get() -> Option<Front> {
    FRONT.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

impl Front {
    /// Puts the folder first on `PATH`. In the script, because Git Bash puts its own folders in
    /// front of whatever `PATH` it is started with. `sshpass` only where there is a real one: an
    /// agent that looks for it must not be told otherwise.
    pub(crate) fn prelude(&self) -> String {
        let dir = self.posix.replace('\'', "'\\''");
        let win = if cfg!(windows) { format!("'{dir}/putty':") } else { String::new() };
        format!("command -v sshpass >/dev/null 2>&1 && PATH='{dir}/pass':\"$PATH\"; PATH='{dir}':{win}\"$PATH\"; ")
    }

    /// `PATH` for the other shells (PowerShell, cmd), which take it as it is given.
    pub(crate) fn path(&self) -> Option<String> {
        let first = if cfg!(windows) { self.dir.join("win") } else { self.dir.clone() };
        let now = std::env::var_os("PATH")?;
        let all = std::env::join_paths(std::iter::once(first).chain(std::env::split_paths(&now))).ok()?;
        all.into_string().ok()
    }
}
