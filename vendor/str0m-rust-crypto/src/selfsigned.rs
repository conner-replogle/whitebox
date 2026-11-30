//! whitebox patch: pure-RustCrypto self-signed DTLS certificate (replaces
//! dimpl's rcgen/aws-lc path). P-256 ECDSA, X.509 v3, PKCS#8 key. DER is
//! assembled by hand from fixed templates; WebRTC only pins the SHA-256
//! fingerprint, so a minimal certificate is all that's needed. Validity is a
//! fixed range so a camera with an unset clock still works.
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey};

const OID_EC_PUBLIC_KEY: &[u8] = &[0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
const OID_PRIME256V1: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OID_ECDSA_SHA256: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
const OID_COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut c = vec![0u8]; // no unused bits
    c.extend_from_slice(bytes);
    tlv(0x03, &c)
}

fn name(cn: &str) -> Vec<u8> {
    let atv = seq(&[OID_COMMON_NAME, &tlv(0x0C, cn.as_bytes())]);
    seq(&[&tlv(0x31, &atv)])
}

/// Returns (certificate DER, PKCS#8 private key DER).
pub fn generate() -> Option<(Vec<u8>, Vec<u8>)> {
    // Private scalar from the OS RNG (/dev/urandom via the getrandom backend);
    // retry the ~2^-128 case of an out-of-range scalar.
    let sk = (0..8).find_map(|_| {
        let mut d = [0u8; 32];
        getrandom::fill(&mut d).ok()?;
        SigningKey::from_slice(&d).ok().map(|k| (k, d))
    });
    let (sk, d) = sk?;
    let point = sk.verifying_key().to_sec1_point(false);
    let pubkey: &[u8] = point.as_bytes(); // 0x04 || X || Y (65 bytes)

    let mut serial = [0u8; 16];
    getrandom::fill(&mut serial).ok()?;
    serial[0] = (serial[0] & 0x7F) | 0x01; // positive, minimal, non-zero

    let alg_id = seq(&[OID_ECDSA_SHA256]);
    let n = name("whitebox");
    let validity = seq(&[&tlv(0x17, b"250101000000Z"), &tlv(0x17, b"491231235959Z")]);
    let spki = seq(&[&seq(&[OID_EC_PUBLIC_KEY, OID_PRIME256V1]), &bit_string(pubkey)]);
    let version = tlv(0xA0, &tlv(0x02, &[0x02])); // [0] EXPLICIT v3
    let tbs = seq(&[&version, &tlv(0x02, &serial), &alg_id, &n, &validity, &n, &spki]);

    let sig: DerSignature = sk.sign(&tbs);
    let cert = seq(&[&tbs, &alg_id, &bit_string(sig.as_bytes())]);

    // PKCS#8 { 0, AlgId(ecPublicKey, prime256v1), OCTET STRING(ECPrivateKey) }
    let ec_private_key = seq(&[
        &tlv(0x02, &[0x01]),
        &tlv(0x04, &d),
        &tlv(0xA1, &bit_string(pubkey)),
    ]);
    let pkcs8 = seq(&[
        &tlv(0x02, &[0x00]),
        &seq(&[OID_EC_PUBLIC_KEY, OID_PRIME256V1]),
        &tlv(0x04, &ec_private_key),
    ]);
    Some((cert, pkcs8))
}
