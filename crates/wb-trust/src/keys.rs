//! P-256 identities: an ECDSA signing key and an HPKE (DHKEM P-256) key.
use std::io::Write;
use std::path::Path;

use hpke::{Deserializable, Kem as _, Serializable};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::{b64u, from_b64u, key_id, Error, Result};

pub(crate) type Kem = hpke::kem::DhP256HkdfSha256;
pub(crate) type KemPrivate = <Kem as hpke::Kem>::PrivateKey;
pub(crate) type KemPublic = <Kem as hpke::Kem>::PublicKey;

/// X9.63 uncompressed P-256 point.
pub const PUB_LEN: usize = 65;
/// ECDSA `r‖s`.
pub const SIG_LEN: usize = 64;

pub struct Identity {
    sig: SigningKey,
    kem: KemPrivate,
    sig_pub: [u8; PUB_LEN],
    kem_pub: [u8; PUB_LEN],
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").field("id", &self.id()).finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    sig: String,
    kem: String,
}

impl Identity {
    pub fn generate() -> Self {
        loop {
            let (s, k) = (crate::random::<32>(), crate::random::<32>());
            if let Ok(id) = Self::from_secrets(&s, &k) {
                return id;
            }
        }
    }

    /// From raw 32-byte private scalars.
    pub fn from_secrets(sig: &[u8], kem: &[u8]) -> Result<Self> {
        let sig = SigningKey::from_slice(sig).map_err(|_| Error::Encoding("signing key"))?;
        let kem = KemPrivate::from_bytes(kem).map_err(|_| Error::Encoding("kem key"))?;
        let sig_pub = point(&sig.verifying_key().to_sec1_bytes())?;
        let kem_pub = point(&Kem::sk_to_pk(&kem).to_bytes())?;
        Ok(Self { sig, kem, sig_pub, kem_pub })
    }

    /// The raw private scalars `(sig, kem)` (for storage and test vectors).
    pub fn secrets(&self) -> ([u8; 32], [u8; 32]) {
        let mut s = [0u8; 32];
        s.copy_from_slice(&self.sig.to_bytes());
        let mut k = [0u8; 32];
        k.copy_from_slice(&self.kem.to_bytes());
        (s, k)
    }

    pub fn sig_pub(&self) -> &[u8; PUB_LEN] {
        &self.sig_pub
    }

    pub fn kem_pub(&self) -> &[u8; PUB_LEN] {
        &self.kem_pub
    }

    /// Key id of the signing key.
    pub fn id(&self) -> String {
        key_id(&self.sig_pub)
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; SIG_LEN] {
        let s: Signature = self.sig.sign(msg);
        let mut out = [0u8; SIG_LEN];
        out.copy_from_slice(&s.to_bytes());
        out
    }

    pub(crate) fn kem_private(&self) -> &KemPrivate {
        &self.kem
    }

    /// Load `path` (`{"sig","kem"}` b64u scalars), or create it (mode 600) with
    /// a new identity. Returns the identity and whether it was created.
    pub fn load_or_create(path: &Path) -> Result<(Self, bool)> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let s: Stored = serde_json::from_str(&text).map_err(|e| Error::Io(format!("{}: {e}", path.display())))?;
                Ok((Self::from_secrets(&from_b64u(&s.sig)?, &from_b64u(&s.kem)?)?, false))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = Self::generate();
                let (s, k) = id.secrets();
                let text = serde_json::to_string(&Stored { sig: b64u(&s), kem: b64u(&k) }).expect("serializes");
                write_private(path, text.as_bytes())?;
                Ok((id, true))
            }
            Err(e) => Err(Error::Io(format!("{}: {e}", path.display()))),
        }
    }
}

/// Verify an ECDSA P-256 / SHA-256 `r‖s` signature. High-S is accepted
/// (CryptoKit does not normalise).
pub fn verify(sig_pub: &[u8], msg: &[u8], sig: &[u8]) -> Result<()> {
    let key = VerifyingKey::from_sec1_bytes(sig_pub).map_err(|_| Error::Encoding("public key"))?;
    let sig = Signature::from_slice(sig).map_err(|_| Error::Encoding("signature"))?;
    key.verify(msg, &sig).map_err(|_| Error::BadSignature)
}

/// A P-256 public key, checked to be on the curve and uncompressed.
pub(crate) fn point(bytes: &[u8]) -> Result<[u8; PUB_LEN]> {
    if bytes.len() != PUB_LEN || bytes[0] != 4 {
        return Err(Error::Encoding("public key must be an uncompressed P-256 point"));
    }
    VerifyingKey::from_sec1_bytes(bytes).map_err(|_| Error::Encoding("public key not on P-256"))?;
    let mut out = [0u8; PUB_LEN];
    out.copy_from_slice(bytes);
    Ok(out)
}

pub(crate) fn kem_public(bytes: &[u8]) -> Result<KemPublic> {
    KemPublic::from_bytes(&point(bytes)?).map_err(|_| Error::Encoding("kem public key"))
}

/// Write a file readable only by its owner, atomically (temp file + rename).
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let io = |e: std::io::Error| Error::Io(format!("{}: {e}", path.display()));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let tmp = path.with_extension("tmp");
    // A leftover temp file would keep its old mode: remove it and create a
    // fresh one, so the 0600 always applies.
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(e)),
        _ => {}
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(io)?;
    f.write_all(data).map_err(io)?;
    f.sync_all().map_err(io)?;
    std::fs::rename(&tmp, path).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_round_trip() {
        let id = Identity::generate();
        let sig = id.sign(b"hello");
        verify(id.sig_pub(), b"hello", &sig).unwrap();
        assert_eq!(verify(id.sig_pub(), b"hellO", &sig), Err(Error::BadSignature));
    }

    #[test]
    fn secrets_round_trip() {
        let id = Identity::generate();
        let (s, k) = id.secrets();
        let again = Identity::from_secrets(&s, &k).unwrap();
        assert_eq!(again.sig_pub(), id.sig_pub());
        assert_eq!(again.kem_pub(), id.kem_pub());
    }

    #[test]
    fn high_s_signatures_verify() {
        // Flip s to n - s: still a valid ECDSA signature (CryptoKit may produce either).
        let id = Identity::generate();
        let sig = Signature::from_slice(&id.sign(b"m")).unwrap();
        let (r, s) = sig.split_scalars();
        let flipped = Signature::from_scalars(r, -*s).unwrap();
        verify(id.sig_pub(), b"m", &flipped.to_bytes()).unwrap();
    }

    #[test]
    fn rejects_points_off_the_curve() {
        let mut p = [4u8; 65];
        p[1] = 1;
        assert!(point(&p).is_err());
        assert!(point(&[4u8; 33]).is_err());
    }

    #[test]
    fn load_or_create_persists() {
        let dir = std::env::temp_dir().join(format!("wbtrust-{}", crate::b64u(&crate::random::<6>())));
        let path = dir.join("identity.json");
        let (a, created) = Identity::load_or_create(&path).unwrap();
        assert!(created);
        let (b, created) = Identity::load_or_create(&path).unwrap();
        assert!(!created);
        assert_eq!(a.id(), b.id());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
