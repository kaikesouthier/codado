//! What the stand-in and the daemon say to each other on a loopback connection: a type byte, a
//! length and that many bytes.

use serde::{Deserialize, Serialize};

pub const MAX_FRAME: usize = 1 << 20;

// The stand-in says:
/// Random bytes, before anything else: whoever listens has to prove with [`PROOF`] that it is the
/// daemon. Another program may have got the port since.
pub const CHALLENGE: u8 = b'Q';
/// The request ([`Hello`]).
pub const HELLO: u8 = b'H';
/// The password, right after a [`Hello`] that announces one. A frame of its own, so that no text
/// form of the request can show it.
pub const PASSWORD: u8 = b'P';
/// What `ssh -G` printed.
pub const CONFIG: u8 = b'C';
/// The variables [`NEED_ENV`] asked for: names and values (JSON).
pub const ENV: u8 = b'V';
pub const STDIN: u8 = b'I';
pub const STDIN_END: u8 = b'E';
// The daemon says:
/// The challenge, signed with the secret ([`proof`]).
pub const PROOF: u8 = b'A';
/// Send the variables with names like these (JSON): `SendEnv` in the configuration.
pub const NEED_ENV: u8 = b'M';
/// Run `ssh -G` with these arguments (JSON) and send what it prints.
pub const NEED_CONFIG: u8 = b'N';
/// Use the real ssh; nothing ran.
pub const FALLBACK: u8 = b'F';
/// The server refused to let the user in; nothing ran, and the real program would only add one more
/// refusal. A byte (1: codado did not even try, see `Limits::pause`), then why.
pub const DENIED: u8 = b'D';
/// It runs: from here on there is no way back to the real ssh.
pub const STARTED: u8 = b'S';
pub const STDOUT: u8 = b'O';
pub const STDERR: u8 = b'R';
/// The exit code, four bytes, little endian. Then how it ended, when not by itself: the name of a
/// signal, or [`LOST`].
pub const EXIT: u8 = b'X';
/// The connection ended before the command did.
pub const LOST: &str = "lost";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Hello {
    pub secret: String,
    /// What the configuration depends on: the options and the destination as they were typed.
    pub target: Vec<String>,
    pub command: String,
    /// The command names a subsystem (`-s`, what scp asks for).
    #[serde(default)]
    pub subsystem: bool,
    /// The program `ssh -G` is asked of, and the folder it runs in: both change what it answers.
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub cwd: String,
    /// The destination, when OpenSSH's configuration has no say in it (PuTTY's tools).
    #[serde(default)]
    pub direct: Option<Direct>,
    /// A [`PASSWORD`] frame follows.
    #[serde(default)]
    pub password: bool,
    /// A key agent has keys the real program could use.
    #[serde(default)]
    pub agent: bool,
    /// Say [`STARTED`] only once the server has accepted the request.
    #[serde(default)]
    pub confirm: bool,
}

/// A destination PuTTY's tools named.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Direct {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub keys: Vec<std::path::PathBuf>,
    /// The only host keys to accept, as OpenSSH writes them ...
    pub host_keys: Vec<String>,
    /// ... or as `SHA256:` fingerprints.
    pub fingerprints: Vec<String>,
}

/// What only someone who knows the secret can answer to a challenge.
pub fn proof(secret: &str, challenge: &[u8]) -> Vec<u8> {
    use aws_lc_rs::hmac;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::sign(&key, &[b"codado ssh daemon ", challenge].concat()).as_ref().to_vec()
}

/// Compares in the same time whatever differs.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

pub fn frame(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 5);
    out.push(kind);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

pub fn length(head: &[u8; 5]) -> std::io::Result<usize> {
    let n = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if n > MAX_FRAME { Err(std::io::Error::other("frame too large")) } else { Ok(n) }
}
