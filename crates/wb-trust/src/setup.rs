//! The setup code: a QR code the phone shows the camera's lens while the
//! camera is in setup mode (new, or after holding its button for 5 s).
//!
//! `whitebox://setup?v=2&n=<phone name>&m=<model>&k=<sig key>&e=<kem key>&s=<secret>[&w=<wifi ssid>&p=<wifi password>]`
//!
//! Keys are compressed P-256 points (33 bytes, b64u) to keep the code small
//! enough for the camera to read from a phone screen; `s` is 16 random bytes
//! (b64u) that the camera echoes back in `paired` so the phone knows which
//! camera read its code. Values are percent-encoded. Holding the phone up to
//! the camera is the proof of physical presence that makes it the owner.
use p256::ecdsa::VerifyingKey;
use wb_proto::DeviceInfo;

use crate::{b64u, from_b64u, key_id, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wifi {
    pub ssid: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCode {
    pub device: DeviceInfo,
    pub secret: String,
    pub wifi: Option<Wifi>,
}

pub const PREFIX: &str = "whitebox://setup?";

/// Uncompressed (65-byte X9.63) form of a P-256 point given in either form.
pub fn uncompressed(point: &[u8]) -> Result<Vec<u8>> {
    let key = VerifyingKey::from_sec1_bytes(point).map_err(|_| Error::Encoding("P-256 point"))?;
    Ok(key.to_sec1_point(false).as_bytes().to_vec())
}

/// Compressed (33-byte) form of a P-256 point.
pub fn compressed(point: &[u8]) -> Result<Vec<u8>> {
    let key = VerifyingKey::from_sec1_bytes(point).map_err(|_| Error::Encoding("P-256 point"))?;
    Ok(key.to_sec1_point(true).as_bytes().to_vec())
}

fn percent_decode(s: &str) -> Result<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3).ok_or(Error::Encoding("percent escape"))?;
                out.push(u8::from_str_radix(hex, 16).map_err(|_| Error::Encoding("percent escape"))?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| Error::Encoding("utf-8"))
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

impl SetupCode {
    pub fn parse(text: &str) -> Result<SetupCode> {
        let query = text.trim().strip_prefix(PREFIX).ok_or(Error::Encoding("not a whitebox setup code"))?;
        let mut get = std::collections::HashMap::new();
        for kv in query.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                get.insert(k, percent_decode(v)?);
            }
        }
        let field = |k: &str| get.get(k).cloned().ok_or(Error::Encoding("setup code field missing"));
        if field("v")? != "2" {
            return Err(Error::Encoding("unsupported setup code version"));
        }
        let sig = uncompressed(&from_b64u(&field("k")?)?)?;
        let kem = uncompressed(&from_b64u(&field("e")?)?)?;
        let secret = field("s")?;
        if from_b64u(&secret)?.len() != 16 {
            return Err(Error::Encoding("setup secret"));
        }
        let name: String = field("n").unwrap_or_else(|_| "iPhone".into()).chars().take(64).collect();
        let model: String = get.get("m").cloned().unwrap_or_default().chars().take(64).collect();
        let wifi = match get.get("w") {
            Some(ssid) if !ssid.is_empty() => {
                let password = get.get("p").cloned().unwrap_or_default();
                if ssid.len() > 32 || !(password.is_empty() || (8..=63).contains(&password.len())) {
                    return Err(Error::Encoding("Wi-Fi name or password"));
                }
                Some(Wifi { ssid: ssid.clone(), password })
            }
            _ => None,
        };
        Ok(SetupCode {
            device: DeviceInfo { id: key_id(&sig), name, model, sig_pub: b64u(&sig), kem_pub: b64u(&kem) },
            secret,
            wifi,
        })
    }

    /// The code's text (the phone makes these; used in tests).
    pub fn encode(&self) -> Result<String> {
        let mut s = format!(
            "{PREFIX}v=2&n={}&m={}&k={}&e={}&s={}",
            percent_encode(&self.device.name),
            percent_encode(&self.device.model),
            b64u(&compressed(&from_b64u(&self.device.sig_pub)?)?),
            b64u(&compressed(&from_b64u(&self.device.kem_pub)?)?),
            self.secret
        );
        if let Some(w) = &self.wifi {
            s += &format!("&w={}&p={}", percent_encode(&w.ssid), percent_encode(&w.password));
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Identity;

    fn code(wifi: Option<Wifi>) -> SetupCode {
        let id = Identity::generate();
        SetupCode {
            device: DeviceInfo {
                id: id.id(),
                name: "Conner's iPhone & co".into(),
                model: "iPhone18,1".into(),
                sig_pub: b64u(id.sig_pub()),
                kem_pub: b64u(id.kem_pub()),
            },
            secret: b64u(&[3; 16]),
            wifi,
        }
    }

    #[test]
    fn round_trip() {
        for wifi in [None, Some(Wifi { ssid: "the Matrix ☕".into(), password: "pa&ss=w%rd!".into() })] {
            let c = code(wifi);
            let text = c.encode().unwrap();
            assert_eq!(SetupCode::parse(&text).unwrap(), c);
        }
    }

    #[test]
    fn small_enough_for_a_qr_code() {
        let text = code(Some(Wifi { ssid: "a-typical-network".into(), password: "correcthorsebattery".into() })).encode().unwrap();
        assert!(text.len() < 260, "{} chars", text.len());
    }

    #[test]
    fn rejects_bad_codes() {
        assert!(SetupCode::parse("whitebox://pair?v=2").is_err());
        let good = code(None).encode().unwrap();
        assert!(SetupCode::parse(&good.replace("v=2", "v=1")).is_err());
        assert!(SetupCode::parse(&good.replace("&s=", "&s=AA")).is_err());
        let bad_wifi = code(Some(Wifi { ssid: "x".into(), password: "short".into() })).encode().unwrap();
        assert!(SetupCode::parse(&bad_wifi).is_err());
    }
}
