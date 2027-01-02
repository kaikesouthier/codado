//! A password on its way to one sign-in. It lives in memory only and is wiped when it is dropped;
//! what stays behind, to tell one password from another, is a hash with a key of this process.

use aws_lc_rs::{hmac, rand};
use std::sync::OnceLock;
use zeroize::Zeroizing;

pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Takes the bytes over without copying them. `None`: not text, which only the real program
    /// knows how to send.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        match String::from_utf8(bytes) {
            Ok(s) => Some(Self(Zeroizing::new(s))),
            Err(e) => {
                drop(Zeroizing::new(e.into_bytes()));
                None
            }
        }
    }

    pub(crate) fn reveal(&self) -> &str {
        &self.0
    }

    pub fn id(&self) -> SecretId {
        static KEY: OnceLock<hmac::Key> = OnceLock::new();
        let key = KEY.get_or_init(|| hmac::Key::generate(hmac::HMAC_SHA256, &rand::SystemRandom::new()).expect("random numbers"));
        let mut id = [0; 32];
        id.copy_from_slice(hmac::sign(key, self.0.as_bytes()).as_ref());
        SecretId(id)
    }
}

/// For a challenge nobody can have seen before.
pub(crate) fn random() -> Option<[u8; 32]> {
    let mut b = [0; 32];
    getrandom::fill(&mut b).ok()?;
    Some(b)
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret")
    }
}

/// Equal for equal passwords, and good for nothing else.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SecretId([u8; 32]);

impl std::fmt::Debug for SecretId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretId")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_can_be_compared_and_not_read() {
        let s = |t: &str| Secret::new(t.as_bytes().to_vec()).unwrap();
        assert_eq!(s("hunter2").id(), s("hunter2").id());
        assert_ne!(s("hunter2").id(), s("hunter3").id());
        assert_eq!(format!("{:?} {:?}", s("hunter2"), s("hunter2").id()), "Secret SecretId");
        assert!(Secret::new(vec![0xff, b'x']).is_none());
    }
}
