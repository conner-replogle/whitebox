//! Signed GitHub Release manifests for OTA firmware updates.
//!
//! Releases are signed offline with a P-256 ECDSA key (the public key lives in
//! `firmware/ota-signing.pub` and is baked into `whiteboxd`). The signature
//! covers `RELEASE_DOMAIN ‖ raw manifest JSON bytes`, so even a compromised
//! GitHub account or TLS MITM cannot make a camera flash unsigned firmware.
use std::io::Read;
use std::path::Path;

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::keys::{point, verify, write_private, PUB_LEN, SIG_LEN};
use crate::{b64u, from_b64u, Error, Result};

pub const RELEASE_DOMAIN: &[u8] = b"whitebox.v2 release\0";
pub const PAN3_CAMERA: &str = "wyze_campan3_t31x_gc2053_atbm6031";
pub const MANIFEST_ASSET: &str = "whitebox-pan3-manifest.json";
pub const SIGNATURE_ASSET: &str = "whitebox-pan3-manifest.sig";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    /// Asset filename attached to the GitHub Release (no path separators).
    pub asset: String,
    pub size: u64,
    /// Lowercase hex SHA-256 of the asset bytes.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    pub camera: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub rootfs_partition_kb: u32,
    pub full: ReleaseAsset,
    pub kernel: ReleaseAsset,
    pub rootfs: ReleaseAsset,
}

/// Offline ECDSA P-256 signing key for firmware releases.
pub struct OtaSigningKey {
    sig: SigningKey,
    pub_key: [u8; PUB_LEN],
}

impl OtaSigningKey {
    pub fn generate() -> Self {
        loop {
            let s = crate::random::<32>();
            if let Ok(k) = Self::from_secret(&s) {
                return k;
            }
        }
    }

    pub fn from_secret(secret: &[u8]) -> Result<Self> {
        let sig = SigningKey::from_slice(secret).map_err(|_| Error::Encoding("ota signing key"))?;
        let pub_key = point(&sig.verifying_key().to_sec1_bytes())?;
        Ok(Self { sig, pub_key })
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        let raw = from_b64u(text.trim())?;
        Self::from_secret(&raw)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut line = b64u(&self.sig.to_bytes());
        line.push('\n');
        write_private(path, line.as_bytes())
    }

    pub fn pub_key_b64u(&self) -> String {
        b64u(&self.pub_key)
    }

    /// Sign raw manifest JSON bytes. Returns 64-byte raw `r‖s` as b64u.
    pub fn sign_manifest(&self, manifest_bytes: &[u8]) -> String {
        let mut msg = Vec::with_capacity(RELEASE_DOMAIN.len() + manifest_bytes.len());
        msg.extend_from_slice(RELEASE_DOMAIN);
        msg.extend_from_slice(manifest_bytes);
        let sig: Signature = self.sig.sign(&msg);
        let mut out = [0u8; SIG_LEN];
        out.copy_from_slice(&sig.to_bytes());
        b64u(&out)
    }
}

/// Verify a release manifest's P-256 signature and structural invariants.
pub fn verify_manifest(
    pub_key_b64u: &str,
    manifest_bytes: &[u8],
    sig_b64u: &str,
    expected_camera: &str,
) -> Result<ReleaseManifest> {
    let pub_key = point(&from_b64u(pub_key_b64u.trim())?)?;
    let sig = from_b64u(sig_b64u.trim())?;
    if sig.len() != SIG_LEN {
        return Err(Error::Encoding("ota signature length"));
    }
    let mut msg = Vec::with_capacity(RELEASE_DOMAIN.len() + manifest_bytes.len());
    msg.extend_from_slice(RELEASE_DOMAIN);
    msg.extend_from_slice(manifest_bytes);
    verify(&pub_key, &msg, &sig)?;

    let manifest: ReleaseManifest =
        serde_json::from_slice(manifest_bytes).map_err(|e| Error::Rejected(format!("bad manifest json: {e}")))?;
    if manifest.camera != expected_camera {
        return Err(Error::Rejected(format!(
            "release is for {}, not {expected_camera}",
            manifest.camera
        )));
    }
    if !is_valid_tag(&manifest.version) {
        return Err(Error::Rejected(format!("invalid release version: {:?}", manifest.version)));
    }
    if manifest.full.size != 16 << 20 {
        return Err(Error::Rejected(format!("full image size {} != 16 MiB", manifest.full.size)));
    }
    check_asset(&manifest.full)?;
    check_asset(&manifest.kernel)?;
    check_asset(&manifest.rootfs)?;
    Ok(manifest)
}

/// Safe GitHub release tag (no path traversal or query/fragment injection).
pub fn is_valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && !tag.starts_with('.')
        && !tag.starts_with('-')
        && !tag.contains("..")
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn check_asset(a: &ReleaseAsset) -> Result<()> {
    if a.size == 0 {
        return Err(Error::Rejected(format!("empty asset {}", a.asset)));
    }
    if !is_valid_tag(&a.asset) {
        return Err(Error::Rejected(format!("invalid asset name {:?}", a.asset)));
    }
    if a.sha256.len() != 64 || !a.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(Error::Rejected(format!("invalid sha256 for {}", a.asset)));
    }
    Ok(())
}

/// Lowercase hex SHA-256 of bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Lowercase hex SHA-256 of a file (streamed in 64 KiB chunks).
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

/// Lowercase hex SHA-256 of the first `len` bytes of a file/device.
pub fn sha256_prefix(path: &Path, len: u64) -> Result<String> {
    let mut f = std::fs::File::open(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
    let mut h = Sha256::new();
    let mut left = len;
    let mut buf = [0u8; 32 * 1024];
    while left > 0 {
        let take = (left as usize).min(buf.len());
        let n = f.read(&mut buf[..take]).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
        if n == 0 {
            return Err(Error::Io(format!("{}: unexpected EOF", path.display())));
        }
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(hex(&h.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest() -> ReleaseManifest {
        ReleaseManifest {
            version: "v0.2.0".into(),
            camera: PAN3_CAMERA.into(),
            published_at: Some("2026-12-04T23:30:00Z".into()),
            notes: Some("Fix tilt direction and add OTA updates".into()),
            rootfs_partition_kb: 10240,
            full: ReleaseAsset {
                asset: "whitebox-pan3-v0.2.0.bin".into(),
                size: 16 << 20,
                sha256: "a".repeat(64),
            },
            kernel: ReleaseAsset {
                asset: "whitebox-pan3-v0.2.0-kernel.uimage".into(),
                size: 1_353_724,
                sha256: "b".repeat(64),
            },
            rootfs: ReleaseAsset {
                asset: "whitebox-pan3-v0.2.0-rootfs.squashfs".into(),
                size: 7_270_400,
                sha256: "c".repeat(64),
            },
        }
    }

    #[test]
    fn sign_and_verify_manifest() {
        let key = OtaSigningKey::generate();
        let bytes = serde_json::to_vec_pretty(&sample_manifest()).unwrap();
        let sig = key.sign_manifest(&bytes);
        let parsed = verify_manifest(&key.pub_key_b64u(), &bytes, &sig, PAN3_CAMERA).unwrap();
        assert_eq!(parsed.version, "v0.2.0");
    }

    #[test]
    fn rejects_tampered_manifest_and_wrong_key() {
        let key = OtaSigningKey::generate();
        let other = OtaSigningKey::generate();
        let mut bytes = serde_json::to_vec(&sample_manifest()).unwrap();
        let sig = key.sign_manifest(&bytes);
        assert!(matches!(
            verify_manifest(&other.pub_key_b64u(), &bytes, &sig, PAN3_CAMERA),
            Err(Error::BadSignature)
        ));
        bytes[10] ^= 1;
        assert!(matches!(
            verify_manifest(&key.pub_key_b64u(), &bytes, &sig, PAN3_CAMERA),
            Err(Error::BadSignature)
        ));
    }

    #[test]
    fn rejects_wrong_camera_or_path_traversal() {
        let key = OtaSigningKey::generate();
        let mut m = sample_manifest();
        m.camera = "other_camera".into();
        let bytes = serde_json::to_vec(&m).unwrap();
        let sig = key.sign_manifest(&bytes);
        assert!(matches!(
            verify_manifest(&key.pub_key_b64u(), &bytes, &sig, PAN3_CAMERA),
            Err(Error::Rejected(_))
        ));

        let mut m2 = sample_manifest();
        m2.rootfs.asset = "../evil.bin".into();
        let bytes2 = serde_json::to_vec(&m2).unwrap();
        let sig2 = key.sign_manifest(&bytes2);
        assert!(matches!(
            verify_manifest(&key.pub_key_b64u(), &bytes2, &sig2, PAN3_CAMERA),
            Err(Error::Rejected(_))
        ));
    }
}
