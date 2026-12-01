//! The device token the hub checks before it relays for a device:
//! `b64u(payload) "." b64u(sig)`, `payload = {"d":"<device id>","t":<unix ms>}`,
//! `sig = ECDSA(dev_sig, "whitebox.v2 hub-auth\0" ‖ b64u(payload))`.
//! The Worker verifies these (WebCrypto); this module makes them for tests
//! and checks the Swift-made ones in the cross-language vectors.
use serde::{Deserialize, Serialize};

use crate::{b64u, from_b64u, verify, Error, Identity, Result};

const CONTEXT: &[u8] = b"whitebox.v2 hub-auth\0";
/// Largest clock difference the hub accepts.
pub const MAX_SKEW_MS: u64 = 5 * 60 * 1000;

#[derive(Serialize, Deserialize)]
struct Payload {
    d: String,
    t: u64,
}

pub fn make_token(device: &Identity, now_ms: u64) -> String {
    let payload = b64u(&serde_json::to_vec(&Payload { d: device.id(), t: now_ms }).expect("serializes"));
    let mut m = CONTEXT.to_vec();
    m.extend_from_slice(payload.as_bytes());
    format!("{payload}.{}", b64u(&device.sign(&m)))
}

/// Check a token; `lookup` maps a device id to its registered `sig_pub`.
/// Returns the device id.
pub fn verify_token(token: &str, now_ms: u64, lookup: impl Fn(&str) -> Option<Vec<u8>>) -> Result<String> {
    let (payload, sig) = token.split_once('.').ok_or(Error::Encoding("token"))?;
    let p: Payload = serde_json::from_slice(&from_b64u(payload)?).map_err(|_| Error::Encoding("token payload"))?;
    if p.t.abs_diff(now_ms) > MAX_SKEW_MS {
        return Err(Error::Rejected("token time out of range".into()));
    }
    let key = lookup(&p.d).ok_or_else(|| Error::Rejected("unknown device".into()))?;
    let mut m = CONTEXT.to_vec();
    m.extend_from_slice(payload.as_bytes());
    verify(&key, &m, &from_b64u(sig)?)?;
    Ok(p.d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_round_trip() {
        let d = Identity::generate();
        let t = make_token(&d, 1_000_000);
        let key = d.sig_pub().to_vec();
        assert_eq!(verify_token(&t, 1_000_000 + 60_000, |id| (id == d.id()).then(|| key.clone())).unwrap(), d.id());
        assert!(verify_token(&t, 1_000_000 + MAX_SKEW_MS + 1, |_| Some(key.clone())).is_err());
        assert!(verify_token(&t, 1_000_000, |_| None).is_err());
        let other = Identity::generate().sig_pub().to_vec();
        assert_eq!(verify_token(&t, 1_000_000, |_| Some(other.clone())), Err(Error::BadSignature));
    }
}
