//! # wb-trust: paired devices and end-to-end encryption (protocol v2)
//!
//! Implements `docs/security.md`:
//! * [`Identity`]: a P-256 signing key and a P-256 HPKE key (the camera's, or a
//!   test device's), with key ids and ECDSA `r‖s` signatures.
//! * [`sealed`]: sealed boxes (HPKE base mode, DHKEM(P-256)/HKDF-SHA256/AES-256-GCM,
//!   body signed by the sender), the only thing that crosses the hub.
//! * [`hubauth`]: the device token the hub checks before relaying.
//! * [`setup`]: the setup code a phone shows the camera's lens, and the
//!   camera's hello sealed with a key derived from it.
//! * [`push`]: push alert notes sealed with a phone's push key.
//! * [`Trust`]: the camera's device registry and setup / invite / join /
//!   revoke policy. Pure: time is an input, persistence is JSON files.
//!
//! Everything here is host-tested, including against the vectors the Swift
//! implementation produces (`proto/fixtures/crypto/`).
#![forbid(unsafe_code)]

pub mod cloud;
pub mod hubauth;
mod keys;
pub mod ota;
pub mod push;
mod registry;
pub mod sealed;
pub mod setup;

pub use keys::{verify, write_private, Identity, PUB_LEN, SIG_LEN};
pub use registry::{Action, Incoming, Trust, INVITE_TTL_MS, MAX_INVITES, MAX_PENDING, SETUP_HELLOS};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not valid base64url, or a key / signature of the wrong shape.
    Encoding(&'static str),
    /// Decryption failed (wrong recipient, tampered, or not a sealed box).
    Open,
    /// The signature does not verify.
    BadSignature,
    /// The body is not for us, or its sender is unknown.
    Rejected(String),
    /// A repeated nonce.
    Replay,
    /// Not allowed by policy (message for the device).
    Denied(String),
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Encoding(what) => write!(f, "bad encoding: {what}"),
            Error::Open => write!(f, "sealed box did not open"),
            Error::BadSignature => write!(f, "bad signature"),
            Error::Rejected(why) => write!(f, "rejected: {why}"),
            Error::Replay => write!(f, "replayed message"),
            Error::Denied(why) => write!(f, "{why}"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// base64url without padding.
pub fn b64u(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn from_b64u(s: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s).map_err(|_| Error::Encoding("base64url"))
}

/// Key id: `b64u(SHA-256(sig_pub)[0..16])`.
pub fn key_id(sig_pub: &[u8]) -> String {
    b64u(&Sha256::digest(sig_pub)[..16])
}

/// The 8-digit safety code both phones show while a join waits for approval:
/// `u64_be(SHA-256("whitebox.v2 safety\0" ‖ camera sig_pub ‖ device sig_pub)[0..8]) mod 10^8`.
pub fn safety_code(camera_sig_pub: &[u8], device_sig_pub: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b"whitebox.v2 safety\0");
    h.update(camera_sig_pub);
    h.update(device_sig_pub);
    let d = h.finalize();
    let n = u64::from_be_bytes(d[..8].try_into().expect("8 bytes")) % 100_000_000;
    format!("{n:08}")
}

/// Bytes from the OS CSPRNG.
pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS random source");
    b
}

/// Constant-time equality.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_code_is_eight_digits() {
        let c = safety_code(&[4u8; 65], &[5u8; 65]);
        assert_eq!(c.len(), 8);
        assert!(c.bytes().all(|b| b.is_ascii_digit()));
        assert_ne!(c, safety_code(&[4u8; 65], &[6u8; 65]));
    }

    #[test]
    fn key_id_is_22_chars() {
        assert_eq!(key_id(&[4u8; 65]).len(), 22);
    }
}
