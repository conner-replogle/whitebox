//! Push alerts (docs/security.md, "Push alerts"): the camera seals a
//! [`PushNote`] with the 32-byte key the phone gave it (sealed) for this
//! camera, and the hub hands the ciphertext to Apple. Only the phone's
//! notification extension, which keeps that key, can read the alert.
//!
//! `payload = b64u(nonce[12] ‖ AES-256-GCM(key, PushNote JSON,
//! aad = "whitebox.v2 push" ‖ 0x00 ‖ camera key id))`. Binding the camera's id
//! means one camera's note can't be passed off as another's.
//!
//! The other direction: a phone tells the camera whether it is home with
//! `blob = b64u(nonce[12] ‖ AES-256-GCM(HKDF-SHA256(key, info "whitebox.v2
//! presence"), PresenceNote JSON, aad = "whitebox.v2 presence" ‖ 0x00 ‖ device
//! key id))`, relayed by the hub. Its own key (derived) keeps the directions
//! apart; the device id in the AAD stops one phone's report from passing as
//! another's.
//!
//! An alert's picture is too big for a push (4 KB), so the relay keeps it for
//! a few minutes: `blob = nonce[12] ‖ AES-256-GCM(K, len u32 LE ‖ JPEG ‖ zeros
//! to 40 KiB, aad = "whitebox.v2 alert-image" ‖ 0x00 ‖ camera key id ‖ 0x00 ‖
//! image id ‖ 0x00 ‖ at_ms (decimal))`, with K and the image id fresh for each
//! alert. K travels only inside the sealed notes of the phones alerted
//! ([`AlertImageRef`]), so the relay and any other phone can't open it, and
//! the AAD ties the picture to that one alert. Every blob is the same size.
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit};
use hkdf::Hkdf;
use sha2::Sha256;
use wb_proto::{AlertImageRef, PresenceNote, PushNote};

use crate::{b64u, from_b64u, Error, Result};

pub const KEY_LEN: usize = 32;

fn aad(camera: &str) -> Vec<u8> {
    [b"whitebox.v2 push\0".as_slice(), camera.as_bytes()].concat()
}

fn cipher(key: &str) -> Result<Aes256Gcm> {
    let k = from_b64u(key)?;
    if k.len() != KEY_LEN {
        return Err(Error::Encoding("push key"));
    }
    Aes256Gcm::new_from_slice(&k).map_err(|_| Error::Encoding("push key"))
}

/// Whether `key` is a usable push key (b64u, 32 bytes).
pub fn valid_key(key: &str) -> bool {
    cipher(key).is_ok()
}

/// Seal `note` for the phone that gave us `key`.
pub fn seal_note(key: &str, note: &PushNote) -> Result<String> {
    seal_note_with(key, note, crate::random())
}

/// As [`seal_note`] with a given nonce (test vectors only).
#[doc(hidden)]
pub fn seal_note_with(key: &str, note: &PushNote, nonce: [u8; 12]) -> Result<String> {
    let body = serde_json::to_vec(note).expect("serializes");
    let ct = cipher(key)?
        .encrypt(&nonce.into(), Payload { msg: &body, aad: &aad(&note.camera) })
        .map_err(|_| Error::Encoding("push note"))?;
    Ok(b64u(&[&nonce[..], &ct].concat()))
}

/// The phone's side (and tests): open a note that claims to be from `camera`.
pub fn open_note(key: &str, camera: &str, payload: &str) -> Result<PushNote> {
    let b = from_b64u(payload)?;
    if b.len() < 12 + 16 {
        return Err(Error::Open);
    }
    let nonce: [u8; 12] = b[..12].try_into().expect("12 bytes");
    let pt = cipher(key)?.decrypt(&nonce.into(), Payload { msg: &b[12..], aad: &aad(camera) }).map_err(|_| Error::Open)?;
    let note: PushNote = serde_json::from_slice(&pt).map_err(|_| Error::Open)?;
    if note.camera != camera {
        return Err(Error::Rejected("push note names another camera".into()));
    }
    Ok(note)
}

fn presence_cipher(key: &str) -> Result<Aes256Gcm> {
    let k = from_b64u(key)?;
    if k.len() != KEY_LEN {
        return Err(Error::Encoding("push key"));
    }
    let mut out = [0u8; 32];
    Hkdf::<Sha256>::new(None, &k).expand(b"whitebox.v2 presence", &mut out).expect("32 bytes is a valid HKDF length");
    Aes256Gcm::new_from_slice(&out).map_err(|_| Error::Encoding("presence key"))
}

fn presence_aad(device: &str) -> Vec<u8> {
    [b"whitebox.v2 presence\0".as_slice(), device.as_bytes()].concat()
}

/// Open a presence report from `device`, whose push key for us is `key`.
pub fn open_presence(key: &str, device: &str, blob: &str) -> Result<PresenceNote> {
    let b = from_b64u(blob)?;
    if b.len() < 12 + 16 || b.len() > 512 {
        return Err(Error::Open);
    }
    let nonce: [u8; 12] = b[..12].try_into().expect("12 bytes");
    let pt = presence_cipher(key)?.decrypt(&nonce.into(), Payload { msg: &b[12..], aad: &presence_aad(device) }).map_err(|_| Error::Open)?;
    serde_json::from_slice(&pt).map_err(|_| Error::Open)
}

/// The phone's side (tests and vectors).
#[doc(hidden)]
pub fn seal_presence_with(key: &str, device: &str, note: &PresenceNote, nonce: [u8; 12]) -> Result<String> {
    let body = serde_json::to_vec(note).expect("serializes");
    let ct = presence_cipher(key)?
        .encrypt(&nonce.into(), Payload { msg: &body, aad: &presence_aad(device) })
        .map_err(|_| Error::Encoding("presence"))?;
    Ok(b64u(&[&nonce[..], &ct].concat()))
}

/// Every alert picture is padded to this (plaintext bytes, length included).
pub const ALERT_IMAGE_PAD: usize = 40 * 1024;
/// Size of every sealed alert picture.
pub const ALERT_IMAGE_BLOB: usize = 12 + ALERT_IMAGE_PAD + 16;

fn image_aad(camera: &str, id: &str, at_ms: u64) -> Vec<u8> {
    format!("whitebox.v2 alert-image\0{camera}\0{id}\0{at_ms}").into_bytes()
}

/// Seal an alert's picture (a JPEG) for the alert at `at_ms` from `camera`.
/// Returns what the notes carry and the blob for the relay.
pub fn seal_alert_image(camera: &str, at_ms: u64, jpeg: &[u8]) -> Result<(AlertImageRef, Vec<u8>)> {
    seal_alert_image_with(camera, at_ms, jpeg, crate::random(), crate::random(), crate::random())
}

/// As [`seal_alert_image`] with given randomness (test vectors only).
#[doc(hidden)]
pub fn seal_alert_image_with(camera: &str, at_ms: u64, jpeg: &[u8], id: [u8; 16], key: [u8; 32], nonce: [u8; 12]) -> Result<(AlertImageRef, Vec<u8>)> {
    if 4 + jpeg.len() > ALERT_IMAGE_PAD {
        return Err(Error::Encoding("alert image too large"));
    }
    let mut body = Vec::with_capacity(ALERT_IMAGE_PAD);
    body.extend_from_slice(&(jpeg.len() as u32).to_le_bytes());
    body.extend_from_slice(jpeg);
    body.resize(ALERT_IMAGE_PAD, 0);
    let r = AlertImageRef { id: b64u(&id), key: b64u(&key) };
    let ct = Aes256Gcm::new_from_slice(&key)
        .expect("32 bytes")
        .encrypt(&nonce.into(), Payload { msg: &body, aad: &image_aad(camera, &r.id, at_ms) })
        .map_err(|_| Error::Encoding("alert image"))?;
    Ok((r, [&nonce[..], &ct].concat()))
}

/// The phone's side (and tests): the JPEG in `blob`, if it is the picture of
/// the alert at `at_ms` from `camera` that `r` came in.
pub fn open_alert_image(r: &AlertImageRef, camera: &str, at_ms: u64, blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() != ALERT_IMAGE_BLOB {
        return Err(Error::Open);
    }
    let nonce: [u8; 12] = blob[..12].try_into().expect("12 bytes");
    let pt = cipher(&r.key)?
        .decrypt(&nonce.into(), Payload { msg: &blob[12..], aad: &image_aad(camera, &r.id, at_ms) })
        .map_err(|_| Error::Open)?;
    let len = u32::from_le_bytes(pt[..4].try_into().expect("4 bytes")) as usize;
    pt.get(4..4 + len).map(<[u8]>::to_vec).ok_or(Error::Open)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wb_proto::PushKind;

    #[test]
    fn presence_round_trip_and_binding() {
        let key = b64u(&[7; 32]);
        let note = PresenceNote { home: true, ts: 5 };
        let blob = seal_presence_with(&key, "phone-a", &note, [3; 12]).unwrap();
        assert_eq!(open_presence(&key, "phone-a", &blob).unwrap(), note);
        assert_eq!(open_presence(&key, "phone-b", &blob), Err(Error::Open));
        // A push note's key doesn't open it directly (derived key): the
        // directions can't be mixed up.
        assert!(open_note(&key, "phone-a", &blob).is_err());
    }

    #[test]
    fn round_trip_and_binding() {
        let key = b64u(&[7; 32]);
        let note = PushNote { camera: "cam-a".into(), name: "Porch".into(), kind: PushKind::Motion, at_ms: 42, img: None, labels: Vec::new() };
        let p = seal_note(&key, &note).unwrap();
        assert_eq!(open_note(&key, "cam-a", &p).unwrap(), note);
        // Another camera's id, another key, a flipped bit: refused.
        assert_eq!(open_note(&key, "cam-b", &p), Err(Error::Open));
        assert_eq!(open_note(&b64u(&[8; 32]), "cam-a", &p), Err(Error::Open));
        let mut raw = from_b64u(&p).unwrap();
        raw[20] ^= 1;
        assert_eq!(open_note(&key, "cam-a", &b64u(&raw)), Err(Error::Open));
        assert!(!valid_key(&b64u(&[1; 16])) && !valid_key("not b64!") && valid_key(&key));
    }

    #[test]
    fn alert_images_are_padded_and_bound_to_their_alert() {
        let (r, blob) = seal_alert_image("cam-a", 42, b"small jpeg").unwrap();
        let (_, big) = seal_alert_image("cam-a", 42, &[7; 30_000]).unwrap();
        assert_eq!(blob.len(), ALERT_IMAGE_BLOB);
        assert_eq!(big.len(), blob.len(), "sizes don't tell pictures apart");
        assert_eq!(open_alert_image(&r, "cam-a", 42, &blob).unwrap(), b"small jpeg");
        // Another alert's time or camera, another key, a flipped bit: refused.
        assert_eq!(open_alert_image(&r, "cam-a", 43, &blob), Err(Error::Open));
        assert_eq!(open_alert_image(&r, "cam-b", 42, &blob), Err(Error::Open));
        let other = AlertImageRef { key: b64u(&[1; 32]), ..r.clone() };
        assert_eq!(open_alert_image(&other, "cam-a", 42, &blob), Err(Error::Open));
        let mut bad = blob.clone();
        bad[100] ^= 1;
        assert_eq!(open_alert_image(&r, "cam-a", 42, &bad), Err(Error::Open));
        // Another blob under this alert's id: refused.
        assert_eq!(open_alert_image(&r, "cam-a", 42, &big), Err(Error::Open));
        assert!(seal_alert_image("cam-a", 1, &[0; ALERT_IMAGE_PAD]).is_err());
    }
}
