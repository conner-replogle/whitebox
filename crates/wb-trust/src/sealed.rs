//! Sealed boxes: HPKE base mode to the recipient's KEM key; the plaintext is
//! the sender's ECDSA signature followed by the JSON body. The signature
//! covers the HPKE encapsulated key, so a body can't be re-wrapped for
//! another recipient. See `docs/security.md`.
use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::{Deserializable, OpModeR, OpModeS, Serializable};
use wb_proto::{HubMsg, SealedBody, SealedMsg};

use crate::keys::{kem_public, Kem};
use crate::{b64u, from_b64u, key_id, verify, Error, Identity, Result, SIG_LEN};

pub const INFO: &[u8] = b"whitebox.v2 sealed";
const SIG_CONTEXT: &[u8] = b"whitebox.v2 sealed-body\0";
type EncappedKey = <Kem as hpke::Kem>::EncappedKey;

fn signed_bytes(enc: &[u8], body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(SIG_CONTEXT.len() + enc.len() + body.len());
    m.extend_from_slice(SIG_CONTEXT);
    m.extend_from_slice(enc);
    m.extend_from_slice(body);
    m
}

/// Seal `body` (exact bytes) to `recipient_kem_pub`, signed by `sender`.
/// Returns `(enc, ct)`.
pub fn seal(recipient_kem_pub: &[u8], sender: &Identity, body: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let pk = kem_public(recipient_kem_pub)?;
    let mut rng = HpkeRng;
    let (enc, mut ctx) = hpke::setup_sender_with_rng::<AesGcm256, HkdfSha256, Kem>(&OpModeS::Base, &pk, INFO, &mut rng)
        .map_err(|_| Error::Encoding("hpke setup"))?;
    let enc = enc.to_bytes().to_vec();
    let sig = sender.sign(&signed_bytes(&enc, body));
    let mut pt = Vec::with_capacity(SIG_LEN + body.len());
    pt.extend_from_slice(&sig);
    pt.extend_from_slice(body);
    let ct = ctx.seal(&pt, b"").map_err(|_| Error::Encoding("hpke seal"))?;
    Ok((enc, ct))
}

/// A decrypted box whose signature is not checked yet.
#[derive(Debug)]
pub struct Opened {
    enc: Vec<u8>,
    sig: [u8; SIG_LEN],
    /// The exact body bytes.
    pub body: Vec<u8>,
}

impl Opened {
    /// Check the sender's signature.
    pub fn verify(&self, sender_sig_pub: &[u8]) -> Result<()> {
        verify(sender_sig_pub, &signed_bytes(&self.enc, &self.body), &self.sig)
    }
}

/// Decrypt with `own`'s KEM key.
pub fn open(own: &Identity, enc: &[u8], ct: &[u8]) -> Result<Opened> {
    let encapped = EncappedKey::from_bytes(enc).map_err(|_| Error::Open)?;
    let mut ctx = hpke::setup_receiver::<AesGcm256, HkdfSha256, Kem>(&OpModeR::Base, own.kem_private(), &encapped, INFO)
        .map_err(|_| Error::Open)?;
    let pt = ctx.open(ct, b"").map_err(|_| Error::Open)?;
    if pt.len() <= SIG_LEN {
        return Err(Error::Open);
    }
    let mut sig = [0u8; SIG_LEN];
    sig.copy_from_slice(&pt[..SIG_LEN]);
    Ok(Opened { enc: enc.to_vec(), sig, body: pt[SIG_LEN..].to_vec() })
}

/// Seal `msg` from `sender` to the holder of `(to_sig_pub-derived id, to_kem_pub)`
/// as a hub [`HubMsg::Sealed`].
pub fn seal_msg(sender: &Identity, to_id: &str, to_kem_pub: &[u8], msg: SealedMsg, now_ms: u64) -> Result<HubMsg> {
    let body = SealedBody { from: sender.id(), to: to_id.to_string(), ts: now_ms, n: b64u(&crate::random::<16>()), msg };
    let (enc, ct) = seal(to_kem_pub, sender, &body.encode())?;
    Ok(HubMsg::Sealed { enc: b64u(&enc), ct: b64u(&ct) })
}

/// Open a hub sealed box addressed to `own` and parse its body. The
/// signature is NOT checked: the caller looks up the sender by `body.from`
/// and calls [`Opened::verify`].
pub fn open_msg(own: &Identity, enc: &str, ct: &str) -> Result<(Opened, SealedBody)> {
    let opened = open(own, &from_b64u(enc)?, &from_b64u(ct)?)?;
    let body = SealedBody::decode(&opened.body).map_err(|e| Error::Rejected(format!("body: {e}")))?;
    if body.to != own.id() {
        return Err(Error::Rejected("addressed to another key".into()));
    }
    Ok((opened, body))
}

/// A device's side: open a box from the camera pinned at pairing and verify it.
pub fn open_from(own: &Identity, sender_sig_pub: &[u8], enc: &str, ct: &str) -> Result<SealedBody> {
    let (opened, body) = open_msg(own, enc, ct)?;
    if body.from != key_id(sender_sig_pub) {
        return Err(Error::Rejected("unexpected sender".into()));
    }
    opened.verify(sender_sig_pub)?;
    Ok(body)
}

/// hpke wants a rand_core 0.10 CryptoRng; this one reads the OS source.
struct HpkeRng;

impl hpke::rand_core::TryRng for HpkeRng {
    type Error = core::convert::Infallible;
    fn try_next_u32(&mut self) -> core::result::Result<u32, Self::Error> {
        Ok(u32::from_le_bytes(crate::random()))
    }
    fn try_next_u64(&mut self) -> core::result::Result<u64, Self::Error> {
        Ok(u64::from_le_bytes(crate::random()))
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> core::result::Result<(), Self::Error> {
        getrandom::fill(dst).expect("OS random source");
        Ok(())
    }
}

impl hpke::rand_core::TryCryptoRng for HpkeRng {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_verify() {
        let (cam, dev) = (Identity::generate(), Identity::generate());
        let (enc, ct) = seal(cam.kem_pub(), &dev, b"{\"x\":1}").unwrap();
        let o = open(&cam, &enc, &ct).unwrap();
        assert_eq!(o.body, b"{\"x\":1}");
        o.verify(dev.sig_pub()).unwrap();
        assert_eq!(o.verify(cam.sig_pub()), Err(Error::BadSignature));
    }

    #[test]
    fn wrong_recipient_or_tampering_fails() {
        let (cam, dev, other) = (Identity::generate(), Identity::generate(), Identity::generate());
        let (enc, mut ct) = seal(cam.kem_pub(), &dev, b"body").unwrap();
        assert_eq!(open(&other, &enc, &ct).unwrap_err(), Error::Open);
        ct[3] ^= 1;
        assert_eq!(open(&cam, &enc, &ct).unwrap_err(), Error::Open);
    }

    #[test]
    fn signature_binds_enc() {
        // Re-encrypting a signed body under a new enc must fail verification.
        let (cam, dev) = (Identity::generate(), Identity::generate());
        let (enc1, ct1) = seal(cam.kem_pub(), &dev, b"body").unwrap();
        let o1 = open(&cam, &enc1, &ct1).unwrap();
        let o2 = Opened { enc: vec![4; 65], sig: o1.sig, body: o1.body.clone() };
        assert_eq!(o2.verify(dev.sig_pub()), Err(Error::BadSignature));
    }

    #[test]
    fn msg_round_trip() {
        let (cam, dev) = (Identity::generate(), Identity::generate());
        let HubMsg::Sealed { enc, ct } =
            seal_msg(&cam, &dev.id(), dev.kem_pub(), SealedMsg::Revoked, 5).unwrap()
        else {
            panic!()
        };
        let body = open_from(&dev, cam.sig_pub(), &enc, &ct).unwrap();
        assert_eq!((body.msg, body.ts), (SealedMsg::Revoked, 5));
        // Pinned to another camera: rejected.
        assert!(open_from(&dev, Identity::generate().sig_pub(), &enc, &ct).is_err());
    }
}
