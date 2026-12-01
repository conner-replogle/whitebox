//! Setup: the camera reads a QR code the phone shows its lens (docs/security.md).
//!
//! The code is small, so a fixed-focus lens can read it from a blurry phone
//! held close: `WB2:<secret>[:<wifi ssid>:<wifi password>]` (secret: 16 random
//! bytes, b64u; ssid and password percent-encoded). About 30–70 characters,
//! QR version 3–5.
//!
//! The secret is the trust anchor, shared only through the lens. From it:
//! * `rendezvous` = b64u(HKDF(secret, "whitebox.v2 setup rendezvous")[..12]):
//!   where the phone waits on the hub (a guest socket tagged with it);
//! * `key` = HKDF(secret, "whitebox.v2 setup key"): the camera's hello (its
//!   [`CameraInfo`], keys included) is AES-256-GCM-sealed with it, so only the
//!   phone that made the code can read or forge it.
//!
//! The phone then claims the camera with a normal sealed box carrying the
//! secret and its [`wb_proto::DeviceInfo`] (`SealedMsg::Claim`).
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit};
use hkdf::Hkdf;
use sha2::Sha256;
use wb_proto::CameraInfo;

use crate::{b64u, from_b64u, Error, Result};

pub const PREFIX: &str = "WB2:";
const HELLO_AAD: &[u8] = b"whitebox.v2 setup hello";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wifi {
    pub ssid: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCode {
    /// 16 bytes, b64u.
    pub secret: String,
    pub wifi: Option<Wifi>,
}

fn derive(secret: &[u8], info: &[u8], out: &mut [u8]) {
    Hkdf::<Sha256>::new(None, secret).expand(info, out).expect("HKDF output length");
}

fn secret_bytes(secret: &str) -> Result<Vec<u8>> {
    let s = from_b64u(secret)?;
    if s.len() != 16 {
        return Err(Error::Encoding("setup secret"));
    }
    Ok(s)
}

/// Where the phone waits on the hub for the camera's hello.
pub fn rendezvous(secret: &str) -> Result<String> {
    let mut r = [0u8; 12];
    derive(&secret_bytes(secret)?, b"whitebox.v2 setup rendezvous", &mut r);
    Ok(b64u(&r))
}

fn cipher(secret: &str) -> Result<Aes256Gcm> {
    let mut k = [0u8; 32];
    derive(&secret_bytes(secret)?, b"whitebox.v2 setup key", &mut k);
    Aes256Gcm::new_from_slice(&k).map_err(|_| Error::Encoding("setup key"))
}

/// The camera's hello: `b64u(nonce[12] ‖ AES-256-GCM(camera info JSON))`.
pub fn seal_hello(secret: &str, camera: &CameraInfo) -> Result<String> {
    let nonce: [u8; 12] = crate::random();
    let body = serde_json::to_vec(camera).expect("serializes");
    let ct = cipher(secret)?
        .encrypt(&nonce.into(), Payload { msg: &body, aad: HELLO_AAD })
        .map_err(|_| Error::Encoding("setup hello"))?;
    Ok(b64u(&[&nonce[..], &ct].concat()))
}

/// The phone's side (and tests): open a hello and check the camera's id is
/// its key's id.
pub fn open_hello(secret: &str, sealed: &str) -> Result<CameraInfo> {
    let b = from_b64u(sealed)?;
    if b.len() < 12 + 16 {
        return Err(Error::Open);
    }
    let nonce: [u8; 12] = b[..12].try_into().expect("12 bytes");
    let pt = cipher(secret)?.decrypt(&nonce.into(), Payload { msg: &b[12..], aad: HELLO_AAD }).map_err(|_| Error::Open)?;
    let cam: CameraInfo = serde_json::from_slice(&pt).map_err(|_| Error::Open)?;
    if crate::key_id(&from_b64u(&cam.sig_pub)?) != cam.id {
        return Err(Error::Rejected("camera id is not its key id".into()));
    }
    Ok(cam)
}

fn percent_decode(s: &str) -> Result<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3).ok_or(Error::Encoding("percent escape"))?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| Error::Encoding("percent escape"))?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| Error::Encoding("utf-8"))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b' ' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl SetupCode {
    pub fn parse(text: &str) -> Result<SetupCode> {
        let rest = text.trim().strip_prefix(PREFIX).ok_or(Error::Encoding("not a whitebox setup code"))?;
        let mut parts = rest.split(':');
        let secret = parts.next().unwrap_or_default().to_string();
        secret_bytes(&secret)?;
        let wifi = match (parts.next(), parts.next()) {
            (Some(ssid), Some(pass)) if !ssid.is_empty() => {
                let (ssid, password) = (percent_decode(ssid)?, percent_decode(pass)?);
                if ssid.len() > 32 || !(password.is_empty() || (8..=63).contains(&password.len())) {
                    return Err(Error::Encoding("Wi-Fi name or password"));
                }
                Some(Wifi { ssid, password })
            }
            (None, None) => None,
            _ => return Err(Error::Encoding("Wi-Fi name or password")),
        };
        Ok(SetupCode { secret, wifi })
    }

    pub fn encode(&self) -> String {
        match &self.wifi {
            Some(w) => format!("{PREFIX}{}:{}:{}", self.secret, percent_encode(&w.ssid), percent_encode(&w.password)),
            None => format!("{PREFIX}{}", self.secret),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Identity;

    fn camera() -> CameraInfo {
        let id = Identity::generate();
        CameraInfo { id: id.id(), hub_id: "pan".into(), name: "Pan v3".into(), sig_pub: b64u(id.sig_pub()), kem_pub: b64u(id.kem_pub()) }
    }

    #[test]
    fn round_trip() {
        for wifi in [None, Some(Wifi { ssid: "the Matrix: ☕".into(), password: "pa:ss%w0rd!".into() })] {
            let c = SetupCode { secret: b64u(&[3; 16]), wifi };
            assert_eq!(SetupCode::parse(&c.encode()).unwrap(), c);
        }
    }

    #[test]
    fn small() {
        let c = SetupCode { secret: b64u(&[3; 16]), wifi: Some(Wifi { ssid: "a-typical-network".into(), password: "correcthorsebattery".into() }) };
        assert!(c.encode().len() <= 70, "{}", c.encode());
    }

    #[test]
    fn hello_needs_the_secret() {
        let (s, other) = (b64u(&[1; 16]), b64u(&[2; 16]));
        let cam = camera();
        let h = seal_hello(&s, &cam).unwrap();
        assert_eq!(open_hello(&s, &h).unwrap(), cam);
        assert_eq!(open_hello(&other, &h).unwrap_err(), Error::Open);
        assert_ne!(rendezvous(&s).unwrap(), rendezvous(&other).unwrap());
        assert_eq!(rendezvous(&s).unwrap().len(), 16);
    }

    #[test]
    fn rejects_bad_codes() {
        assert!(SetupCode::parse("whitebox://pair?v=2").is_err());
        assert!(SetupCode::parse("WB2:AAAA").is_err());
        assert!(SetupCode::parse(&format!("WB2:{}:net", b64u(&[1; 16]))).is_err());
        assert!(SetupCode::parse(&format!("WB2:{}:net:short", b64u(&[1; 16]))).is_err());
    }
}
