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
    let got = hubauth::verify_token(&v.hub_auth.token, v.hub_auth.t, "pan", hubauth::PURPOSE_WS, |id| (id == dev.id()).then(|| key.clone()))
        .unwrap_or_else(|e| panic!("{who}: hub token: {e}"));
    assert_eq!(got.device, v.hub_auth.device_id);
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
            ("device_to_camera", &dev, &cam, wb_proto::SealedMsg::Offer { session: "s-1".into(), sdp: "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\n".into(), standby: false }),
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
            hub_auth: HubAuth { token: hubauth::make_token(&dev, "pan", hubauth::PURPOSE_WS, t), device_id: dev.id(), t },
            device: party(&dev),
            boxes,
            setup_code: None,
            setup_hello: Some({
                let secret = b64u(&[5; 16]);
                let info = wb_proto::CameraInfo {
                    id: cam.id(),
                    hub_id: "pan".into(),
                    name: "Camera".into(),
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

/// Written by the Android app's kit tests (`android/`: `./gradlew :kit:test`).
#[test]
fn kotlin_vectors() {
    let path = dir().join("kotlin-vectors.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("no {}: run `./gradlew :kit:test` in android/", path.display());
        return;
    };
    check(&serde_json::from_str(&text).unwrap(), "kotlin");
}

/// Push notes (`push.json`): a fixed key, nonce and note. AES-GCM is
/// deterministic given the nonce, so Swift both opens `payload` and seals
/// `note` (these exact bytes) to the same `payload`.
#[derive(Serialize, Deserialize)]
struct PushVector {
    key: String,
    camera: String,
    nonce: String,
    note: String,
    payload: String,
    /// `{"home":true,"ts":…}` from device `device`, sealed with the same nonce.
    device: String,
    presence: String,
    presence_blob: String,
    /// An alert picture (`image_jpeg`, b64u) for the note's `at_ms` from
    /// `camera`, sealed with `image_key`, id `image_id` and the same nonce.
    #[serde(default)]
    image_id: String,
    #[serde(default)]
    image_key: String,
    #[serde(default)]
    image_jpeg: String,
    #[serde(default)]
    image_blob: String,
}

#[test]
fn push_vector() {
    use wb_trust::push;
    let path = dir().join("push.json");
    if std::env::var("WB_WRITE_VECTORS").is_ok() || !path.exists() {
        let (key, nonce) = (b64u(&[0x42; 32]), [0x24; 12]);
        let (camera, at_ms) = ("5HrdVB40iAMWCRjA5jQquA", 1_764_547_200_000);
        let jpeg = b"\xff\xd8\xff\xe0 a tiny not-really-JPEG \xff\xd9";
        let (img, blob) = push::seal_alert_image_with(camera, at_ms, jpeg, [0x11; 16], [0x33; 32], nonce).unwrap();
        let note = wb_proto::PushNote {
            camera: camera.into(),
            name: "Front door ☕".into(),
            kind: wb_proto::PushKind::Motion,
            at_ms,
            img: Some(img.clone()),
            labels: Vec::new(),
        };
        let device = "fW3SC6KxeiuMXl4lGjCsTA".to_string();
        let presence = wb_proto::PresenceNote { home: true, ts: 1_764_547_200_123 };
        let v = PushVector {
            image_id: img.id,
            image_key: img.key,
            image_jpeg: b64u(jpeg),
            image_blob: b64u(&blob),
            presence_blob: push::seal_presence_with(&key, &device, &presence, nonce).unwrap(),
            presence: serde_json::to_string(&presence).unwrap(),
            device,
            payload: push::seal_note_with(&key, &note, nonce).unwrap(),
            note: serde_json::to_string(&note).unwrap(),
            camera: note.camera,
            nonce: b64u(&nonce),
            key,
        };
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
    }
    let v: PushVector = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let note = push::open_note(&v.key, &v.camera, &v.payload).unwrap();
    assert_eq!(serde_json::to_string(&note).unwrap(), v.note);
    let nonce: [u8; 12] = from_b64u(&v.nonce).unwrap().try_into().unwrap();
    assert_eq!(push::seal_note_with(&v.key, &note, nonce).unwrap(), v.payload);
    let p = push::open_presence(&v.key, &v.device, &v.presence_blob).unwrap();
    assert_eq!(serde_json::to_string(&p).unwrap(), v.presence);
    let img = note.img.clone().expect("the note carries the picture");
    assert_eq!((img.id.as_str(), img.key.as_str()), (v.image_id.as_str(), v.image_key.as_str()));
    let blob = from_b64u(&v.image_blob).unwrap();
    assert_eq!(push::open_alert_image(&img, &v.camera, note.at_ms, &blob).unwrap(), from_b64u(&v.image_jpeg).unwrap());
    let (id, key): ([u8; 16], [u8; 32]) = (from_b64u(&v.image_id).unwrap().try_into().unwrap(), from_b64u(&v.image_key).unwrap().try_into().unwrap());
    let (_, again) = push::seal_alert_image_with(&v.camera, note.at_ms, &from_b64u(&v.image_jpeg).unwrap(), id, key, nonce).unwrap();
    assert_eq!(again, blob);
}

/// A camera's hub sign-in token, for the Worker's test (web/worker/auth.test.ts).
#[derive(Serialize, Deserialize)]
struct CameraAuth {
    token: String,
    /// What the hub must name the camera: its identity id.
    camera_id: String,
    t: u64,
    /// The same token with another key named in it: must fail.
    forged: String,
}

#[test]
fn camera_auth_vector() {
    let path = dir().join("camera-auth.json");
    if std::env::var("WB_WRITE_VECTORS").is_ok() || !path.exists() {
        let cam = Identity::generate();
        let t = 1_764_547_200_000;
        let token = hubauth::make_camera_token(&cam, t);
        let (payload, sig) = token.split_once('.').unwrap();
        let mut p: serde_json::Value = serde_json::from_slice(&from_b64u(payload).unwrap()).unwrap();
        p["k"] = b64u(Identity::generate().sig_pub()).into();
        let forged = format!("{}.{sig}", b64u(&serde_json::to_vec(&p).unwrap()));
        let v = CameraAuth { token, camera_id: cam.id(), t, forged };
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
    }
    let v: CameraAuth = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(hubauth::verify_camera_token(&v.token, v.t).unwrap().device, v.camera_id);
    assert!(hubauth::verify_camera_token(&v.forged, v.t).is_err());
}

/// E2E cloud storage vector (`cloud.json`): HPKE-wrapped keyring + AES-256-GCM
/// sealed manifest, verified identically by Rust, Swift (WhiteboxKit), and Kotlin.
#[derive(Serialize, Deserialize)]
struct CloudVector {
    camera: Party,
    device: Party,
    epoch: u32,
    epoch_key: String,
    nonce: String,
    keyring: wb_trust::cloud::CloudKeyring,
    manifest: wb_trust::cloud::CloudManifest,
    envelope: wb_trust::cloud::CloudManifestEnvelope,
}

#[test]
fn cloud_vector() {
    use wb_trust::cloud;
    let path = dir().join("cloud.json");
    if std::env::var("WB_WRITE_VECTORS").is_ok() || !path.exists() {
        let cam = Identity::generate();
        let dev = Identity::generate();
        let epoch = 1u32;
        let epoch_key = [0x77u8; 32];
        let nonce = [0x33u8; 12];
        let keyring = cloud::seal_keyring(
            &cam,
            &[(dev.id(), dev.kem_pub().to_vec())],
            &[(0, [0x44u8; 32]), (epoch, epoch_key)],
            epoch,
            1_764_547_200_000,
        )
        .unwrap();
        let manifest = cloud::CloudManifest {
            bucket: 490_152,
            updated_ms: 1_764_547_260_000,
            segments: vec![cloud::CloudSegmentMeta {
                start_ms: 1_764_547_200_000,
                end_ms: 1_764_547_260_000,
                bytes: 15_000_000,
                idx_bytes: 512,
                thm_bytes: 180_000,
                epoch,
                class: "person".into(),
                seg_key: "segs/490152/1764547200000-1764547260000.wbrec".into(),
                idx_key: Some("segs/490152/1764547200000.wbidx".into()),
                thm_key: Some("segs/490152/1764547200000.wbthm".into()),
                kf: vec![],
            }],
            motion: vec![cloud::CloudMotionMeta {
                start_ms: 1_764_547_210_000,
                end_ms: 1_764_547_225_000,
                peak: 310,
                labels: vec!["person".into()],
            }],
        };
        let envelope = cloud::seal_manifest_with(&cam, epoch, &epoch_key, &manifest, nonce).unwrap();
        let v = CloudVector {
            camera: party(&cam),
            device: party(&dev),
            epoch,
            epoch_key: b64u(&epoch_key),
            nonce: b64u(&nonce),
            keyring,
            manifest,
            envelope,
        };
        std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
    }
    let v: CloudVector = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let cam = load(&v.camera);
    let dev = load(&v.device);
    let epoch_key: [u8; 32] = from_b64u(&v.epoch_key).unwrap().try_into().unwrap();
    let epochs = cloud::open_keyring(&v.keyring, &dev, cam.sig_pub()).unwrap();
    assert!(epochs.iter().any(|&(e, k)| e == v.epoch && k == epoch_key));
    let opened = cloud::open_manifest(&v.envelope, cam.sig_pub(), &epoch_key).unwrap();
    assert_eq!(opened, v.manifest);
}
