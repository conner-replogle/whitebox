//! wb-loadgen as a paired device (docs/security.md): its own P-256 identity,
//! the camera it pinned when pairing, and the pair / join flows.
//!
//! Files in `$WB_LOADGEN_HOME` (default `~/.config/whitebox/loadgen`):
//! `device.json` (private keys, mode 600) and `camera.json` (server + pinned camera).
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use wb_proto::{CameraInfo, DeviceInfo, HubFrame, HubMsg, SealedBody, SealedMsg};
use wb_trust::{b64u, from_b64u, hubauth, key_id, sealed, Identity};

use crate::hub::{HubLink, Server};

#[derive(Serialize, Deserialize, Clone)]
pub struct Pinned {
    pub server: String,
    pub camera: CameraInfo,
}

pub struct Device {
    pub identity: Identity,
    pub pinned: Pinned,
}

fn home() -> PathBuf {
    std::env::var_os("WB_LOADGEN_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/whitebox/loadgen")
    })
}

fn identity() -> Result<Identity, String> {
    Identity::load_or_create(&home().join("device.json")).map(|(i, _)| i).map_err(|e| e.to_string())
}

impl Device {
    pub fn load() -> Result<Self, String> {
        let path = home().join("camera.json");
        let pinned: Pinned = serde_json::from_slice(&std::fs::read(&path).map_err(|e| format!("{}: {e} (pair first: wb-loadgen pair '<link>')", path.display()))?)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { identity: identity()?, pinned })
    }

    pub fn server(&self) -> Result<Server, String> {
        Server::new(&self.pinned.server)
    }

    pub fn open_hub(&self, client: &str) -> Result<HubLink, String> {
        let token = hubauth::make_token(&self.identity, now_ms());
        self.server()?.open(&self.pinned.camera.hub_id, Some(&token), client)
    }

    /// A sealed frame for the camera.
    pub fn seal(&self, msg: SealedMsg) -> Result<HubFrame, String> {
        let c = &self.pinned.camera;
        let m = sealed::seal_msg(&self.identity, &c.id, &from_b64u(&c.kem_pub).map_err(|e| e.to_string())?, msg, now_ms()).map_err(|e| e.to_string())?;
        Ok(HubFrame::new(m).to(c.hub_id.clone()))
    }

    /// Open a sealed box from the pinned camera.
    pub fn open(&self, enc: &str, ct: &str) -> Result<SealedBody, String> {
        let sig = from_b64u(&self.pinned.camera.sig_pub).map_err(|e| e.to_string())?;
        sealed::open_from(&self.identity, &sig, enc, ct).map_err(|e| e.to_string())
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `whitebox://pair?…` / `whitebox://join?…`.
fn parse(link: &str) -> Result<(bool, HashMap<String, String>), String> {
    let (head, query) = link.split_once('?').ok_or("not a whitebox link")?;
    let join = match head {
        "whitebox://pair" => false,
        "whitebox://join" => true,
        _ => return Err("expected a whitebox://pair or whitebox://join link".into()),
    };
    let q = query.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), decode(v))).collect();
    Ok((join, q))
}

/// Pair (setup QR link) or ask to join (an owner's invite link), and wait
/// until the camera answers `paired`. Saves the pinned camera.
pub fn pair_or_join(link: &str, name: &str) -> Result<(), String> {
    let (join, q) = parse(link)?;
    let get = |k: &str| q.get(k).cloned().ok_or(format!("link has no `{k}`"));
    let (server, hub_id, sig_pub, kem_pub, secret) = (get("hub")?, get("cam")?, get("sig")?, get("kem")?, get("s")?);
    let sig = from_b64u(&sig_pub).map_err(|e| e.to_string())?;
    let kem = from_b64u(&kem_pub).map_err(|e| e.to_string())?;
    let cam_id = key_id(&sig);
    let me = identity()?;
    let info = DeviceInfo {
        id: me.id(),
        name: name.into(),
        model: "wb-loadgen".into(),
        sig_pub: b64u(me.sig_pub()),
        kem_pub: b64u(me.kem_pub()),
    };
    println!("device {} → camera {cam_id} at {server} ({hub_id})", me.id());
    let srv = Server::new(&server)?;
    let deadline = Instant::now() + Duration::from_secs(11 * 60);
    'connect: while Instant::now() < deadline {
        let hub = srv.open(&hub_id, None, "wb-loadgen/0.2")?;
        let msg = if join { SealedMsg::Join { secret: secret.clone(), device: info.clone() } } else { SealedMsg::Pair { secret: secret.clone(), device: info.clone() } };
        let sealed = sealed::seal_msg(&me, &cam_id, &kem, msg, now_ms()).map_err(|e| e.to_string())?;
        hub.tx.send(HubFrame::new(sealed).to(hub_id.clone())).map_err(|_| "hub closed")?;
        loop {
            let f = match hub.rx.recv_timeout(Duration::from_secs(1)) {
                Ok(f) => f,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                // Guest sockets are closed after 3 minutes: ask again.
                Err(_) => continue 'connect,
            };
            match f.msg {
                HubMsg::Sealed { enc, ct } => {
                    let body = sealed::open_from(&me, &sig, &enc, &ct).map_err(|e| format!("answer from the camera: {e}"))?;
                    match body.msg {
                        SealedMsg::Paired { camera, role } => {
                            if camera.sig_pub != sig_pub || camera.kem_pub != kem_pub {
                                return Err("camera keys differ from the link".into());
                            }
                            let dir = home();
                            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                            let pinned = Pinned { server: server.clone(), camera };
                            std::fs::write(dir.join("camera.json"), serde_json::to_vec_pretty(&pinned).unwrap()).map_err(|e| e.to_string())?;
                            println!("paired as {role:?} with '{}'", pinned.camera.name);
                            return Ok(());
                        }
                        SealedMsg::JoinPending { request_id, safety } => {
                            println!("waiting for an owner to approve request {request_id}; safety code {} {}", &safety[..4], &safety[4..]);
                        }
                        SealedMsg::JoinDenied { .. } => return Err("an owner denied the request".into()),
                        SealedMsg::Error { code, message, .. } => return Err(format!("camera: {code:?}: {message}")),
                        other => println!("(ignoring {other:?})"),
                    }
                }
                HubMsg::Error { code, message, .. } => return Err(format!("hub: {code:?}: {message}")),
                _ => {}
            }
        }
    }
    Err("timed out".into())
}
