//! Proof that the process on the daemon's port is the daemon that wrote `daemon.json`.
//!
//! `daemon.json` can outlive its daemon (a crash), and anything may then listen on the recorded
//! port. The token must not be handed to whatever answers, so before it is sent the client asks
//! for a keyed answer to a fresh challenge:
//!
//! ```text
//! GET /v1/health?nonce=<hex>        (no credentials)
//! -> { "ok": true, "proof": hex(HMAC-SHA256(key = token, "codado-daemon-v1" || nonce)) }
//! ```
//!
//! Only a process that knows the token can answer, and a fresh nonce makes a recorded answer
//! useless. The proof reveals nothing about the token (HMAC is a keyed PRF and the token is
//! 256 random bits). The daemon (`codado-daemon`'s `server`) uses [`daemon_proof`] too.

use crate::util::constant_time_eq;
use crate::{ClientError, Result};
use codado_core::protocol::DaemonInfo;
use sha2::{Digest, Sha256};
use std::fs::TryLockError;
use std::path::Path;
use std::time::Duration;

/// Domain separation: a proof for one purpose is no proof for another.
const CONTEXT: &[u8] = b"codado-daemon-v1";
const BLOCK: usize = 64;

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// HMAC-SHA256 (RFC 2104) of the concatenated `parts`.
fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&sha256(&[key]));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let ipad = block.map(|b| b ^ 0x36);
    let opad = block.map(|b| b ^ 0x5c);
    let mut inner: Vec<&[u8]> = Vec::with_capacity(parts.len() + 1);
    inner.push(&ipad);
    inner.extend_from_slice(parts);
    sha256(&[&opad, &sha256(&inner)])
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// The answer a daemon that owns `token` gives to the challenge `nonce` (hex, as sent).
pub fn daemon_proof(token: &str, nonce: &str) -> String {
    hex_encode(&hmac_sha256(token.as_bytes(), &[CONTEXT, nonce.as_bytes()]))
}

/// A challenge is lowercase hex of 8 to 64 random bytes; the daemon refuses anything else, so a
/// stranger cannot make it HMAC arbitrary data.
pub fn is_valid_nonce(nonce: &str) -> bool {
    (16..=128).contains(&nonce.len()) && nonce.bytes().all(|b| b.is_ascii_hexdigit())
}

fn new_nonce() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes[..]);
    hex_encode(&bytes)
}

/// Name of the single-instance lock a daemon keeps for its whole life, next to `daemon.json`.
pub(crate) const LOCK_FILE: &str = "daemon.lock";

/// Whether a daemon holds `<dir>/daemon.lock`. A recorded daemon that holds no lock is gone, so
/// the `daemon.json` that names it is stale and must not be trusted, whatever answers on its port.
///
/// Finding out takes a shared lock for an instant when the lock is free, so this runs only after
/// the listener has already proven itself: a free lock then means a stale file (an answering
/// process that knows the token while no daemon owns the data directory), never a daemon that is
/// merely starting up.
pub(crate) fn daemon_lock_held(dir: &Path) -> std::io::Result<bool> {
    let file = match std::fs::File::open(dir.join(LOCK_FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

pub(crate) fn health_probe_url(info: &DaemonInfo, nonce: &str) -> String {
    format!("http://127.0.0.1:{}/v1/health?nonce={nonce}", info.port)
}

/// Challenges the listener on `info.port` and checks its answer against `info.token`.
pub(crate) async fn verify(http: &reqwest::Client, info: &DaemonInfo, timeout: Duration) -> Result<()> {
    let port = info.port;
    let nonce = new_nonce();
    let resp = http
        .get(health_probe_url(info, &nonce))
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| {
            let why = if e.is_timeout() { "timed out".to_owned() } else { e.without_url().to_string() };
            ClientError::Connect(format!("daemon at 127.0.0.1:{port} did not answer the identity check: {why}"))
        })?;
    let status = resp.status();
    if !status.is_success() {
        return Err(ClientError::Connect(format!(
            "daemon at 127.0.0.1:{port} refused the identity check (HTTP {})",
            status.as_u16()
        )));
    }
    let body = resp
        .bytes()
        .await
        .map_err(|e| ClientError::Connect(format!("daemon at 127.0.0.1:{port}: {}", e.without_url())))?;
    let proof = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("proof").and_then(|p| p.as_str().map(str::to_owned)));
    let Some(proof) = proof else {
        return Err(ClientError::Connect(format!(
            "the process on 127.0.0.1:{port} did not prove it is the codado daemon that wrote daemon.json \
             (an older daemon without identity proofs, or something else); `codado stop --now` ends a stale daemon"
        )));
    };
    let expected = daemon_proof(&info.token, &nonce);
    if constant_time_eq(proof.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err(ClientError::Connect(format!(
            "the process on 127.0.0.1:{port} failed the identity check: it is not the daemon that wrote daemon.json \
             (stale daemon.json?); no credentials were sent"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_of(v: &[u8]) -> String {
        hex_encode(v)
    }

    // RFC 4231 test vectors.
    #[test]
    fn hmac_matches_rfc_4231() {
        assert_eq!(
            hex_of(&hmac_sha256(&[0x0b; 20], &[b"Hi There"])),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex_of(&hmac_sha256(b"Jefe", &[b"what do ya want ", b"for nothing?"])),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // A key longer than the block size is hashed first.
        assert_eq!(
            hex_of(&hmac_sha256(&[0xaa; 131], &[b"Test Using Larger Than Block-Size Key - Hash Key First"])),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn proofs_depend_on_token_and_nonce() {
        let nonce = "00112233445566778899aabbccddeeff";
        let a = daemon_proof("token-a", nonce);
        assert_eq!(a.len(), 64);
        assert_eq!(a, daemon_proof("token-a", nonce));
        assert_ne!(a, daemon_proof("token-b", nonce));
        assert_ne!(a, daemon_proof("token-a", "ffeeddccbbaa99887766554433221100"));
    }

    #[test]
    fn lock_check_tells_a_live_daemon_from_a_stale_file() {
        let dir = tempfile::tempdir().unwrap();
        // No lock file at all: nobody ever owned this directory.
        assert!(!daemon_lock_held(dir.path()).unwrap());
        let owner = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.path().join(LOCK_FILE))
            .unwrap();
        // The file exists but nobody holds it (the daemon crashed or exited).
        assert!(!daemon_lock_held(dir.path()).unwrap());
        // ... and the probe above did not leave the lock behind.
        owner.try_lock().expect("the check releases the shared lock it takes");
        assert!(daemon_lock_held(dir.path()).unwrap(), "a daemon holds the exclusive lock");
        drop(owner);
        assert!(!daemon_lock_held(dir.path()).unwrap(), "the lock dies with the daemon");
    }

    #[test]
    fn nonces_are_hex_of_sane_length() {
        let n = new_nonce();
        assert!(is_valid_nonce(&n), "{n}");
        assert_ne!(n, new_nonce());
        assert!(!is_valid_nonce(""));
        assert!(!is_valid_nonce("abc"));
        assert!(!is_valid_nonce(&"g".repeat(32)));
        assert!(!is_valid_nonce(&"a".repeat(129)));
        assert!(is_valid_nonce(&"A".repeat(16)));
    }
}
