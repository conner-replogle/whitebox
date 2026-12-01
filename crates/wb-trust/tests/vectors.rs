//! Cross-language vectors (docs/security.md, "Test vectors").
//!
//! `rust-vectors.json` is written by this test when `WB_WRITE_VECTORS=1`;
//! otherwise it is checked to still open. `swift-vectors.json` (written by
//! WhiteboxKit's tests) must open and verify here.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use wb_trust::{b64u, from_b64u, hubauth, key_id, safety_code, sealed, Identity};

#[derive(Serialize, Deserialize)]
struct Party {
    sig_priv: String,
    kem_priv: String,
    sig_pub: String,
    kem_pub: String,
    id: String,
}

#[derive(Serialize, Deserialize)]
struct SealedVector {
    direction: String,
    enc: String,
    ct: String,
    body: String,
}

#[derive(Serialize, Deserialize)]
struct HubAuth {
    token: String,
    device_id: String,
    /// Unix ms the token was made at.
    t: u64,
}

#[derive(Serialize, Deserialize)]
struct Vectors {
    camera: Party,
    device: Party,
    safety: String,
    boxes: Vec<SealedVector>,
    hub_auth: HubAuth,
    /// Swift vectors: a setup code as the app shows it (secret 0x07 × 16,
    /// Wi-Fi "the Matrix: ☕" / "pa:ss%w0rd!").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    setup_code: Option<String>,
    /// Rust vectors: the camera's hello for `secret`, which Swift must open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    setup_hello: Option<SetupHello>,
}

#[derive(Serialize, Deserialize)]
struct SetupHello {
    secret: String,
    rendezvous: String,
    hello: String,
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../proto/fixtures/crypto")
}

fn party(id: &Identity) -> Party {
    let (s, k) = id.secrets();
    Party { sig_priv: b64u(&s), kem_priv: b64u(&k), sig_pub: b64u(id.sig_pub()), kem_pub: b64u(id.kem_pub()), id: id.id() }
}

fn load(p: &Party) -> Identity {
    let id = Identity::from_secrets(&from_b64u(&p.sig_priv).unwrap(), &from_b64u(&p.kem_priv).unwrap()).unwrap();
    assert_eq!(b64u(id.sig_pub()), p.sig_pub, "sig_pub from sig_priv");
    assert_eq!(b64u(id.kem_pub()), p.kem_pub, "kem_pub from kem_priv");
    assert_eq!(id.id(), p.id, "key id");
    assert_eq!(key_id(id.sig_pub()), p.id);
    id
}

/// Open every box in `v` and check bodies, signatures, safety code and token.
fn check(v: &Vectors, who: &str) {
    let cam = load(&v.camera);
    let dev = load(&v.device);
    assert_eq!(v.safety, safety_code(cam.sig_pub(), dev.sig_pub()), "{who}: safety code");
    assert!(!v.boxes.is_empty());
    for b in &v.boxes {
        let (to, from) = match b.direction.as_str() {
            "device_to_camera" => (&cam, &dev),
            "camera_to_device" => (&dev, &cam),
            d => panic!("{who}: direction {d}"),
        };
        let opened = sealed::open(to, &from_b64u(&b.enc).unwrap(), &from_b64u(&b.ct).unwrap())
            .unwrap_or_else(|e| panic!("{who}: {} box: {e}", b.direction));
        assert_eq!(String::from_utf8(opened.body.clone()).unwrap(), b.body, "{who}: body");
        opened.verify(from.sig_pub()).unwrap_or_else(|e| panic!("{who}: {} signature: {e}", b.direction));
        // Bodies are valid protocol messages, addressed correctly.
        let body = wb_proto::SealedBody::decode(&opened.body).unwrap();
        assert_eq!((body.from.as_str(), body.to.as_str()), (from.id().as_str(), to.id().as_str()));
        sealed::open_from(to, from.sig_pub(), &b.enc, &b.ct).unwrap();
    }
    let key = dev.sig_pub().to_vec();
    let got = hubauth::verify_token(&v.hub_auth.token, v.hub_auth.t, |id| (id == dev.id()).then(|| key.clone()))
        .unwrap_or_else(|e| panic!("{who}: hub token: {e}"));
    assert_eq!(got, v.hub_auth.device_id);
    if let Some(code) = &v.setup_code {
        let c = wb_trust::setup::SetupCode::parse(code).unwrap_or_else(|e| panic!("{who}: setup code: {e}"));
        assert_eq!(c.secret, b64u(&[7; 16]), "{who}: setup secret");
        let w = c.wifi.expect("wifi");
        assert_eq!((w.ssid.as_str(), w.password.as_str()), ("the Matrix: ☕", "pa:ss%w0rd!"));
    }
    if let Some(h) = &v.setup_hello {
        assert_eq!(wb_trust::setup::rendezvous(&h.secret).unwrap(), h.rendezvous);
        let info = wb_trust::setup::open_hello(&h.secret, &h.hello).unwrap();
        assert_eq!(info.sig_pub, v.camera.sig_pub);
    }
}

#[test]
fn rust_vectors() {
    let path = dir().join("rust-vectors.json");
    if std::env::var("WB_WRITE_VECTORS").is_ok() || !path.exists() {
        let (cam, dev) = (Identity::generate(), Identity::generate());
        let mut boxes = Vec::new();
        let device_info = wb_proto::DeviceInfo {
            id: dev.id(),
            name: "Test iPhone".into(),
            model: "iPhone18,1".into(),
            sig_pub: b64u(dev.sig_pub()),
            kem_pub: b64u(dev.kem_pub()),
        };
        let msgs = [
            ("device_to_camera", &dev, &cam, wb_proto::SealedMsg::Offer { session: "s-1".into(), sdp: "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\n".into() }),
            ("device_to_camera", &dev, &cam, wb_proto::SealedMsg::Join { secret: b64u(&[9; 16]), device: device_info }),
            ("camera_to_device", &cam, &dev, wb_proto::SealedMsg::Answer { session: "s-1".into(), sdp: "v=0\r\n".into() }),
            ("camera_to_device", &cam, &dev, wb_proto::SealedMsg::Revoked),
        ];
        for (direction, from, to, msg) in msgs {
            let body = wb_proto::SealedBody { from: from.id(), to: to.id(), ts: 1_764_547_200_000, n: b64u(&[1; 16]), msg }.encode();
            let (enc, ct) = sealed::seal(to.kem_pub(), from, &body).unwrap();
            boxes.push(SealedVector { direction: direction.into(), enc: b64u(&enc), ct: b64u(&ct), body: String::from_utf8(body).unwrap() });
        }
        let t = 1_764_547_200_000;
        let v = Vectors {
            safety: safety_code(cam.sig_pub(), dev.sig_pub()),
            camera: party(&cam),
            hub_auth: HubAuth { token: hubauth::make_token(&dev, t), device_id: dev.id(), t },
            device: party(&dev),
            boxes,
            setup_code: None,
            setup_hello: Some({
                let secret = b64u(&[5; 16]);
                let info = wb_proto::CameraInfo {
                    id: cam.id(),
                    hub_id: "pan".into(),
                    name: "Pan v3".into(),
                    sig_pub: b64u(cam.sig_pub()),
                    kem_pub: b64u(cam.kem_pub()),
                };
                SetupHello {
                    rendezvous: wb_trust::setup::rendezvous(&secret).unwrap(),
                    hello: wb_trust::setup::seal_hello(&secret, &info).unwrap(),
                    secret,
                }
            }),
        };
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
    }
    let v: Vectors = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    check(&v, "rust");
}

#[test]
fn swift_vectors() {
    let path = dir().join("swift-vectors.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("no {}: run WhiteboxKit's tests on the Mac", path.display());
        return;
    };
    check(&serde_json::from_str(&text).unwrap(), "swift");
}
