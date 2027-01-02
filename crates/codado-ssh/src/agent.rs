//! Key agents. The real programs offer an agent's keys first, and the key decides who one is on
//! some servers (a git host): with such keys at hand a command is theirs.

use std::path::Path;
use std::time::Duration;

/// "Which keys do you have?", and the number of the answer.
const LIST: [u8; 5] = [0, 0, 0, 1, 11];
const KEYS: u8 = 12;

/// Whether the real `ssh` would find keys in its agent. `true` also when nobody can tell.
pub(crate) fn of_ssh(ssh: &Path) -> bool {
    let named = std::env::var_os("SSH_AUTH_SOCK").filter(|v| !v.is_empty());
    if crate::config::cygwin(ssh) {
        if named.is_none() {
            return false;
        }
        // Its socket is a thing of its own: ask the tool that comes with it. 1: no keys, 2: no agent.
        let mut c = crate::shim::plain(&ssh.with_file_name("ssh-add.exe"));
        let out = c.arg("-l").stdin(std::process::Stdio::null()).output();
        return !out.is_ok_and(|o| matches!(o.status.code(), Some(1 | 2)));
    }
    match named {
        Some(at) => has_keys(Path::new(&at)),
        None if cfg!(windows) => has_keys(Path::new(r"\\.\pipe\openssh-ssh-agent")),
        None => false,
    }
}

/// Asks the agent that listens there.
pub(crate) fn has_keys(at: &Path) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let at = at.to_owned();
    std::thread::spawn(move || tx.send(count(&at)));
    // One that hangs would also hang the real program, which is then the one to wait for it.
    rx.recv_timeout(Duration::from_secs(2)).ok().flatten() != Some(0)
}

/// `Some(0)` also when nobody listens; `None`: it does not say.
fn count(at: &Path) -> Option<u32> {
    use std::io::{ErrorKind, Read, Write};
    #[cfg(unix)]
    let opened = std::os::unix::net::UnixStream::connect(at);
    #[cfg(not(unix))]
    let opened = std::fs::OpenOptions::new().read(true).write(true).open(at);
    let mut s = match opened {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Some(0),
        Err(_) => return None,
    };
    s.write_all(&LIST).ok()?;
    let mut head = [0u8; 9];
    s.read_exact(&mut head).ok()?;
    (head[4] == KEYS).then(|| u32::from_be_bytes([head[5], head[6], head[7], head[8]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_is_asked_for_its_keys() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        for (keys, yes) in [(0u32, false), (2, true)] {
            #[cfg(windows)]
            let (at, mut s) = {
                let at = std::path::PathBuf::from(format!(r"\\.\pipe\codado-test-{}-{keys}", dir.path().file_name().unwrap().display()));
                let s = tokio::net::windows::named_pipe::ServerOptions::new().create(&at).unwrap();
                (at, s)
            };
            #[cfg(unix)]
            let (at, l) = {
                let at = dir.path().join(keys.to_string());
                (at.clone(), tokio::net::UnixListener::bind(at).unwrap())
            };
            let agent = tokio::spawn(async move {
                #[cfg(windows)]
                s.connect().await.unwrap();
                #[cfg(unix)]
                let (mut s, _) = l.accept().await.unwrap();
                let mut asked = [0; 5];
                s.read_exact(&mut asked).await.unwrap();
                assert_eq!(asked, LIST);
                s.write_all(&[&[0, 0, 0, 5, KEYS], &keys.to_be_bytes()[..]].concat()).await.unwrap();
                // The other side reads before this one closes.
                let _ = s.read(&mut asked).await;
            });
            let at2 = at.clone();
            assert_eq!(tokio::task::spawn_blocking(move || has_keys(&at2)).await.unwrap(), yes);
            agent.await.unwrap();
        }
        assert!(!has_keys(&dir.path().join("nobody")));
    }
}
