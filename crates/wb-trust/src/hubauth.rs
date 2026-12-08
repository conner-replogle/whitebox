//! The device token the hub checks before it relays for a device:
//! `b64u(payload) "." b64u(sig)`, with
//! `payload = {"d":"<device id>","t":<unix ms>,"c":"<camera hub id>","p":"ws"|"ice","n":"<b64u 12 random bytes>"}`
//! and `sig = ECDSA(dev_sig, "whitebox.v2 hub-auth\0" ‖ b64u(payload))`.
//! A token is good for one request (the hub remembers `n` until it expires),
//! for one camera (`c`) and one endpoint (`p`), within ±5 minutes (`t`).
//! The Worker verifies these (WebCrypto); this module makes them for tests
//! and checks the Swift-made ones in the cross-language vectors.
//!
//! A camera signs in with its own identity key the same way (no shared
//! secret, nothing to register): `payload = {"k":"<b64u sig_pub>","t":<unix ms>,"n":"<nonce>"}`,
//! signed under `"whitebox.v2 camera-auth\0"`. The hub checks the signature
//! against `k` and names the camera `key_id(k)`, its identity id: only the
//! holder of the key can be that camera. The separate context keeps a device
//! token from passing as a camera's or the other way round.
use serde::{Deserialize, Serialize};

use crate::{b64u, from_b64u, verify, Error, Identity, Result};

const CONTEXT: &[u8] = b"whitebox.v2 hub-auth\0";
const CAMERA_CONTEXT: &[u8] = b"whitebox.v2 camera-auth\0";
/// Largest clock difference the hub accepts.
pub const MAX_SKEW_MS: u64 = 5 * 60 * 1000;

/// What a token is for: the WebSocket (`/api/ws`), TURN credentials (`/api/ice`),
/// or E2E cloud recording storage (`/api/cloud/*`).
pub const PURPOSE_WS: &str = "ws";
pub const PURPOSE_ICE: &str = "ice";
pub const PURPOSE_CLOUD: &str = "cloud";

#[derive(Serialize, Deserialize)]
struct Payload {
    d: String,
    t: u64,
    c: String,
    p: String,
    n: String,
}

/// A checked token.
#[derive(Debug, PartialEq, Eq)]
pub struct Verified {
    pub device: String,
    /// The nonce: the hub refuses it a second time.
    pub nonce: String,
}

pub fn make_token(device: &Identity, camera: &str, purpose: &str, now_ms: u64) -> String {
    let p = Payload { d: device.id(), t: now_ms, c: camera.into(), p: purpose.into(), n: b64u(&crate::random::<12>()) };
    let payload = b64u(&serde_json::to_vec(&p).expect("serializes"));
    let mut m = CONTEXT.to_vec();
    m.extend_from_slice(payload.as_bytes());
    format!("{payload}.{}", b64u(&device.sign(&m)))
}

/// Check a token for `camera` and `purpose`; `lookup` maps a device id to its
/// registered `sig_pub`. The caller must still refuse a nonce it has seen.
pub fn verify_token(token: &str, now_ms: u64, camera: &str, purpose: &str, lookup: impl Fn(&str) -> Option<Vec<u8>>) -> Result<Verified> {
    let (payload, sig) = token.split_once('.').ok_or(Error::Encoding("token"))?;
    let p: Payload = serde_json::from_slice(&from_b64u(payload)?).map_err(|_| Error::Encoding("token payload"))?;
    if p.t.abs_diff(now_ms) > MAX_SKEW_MS {
        return Err(Error::Rejected("token time out of range".into()));
    }
    if p.c != camera || p.p != purpose {
        return Err(Error::Rejected("token is for another camera or endpoint".into()));
    }
    if !(16..=32).contains(&p.n.len()) {
        return Err(Error::Rejected("token nonce".into()));
    }
    let key = lookup(&p.d).ok_or_else(|| Error::Rejected("unknown device".into()))?;
    let mut m = CONTEXT.to_vec();
    m.extend_from_slice(payload.as_bytes());
    verify(&key, &m, &from_b64u(sig)?)?;
    Ok(Verified { device: p.d, nonce: p.n })
}

#[derive(Serialize, Deserialize)]
struct CameraPayload {
    k: String,
    t: u64,
    n: String,
}

/// A camera's sign-in token (`Authorization: WhiteboxCamera <token>`).
pub fn make_camera_token(camera: &Identity, now_ms: u64) -> String {
    let p = CameraPayload { k: b64u(camera.sig_pub()), t: now_ms, n: b64u(&crate::random::<12>()) };
    let payload = b64u(&serde_json::to_vec(&p).expect("serializes"));
    let mut m = CAMERA_CONTEXT.to_vec();
    m.extend_from_slice(payload.as_bytes());
    format!("{payload}.{}", b64u(&camera.sign(&m)))
}

/// Check a camera token; gives the camera's id (`key_id` of its key). The
/// caller must still refuse a nonce it has seen.
pub fn verify_camera_token(token: &str, now_ms: u64) -> Result<Verified> {
    let (payload, sig) = token.split_once('.').ok_or(Error::Encoding("token"))?;
    let p: CameraPayload = serde_json::from_slice(&from_b64u(payload)?).map_err(|_| Error::Encoding("token payload"))?;
    if p.t.abs_diff(now_ms) > MAX_SKEW_MS {
        return Err(Error::Rejected("token time out of range".into()));
    }
    if !(16..=32).contains(&p.n.len()) {
        return Err(Error::Rejected("token nonce".into()));
    }
    let key = from_b64u(&p.k)?;
    let mut m = CAMERA_CONTEXT.to_vec();
    m.extend_from_slice(payload.as_bytes());
    verify(&key, &m, &from_b64u(sig)?)?;
    Ok(Verified { device: crate::key_id(&key), nonce: p.n })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_round_trip() {
        let d = Identity::generate();
        let t = make_token(&d, "pan", PURPOSE_WS, 1_000_000);
        let key = d.sig_pub().to_vec();
        let ok = verify_token(&t, 1_000_000 + 60_000, "pan", PURPOSE_WS, |id| (id == d.id()).then(|| key.clone())).unwrap();
        assert_eq!(ok.device, d.id());
        assert_ne!(ok.nonce, verify_token(&make_token(&d, "pan", PURPOSE_WS, 1_000_000), 1_000_000, "pan", PURPOSE_WS, |_| Some(key.clone())).unwrap().nonce);
        assert!(verify_token(&t, 1_000_000 + MAX_SKEW_MS + 1, "pan", PURPOSE_WS, |_| Some(key.clone())).is_err());
        assert!(verify_token(&t, 1_000_000, "other", PURPOSE_WS, |_| Some(key.clone())).is_err(), "another camera");
        assert!(verify_token(&t, 1_000_000, "pan", PURPOSE_ICE, |_| Some(key.clone())).is_err(), "another endpoint");
        assert!(verify_token(&t, 1_000_000, "pan", PURPOSE_WS, |_| None).is_err());
        let other = Identity::generate().sig_pub().to_vec();
        assert_eq!(verify_token(&t, 1_000_000, "pan", PURPOSE_WS, |_| Some(other.clone())), Err(Error::BadSignature));
    }

    #[test]
    fn camera_token_round_trip() {
        let cam = Identity::generate();
        let t = make_camera_token(&cam, 1_000_000);
        assert_eq!(verify_camera_token(&t, 1_000_000 + 60_000).unwrap().device, cam.id());
        assert!(verify_camera_token(&t, 1_000_000 + MAX_SKEW_MS + 1).is_err());
        // A device token is not a camera token, and the other way round.
        let dev = make_token(&cam, "pan", PURPOSE_WS, 1_000_000);
        assert!(verify_camera_token(&dev, 1_000_000).is_err());
        let key = cam.sig_pub().to_vec();
        assert!(verify_token(&t, 1_000_000, "pan", PURPOSE_WS, |_| Some(key.clone())).is_err());
        // Another key named in the payload: the signature no longer matches.
        let (payload, sig) = t.split_once('.').unwrap();
        let mut p: CameraPayload = serde_json::from_slice(&from_b64u(payload).unwrap()).unwrap();
        p.k = b64u(Identity::generate().sig_pub());
        let forged = format!("{}.{sig}", b64u(&serde_json::to_vec(&p).unwrap()));
        assert_eq!(verify_camera_token(&forged, 1_000_000).map(|v| v.device), Err(Error::BadSignature));
    }
}
