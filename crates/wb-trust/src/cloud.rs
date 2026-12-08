//! End-to-end encrypted Cloudflare R2 storage primitives:
//!
//! 1. [`CloudKeyring`]: stored at `<camera>/keyring.json` in R2. Holds the
//!    camera's epoch recording keys HPKE-wrapped individually to every paired
//!    device's `kem_pub` (using the exact same `sealed::seal` primitive as
//!    signaling), signed by the camera's `sig` key. Because it lives in R2,
//!    paired phones can decrypt cloud recordings even when the camera is
//!    offline or stolen. On device revocation, the camera rotates its
//!    recording key epoch and re-publishes the keyring without the revoked
//!    device, guaranteeing forward secrecy.
//! 2. [`CloudManifestEnvelope`]: per-hour-bucket segment & motion bookmark
//!    index sealed with AES-256-GCM under `HKDF-SHA256(epoch_key, info
//!    "whitebox.v2 cloud-manifest")` and signed by the camera's `sig` key so
//!    the Worker/R2 never learns motion labels or event counts and cannot
//!    forge or swap manifests.
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{b64u, from_b64u, key_id, sealed, verify, Error, Identity, Result};

const KEYRING_SIG_CONTEXT: &[u8] = b"whitebox.v2 cloud-keyring\0";
const MANIFEST_KEY_INFO: &[u8] = b"whitebox.v2 cloud-manifest";
const MANIFEST_AAD_PREFIX: &[u8] = b"whitebox.v2 cloud-manifest\0";
const MANIFEST_SIG_CONTEXT: &[u8] = b"whitebox.v2 cloud-manifest-sig\0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudKeyringEntry {
    pub device: String,
    pub enc: String,
    pub ct: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudKeyring {
    pub v: u8,
    pub camera: String,
    pub updated_ms: u64,
    pub current_epoch: u32,
    pub entries: Vec<CloudKeyringEntry>,
    pub sig: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochKeyEntry {
    pub epoch: u32,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DeviceKeyringPayload {
    camera: String,
    device: String,
    epochs: Vec<EpochKeyEntry>,
}

fn keyring_signing_bytes(camera: &str, updated_ms: u64, current_epoch: u32, entries: &[CloudKeyringEntry]) -> Vec<u8> {
    let mut sorted: Vec<&CloudKeyringEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.device.cmp(&b.device));
    let mut h = Sha256::new();
    for e in sorted {
        h.update(e.device.as_bytes());
        h.update(b"\0");
        h.update(e.enc.as_bytes());
        h.update(b"\0");
        h.update(e.ct.as_bytes());
        h.update(b"\n");
    }
    let digest = h.finalize();
    let mut m = Vec::with_capacity(KEYRING_SIG_CONTEXT.len() + camera.len() + 64);
    m.extend_from_slice(KEYRING_SIG_CONTEXT);
    m.extend_from_slice(camera.as_bytes());
    m.push(0);
    m.extend_from_slice(updated_ms.to_string().as_bytes());
    m.push(0);
    m.extend_from_slice(current_epoch.to_string().as_bytes());
    m.push(0);
    m.extend_from_slice(&digest);
    m
}

/// Build and sign a [`CloudKeyring`] wrapping `epochs` for each `(device_id, kem_pub)` pair.
pub fn seal_keyring(
    camera: &Identity,
    recipients: &[(String, Vec<u8>)],
    epochs: &[(u32, [u8; 32])],
    current_epoch: u32,
    updated_ms: u64,
) -> Result<CloudKeyring> {
    let cam_id = camera.id();
    let epoch_entries: Vec<EpochKeyEntry> = epochs.iter().map(|(e, k)| EpochKeyEntry { epoch: *e, key: b64u(k) }).collect();
    let mut entries = Vec::with_capacity(recipients.len());
    for (dev_id, kem_pub) in recipients {
        let payload = DeviceKeyringPayload { camera: cam_id.clone(), device: dev_id.clone(), epochs: epoch_entries.clone() };
        let body = serde_json::to_vec(&payload).expect("payload serializes");
        let (enc, ct) = sealed::seal(kem_pub, camera, &body)?;
        entries.push(CloudKeyringEntry { device: dev_id.clone(), enc: b64u(&enc), ct: b64u(&ct) });
    }
    entries.sort_by(|a, b| a.device.cmp(&b.device));
    let sig_bytes = keyring_signing_bytes(&cam_id, updated_ms, current_epoch, &entries);
    let sig = b64u(&camera.sign(&sig_bytes));
    Ok(CloudKeyring { v: 1, camera: cam_id, updated_ms, current_epoch, entries, sig })
}

/// Verify `keyring`'s camera signature and unwrap the caller's HPKE entry.
pub fn open_keyring(keyring: &CloudKeyring, own: &Identity, camera_sig_pub: &[u8]) -> Result<Vec<(u32, [u8; 32])>> {
    if keyring.v != 1 {
        return Err(Error::Rejected(format!("unsupported cloud keyring version {}", keyring.v)));
    }
    let expected_cam = key_id(camera_sig_pub);
    if keyring.camera != expected_cam {
        return Err(Error::Rejected("keyring is for another camera".into()));
    }
    let sig_bytes = keyring_signing_bytes(&keyring.camera, keyring.updated_ms, keyring.current_epoch, &keyring.entries);
    verify(camera_sig_pub, &sig_bytes, &from_b64u(&keyring.sig)?)?;

    let my_id = own.id();
    let entry = keyring
        .entries
        .iter()
        .find(|e| e.device == my_id)
        .ok_or_else(|| Error::Denied("this device is not in the cloud keyring".into()))?;
    let opened = sealed::open(own, &from_b64u(&entry.enc)?, &from_b64u(&entry.ct)?)?;
    opened.verify(camera_sig_pub)?;
    let payload: DeviceKeyringPayload = serde_json::from_slice(&opened.body).map_err(|_| Error::Encoding("keyring payload"))?;
    if payload.camera != expected_cam || payload.device != my_id {
        return Err(Error::Rejected("keyring entry identity mismatch".into()));
    }
    let mut out = Vec::with_capacity(payload.epochs.len());
    for e in payload.epochs {
        let raw = from_b64u(&e.key)?;
        let arr: [u8; 32] = raw.try_into().map_err(|_| Error::Encoding("epoch key length"))?;
        out.push((e.epoch, arr));
    }
    Ok(out)
}

/// One recorded segment listed inside an encrypted hourly cloud manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSegmentMeta {
    pub start_ms: u64,
    pub end_ms: u64,
    pub bytes: u64,
    #[serde(default)]
    pub idx_bytes: u64,
    #[serde(default)]
    pub thm_bytes: u64,
    pub epoch: u32,
    pub class: String,
    pub seg_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idx_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thm_key: Option<String>,
    /// Inline keyframe seek table `[(pts_us, file_offset), ...]` (avoids a separate `.wbidx` R2 object).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kf: Vec<[u64; 2]>,
}

/// One motion bookmark stored inside an encrypted hourly cloud manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudMotionMeta {
    pub start_ms: u64,
    pub end_ms: u64,
    pub peak: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

/// Plaintext body of one hourly cloud manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudManifest {
    pub bucket: u64,
    pub updated_ms: u64,
    pub segments: Vec<CloudSegmentMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub motion: Vec<CloudMotionMeta>,
}

/// Sealed + camera-signed hourly manifest stored in R2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudManifestEnvelope {
    pub v: u8,
    pub camera: String,
    pub bucket: u64,
    pub epoch: u32,
    pub updated_ms: u64,
    pub blob: String,
    pub sig: String,
}

fn manifest_cipher(epoch_key: &[u8; 32]) -> Aes256Gcm {
    let mut k = [0u8; 32];
    Hkdf::<Sha256>::new(None, epoch_key)
        .expand(MANIFEST_KEY_INFO, &mut k)
        .expect("32 bytes");
    Aes256Gcm::new(&k.into())
}

fn manifest_aad(camera: &str, bucket: u64, epoch: u32) -> Vec<u8> {
    let mut a = Vec::with_capacity(MANIFEST_AAD_PREFIX.len() + camera.len() + 32);
    a.extend_from_slice(MANIFEST_AAD_PREFIX);
    a.extend_from_slice(camera.as_bytes());
    a.push(0);
    a.extend_from_slice(bucket.to_string().as_bytes());
    a.push(0);
    a.extend_from_slice(epoch.to_string().as_bytes());
    a
}

fn manifest_sig_bytes(camera: &str, bucket: u64, epoch: u32, updated_ms: u64, blob: &str) -> Vec<u8> {
    let mut m = Vec::with_capacity(MANIFEST_SIG_CONTEXT.len() + camera.len() + blob.len() + 64);
    m.extend_from_slice(MANIFEST_SIG_CONTEXT);
    m.extend_from_slice(camera.as_bytes());
    m.push(0);
    m.extend_from_slice(bucket.to_string().as_bytes());
    m.push(0);
    m.extend_from_slice(epoch.to_string().as_bytes());
    m.push(0);
    m.extend_from_slice(updated_ms.to_string().as_bytes());
    m.push(0);
    m.extend_from_slice(blob.as_bytes());
    m
}

pub fn seal_manifest(
    camera: &Identity,
    epoch: u32,
    epoch_key: &[u8; 32],
    manifest: &CloudManifest,
) -> Result<CloudManifestEnvelope> {
    seal_manifest_with(camera, epoch, epoch_key, manifest, crate::random::<12>())
}

/// Deterministic sealing with an explicit 12-byte nonce (for cross-language test vectors).
pub fn seal_manifest_with(
    camera: &Identity,
    epoch: u32,
    epoch_key: &[u8; 32],
    manifest: &CloudManifest,
    nonce: [u8; 12],
) -> Result<CloudManifestEnvelope> {
    let cam_id = camera.id();
    let pt = serde_json::to_vec(manifest).expect("manifest serializes");
    let aad = manifest_aad(&cam_id, manifest.bucket, epoch);
    let ct = manifest_cipher(epoch_key)
        .encrypt(&Nonce::from(nonce), Payload { msg: &pt, aad: &aad })
        .map_err(|_| Error::Open)?;
    let mut raw = Vec::with_capacity(12 + ct.len());
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&ct);
    let blob = b64u(&raw);
    let sig_bytes = manifest_sig_bytes(&cam_id, manifest.bucket, epoch, manifest.updated_ms, &blob);
    let sig = b64u(&camera.sign(&sig_bytes));
    Ok(CloudManifestEnvelope {
        v: 1,
        camera: cam_id,
        bucket: manifest.bucket,
        epoch,
        updated_ms: manifest.updated_ms,
        blob,
        sig,
    })
}

pub fn open_manifest(
    env: &CloudManifestEnvelope,
    camera_sig_pub: &[u8],
    epoch_key: &[u8; 32],
) -> Result<CloudManifest> {
    if env.v != 1 {
        return Err(Error::Rejected(format!("unsupported cloud manifest version {}", env.v)));
    }
    let expected_cam = key_id(camera_sig_pub);
    if env.camera != expected_cam {
        return Err(Error::Rejected("manifest is for another camera".into()));
    }
    let sig_bytes = manifest_sig_bytes(&env.camera, env.bucket, env.epoch, env.updated_ms, &env.blob);
    verify(camera_sig_pub, &sig_bytes, &from_b64u(&env.sig)?)?;

    let raw = from_b64u(&env.blob)?;
    if raw.len() <= 12 + 16 {
        return Err(Error::Open);
    }
    let aad = manifest_aad(&env.camera, env.bucket, env.epoch);
    let nonce_arr: [u8; 12] = raw[..12].try_into().map_err(|_| Error::Open)?;
    let pt = manifest_cipher(epoch_key)
        .decrypt(&Nonce::from(nonce_arr), Payload { msg: &raw[12..], aad: &aad })
        .map_err(|_| Error::Open)?;
    let manifest: CloudManifest = serde_json::from_slice(&pt).map_err(|_| Error::Encoding("cloud manifest"))?;
    if manifest.bucket != env.bucket {
        return Err(Error::Rejected("manifest bucket mismatch".into()));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_round_trip_and_revocation() {
        let cam = Identity::generate();
        let owner = Identity::generate();
        let member = Identity::generate();
        let k0 = [0x11u8; 32];
        let k1 = [0x22u8; 32];

        let kr = seal_keyring(
            &cam,
            &[
                (owner.id(), owner.kem_pub().to_vec()),
                (member.id(), member.kem_pub().to_vec()),
            ],
            &[(0, k0)],
            0,
            1_764_547_200_000,
        )
        .unwrap();

        assert_eq!(open_keyring(&kr, &owner, cam.sig_pub()).unwrap(), vec![(0, k0)]);
        assert_eq!(open_keyring(&kr, &member, cam.sig_pub()).unwrap(), vec![(0, k0)]);

        // Revoke member and rotate to epoch 1: only owner gets epoch 1.
        let kr2 = seal_keyring(
            &cam,
            &[(owner.id(), owner.kem_pub().to_vec())],
            &[(0, k0), (1, k1)],
            1,
            1_764_547_300_000,
        )
        .unwrap();
        assert_eq!(open_keyring(&kr2, &owner, cam.sig_pub()).unwrap(), vec![(0, k0), (1, k1)]);
        assert!(matches!(open_keyring(&kr2, &member, cam.sig_pub()), Err(Error::Denied(_))));

        // Tampering with current_epoch fails signature check.
        let mut bad = kr2.clone();
        bad.current_epoch = 99;
        assert_eq!(open_keyring(&bad, &owner, cam.sig_pub()), Err(Error::BadSignature));
    }

    #[test]
    fn manifest_round_trip_and_binding() {
        let cam = Identity::generate();
        let key = [0x55u8; 32];
        let manifest = CloudManifest {
            bucket: 490_152,
            updated_ms: 1_764_547_260_000,
            segments: vec![CloudSegmentMeta {
                start_ms: 1_764_547_200_000,
                end_ms: 1_764_547_260_000,
                bytes: 15_000_000,
                idx_bytes: 512,
                thm_bytes: 180_000,
                epoch: 1,
                class: "person".into(),
                seg_key: "segs/490152/1764547200000-1764547260000.wbrec".into(),
                idx_key: Some("segs/490152/1764547200000.wbidx".into()),
                thm_key: Some("segs/490152/1764547200000.wbthm".into()),
                kf: vec![[0, 36], [2_000_000, 410_000]],
            }],
            motion: vec![CloudMotionMeta {
                start_ms: 1_764_547_210_000,
                end_ms: 1_764_547_225_000,
                peak: 310,
                labels: vec!["person".into()],
            }],
        };
        let env = seal_manifest(&cam, 1, &key, &manifest).unwrap();
        assert_eq!(open_manifest(&env, cam.sig_pub(), &key).unwrap(), manifest);
        assert_eq!(open_manifest(&env, cam.sig_pub(), &[0x66; 32]), Err(Error::Open));
        let mut swapped = env.clone();
        swapped.bucket += 1;
        assert_eq!(open_manifest(&swapped, cam.sig_pub(), &key), Err(Error::BadSignature));
    }
}
