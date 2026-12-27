//! The camera's device registry and its pairing / invite / join / revoke
//! policy. No I/O except the registry file; time is an input.
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use wb_proto::{CameraInfo, ControlMsg, DeviceInfo, DeviceRole, DeviceSummary, ErrorCode, HubDevice, PendingJoin, SealedMsg};

use crate::keys::{point, write_private};
use crate::sealed::{open_msg, Opened};
use crate::{b64u, ct_eq, from_b64u, key_id, safety_code, Error, Identity, Result};

/// How many hellos (one every 2 s) the camera sends after reading a setup
/// code before giving up on the phone claiming it.
pub const SETUP_HELLOS: u32 = 450;
pub const INVITE_TTL_MS: u64 = 10 * 60 * 1000;
const PENDING_TTL_MS: u64 = 10 * 60 * 1000;
pub const MAX_INVITES: usize = 3;
pub const MAX_PENDING: usize = 4;
const REPLAY_WINDOW: usize = 512;
/// A paired device's message may be at most this much older (by its own
/// clock, `ts`) than the newest one seen from it. With the newest times kept
/// on flash, a box recorded before a restart can't be replayed after it,
/// when the nonce memory is empty.
pub const REPLAY_SLACK_MS: u64 = 10 * 60 * 1000;
/// Save the newest times when one has moved this far since the last save
/// (spares the flash; a restart forgets at most this much).
const HIGH_SAVE_STEP_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Device {
    #[serde(flatten)]
    info: DeviceInfo,
    role: DeviceRole,
    added_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    added_by: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    devices: Vec<Device>,
}

/// The camera read a setup code: say hello at its rendezvous until the phone
/// claims the camera. Kept on flash: the camera may reboot onto new Wi-Fi first.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SetupPending {
    secret: String,
    /// Hellos sent. Kept on flash (every [`SETUP_SAVE_EVERY`]), so restarts,
    /// including the one after a Wi-Fi switch, don't extend the secret's life.
    #[serde(default)]
    sent: u32,
}

/// How often (in hellos) the setup state is saved: about every 30 s, to spare
/// the flash. A restart can extend the setup by at most that much.
const SETUP_SAVE_EVERY: u32 = 15;

struct Invite {
    secret: [u8; 16],
    expires_ms: u64,
}

struct Pending {
    request: PendingJoin,
    /// Where the asking device is reachable (its guest socket).
    hub_id: String,
    expires_ms: u64,
}

/// What the caller must do after a registry operation.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Seal `msg` to this device and send it to `hub_id` through the hub.
    Send { hub_id: String, to_id: String, to_kem_pub: Vec<u8>, msg: SealedMsg },
    /// The registry changed: publish it to the hub (`HubMsg::Devices`).
    Publish(Vec<HubDevice>),
    /// Tell owners with an open control channel.
    JoinRequested(PendingJoin),
    /// End this device's sessions.
    Revoked(String),
}

/// An authenticated sealed message.
#[derive(Debug)]
pub enum Incoming {
    /// From a registered device (signaling).
    Device { device_id: String, msg: SealedMsg },
    /// Joining or claiming, already handled: do these.
    Handled(Vec<Action>),
}

pub struct Trust {
    identity: Arc<Identity>,
    name: String,
    hub_id: String,
    path: Option<PathBuf>,
    devices: Vec<Device>,
    invites: Vec<Invite>,
    pending: Vec<Pending>,
    seen: VecDeque<String>,
    setup: Option<SetupPending>,
    /// Phones that claimed the camera with a setup code, since start (so the
    /// camera can say when setup finished).
    claims: u64,
    /// Newest `ts` seen from each paired device, and as last saved.
    newest: HashMap<String, u64>,
    newest_saved: HashMap<String, u64>,
}

impl std::fmt::Debug for Trust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Trust").field("id", &self.identity.id()).field("devices", &self.devices.len()).finish_non_exhaustive()
    }
}

impl Trust {
    /// `registry`: the JSON file the devices are kept in (none: memory only).
    pub fn new(identity: Identity, name: impl Into<String>, registry: Option<PathBuf>) -> Result<Self> {
        let stored: Stored = match registry.as_ref().map(std::fs::read_to_string) {
            Some(Ok(text)) => serde_json::from_str(&text).map_err(|e| Error::Io(format!("device registry: {e}")))?,
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::Io(format!("device registry: {e}"))),
            _ => Stored::default(),
        };
        Ok(Self {
            identity: Arc::new(identity),
            name: name.into(),
            hub_id: String::new(),
            path: registry,
            devices: stored.devices,
            invites: Vec::new(),
            pending: Vec::new(),
            seen: VecDeque::new(),
            setup: None,
            claims: 0,
            newest: HashMap::new(),
            newest_saved: HashMap::new(),
        }
        .with_setup_file()
        .with_newest_file())
    }

    fn setup_path(&self) -> Option<PathBuf> {
        self.path.as_ref().map(|p| p.with_file_name("setup.json"))
    }

    fn with_setup_file(mut self) -> Self {
        self.setup = self.setup_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok());
        self
    }

    fn newest_path(&self) -> Option<PathBuf> {
        self.path.as_ref().map(|p| p.with_file_name("replay.json"))
    }

    fn with_newest_file(mut self) -> Self {
        let saved: HashMap<String, u64> =
            self.newest_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        self.newest = saved.clone();
        self.newest_saved = saved;
        self
    }

    /// Refuse a paired device's message much older than its newest, and
    /// remember the newest (saved now and then).
    fn check_newest(&mut self, device: &str, ts: u64) -> Result<()> {
        let newest = self.newest.get(device).copied().unwrap_or(0);
        if ts.saturating_add(REPLAY_SLACK_MS) < newest {
            return Err(Error::Replay);
        }
        if ts > newest {
            self.newest.insert(device.to_string(), ts);
            let saved = self.newest_saved.get(device).copied().unwrap_or(0);
            if ts >= saved.saturating_add(HIGH_SAVE_STEP_MS) {
                let ids: Vec<&str> = self.devices.iter().map(|d| d.info.id.as_str()).collect();
                self.newest.retain(|id, _| ids.contains(&id.as_str()));
                if let Some(path) = self.newest_path() {
                    if let Err(e) = write_private(&path, &serde_json::to_vec(&self.newest).expect("serializes")) {
                        log::error!("trust: saving replay state: {e}");
                    }
                }
                self.newest_saved = self.newest.clone();
            }
        }
        Ok(())
    }

    fn save_setup(&self) {
        let Some(path) = self.setup_path() else { return };
        match &self.setup {
            Some(s) => {
                if let Err(e) = write_private(&path, &serde_json::to_vec(s).expect("serializes")) {
                    log::error!("trust: saving setup state: {e}");
                }
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// The camera's keys. A shared handle, so callers can seal and open
    /// (slow on the camera) without holding the `Trust` lock.
    pub fn identity(&self) -> Arc<Identity> {
        self.identity.clone()
    }

    /// Whether the camera expects a message from a device that isn't paired:
    /// a claim (it read a setup code) or a join (an invite or a join request
    /// is open). Otherwise guests' boxes can be dropped without opening them.
    pub fn accepting_guests(&mut self, now_ms: u64) -> bool {
        self.expire(now_ms);
        self.setup.is_some() || !self.invites.is_empty() || !self.pending.is_empty()
    }

    /// The camera's id on the hub (from `welcome`).
    pub fn set_hub_id(&mut self, id: impl Into<String>) {
        self.hub_id = id.into();
    }

    /// The camera's name, as devices show it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Rename the camera (already checked: `wb_proto::check_camera_name`).
    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }

    pub fn camera_info(&self) -> CameraInfo {
        CameraInfo {
            id: self.identity.id(),
            hub_id: self.hub_id.clone(),
            name: self.name.clone(),
            sig_pub: b64u(self.identity.sig_pub()),
            kem_pub: b64u(self.identity.kem_pub()),
        }
    }

    pub fn hub_devices(&self) -> Vec<HubDevice> {
        self.devices.iter().map(|d| HubDevice { id: d.info.id.clone(), sig_pub: d.info.sig_pub.clone() }).collect()
    }

    /// Paired devices' `(device_id, raw_kem_pub)` for wrapping E2E cloud keyrings.
    pub fn paired_kem_keys(&self) -> Vec<(String, Vec<u8>)> {
        self.devices
            .iter()
            .filter_map(|d| from_b64u(&d.info.kem_pub).ok().map(|k| (d.info.id.clone(), k)))
            .collect()
    }

    pub fn role(&self, device_id: &str) -> Option<DeviceRole> {
        self.find(device_id).map(|d| d.role)
    }

    pub fn device(&self, device_id: &str) -> Option<&DeviceInfo> {
        self.find(device_id).map(|d| &d.info)
    }

    pub fn has_owner(&self) -> bool {
        self.devices.iter().any(|d| d.role == DeviceRole::Owner)
    }

    /// Owners' ids.
    pub fn owners(&self) -> impl Iterator<Item = &str> {
        self.devices.iter().filter(|d| d.role == DeviceRole::Owner).map(|d| d.info.id.as_str())
    }

    fn find(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.info.id == id)
    }

    /// Open, authenticate and dispatch a sealed box that `from_hub` sent.
    pub fn receive(&mut self, from_hub: &str, enc: &str, ct: &str, now_ms: u64) -> Result<Incoming> {
        let (opened, body) = open_msg(&self.identity, enc, ct)?;
        self.receive_opened(from_hub, opened, body, now_ms)
    }

    /// [`Trust::receive`] for a box already decrypted with
    /// [`crate::sealed::open_msg`] (outside the lock): authenticate and dispatch.
    pub fn receive_opened(&mut self, from_hub: &str, opened: Opened, body: wb_proto::SealedBody, now_ms: u64) -> Result<Incoming> {
        let self_signed = match &body.msg {
            SealedMsg::Join { device, .. } | SealedMsg::Claim { device, .. } => Some(device.clone()),
            _ => None,
        };
        let sender_key = match (self.find(&body.from), &self_signed) {
            (Some(d), _) => from_b64u(&d.info.sig_pub)?,
            (None, Some(dev)) => {
                if dev.id != body.from {
                    return Err(Error::Rejected("device id does not match the sender".into()));
                }
                from_b64u(&dev.sig_pub)?
            }
            (None, None) => return Err(Error::Rejected(format!("{} is not a paired device", body.from))),
        };
        if key_id(&sender_key) != body.from {
            return Err(Error::Rejected("sender key does not match its id".into()));
        }
        opened.verify(&sender_key)?;
        if self.seen.contains(&body.n) {
            return Err(Error::Replay);
        }
        if self.seen.len() >= REPLAY_WINDOW {
            self.seen.pop_front();
        }
        self.seen.push_back(body.n.clone());

        match body.msg {
            SealedMsg::Claim { secret, device } => Ok(Incoming::Handled(self.claim_by(from_hub, &secret, device, now_ms))),
            SealedMsg::Join { secret, device } => Ok(Incoming::Handled(self.join(from_hub, &secret, device, now_ms))),
            msg => {
                self.check_newest(&body.from, body.ts)?;
                Ok(Incoming::Device { device_id: body.from, msg })
            }
        }
    }

    fn reply(hub_id: &str, to: &DeviceInfo, msg: SealedMsg) -> Action {
        Action::Send {
            hub_id: hub_id.to_string(),
            to_id: to.id.clone(),
            to_kem_pub: from_b64u(&to.kem_pub).unwrap_or_default(),
            msg,
        }
    }

    fn refuse(hub_id: &str, to: &DeviceInfo, code: ErrorCode, message: &str) -> Vec<Action> {
        vec![Self::reply(hub_id, to, SealedMsg::Error { session: None, code, message: message.into() })]
    }

    /// The device is checked (keys on the curve, id = key id of its signing key).
    fn checked(device: &DeviceInfo) -> Result<()> {
        let sig = point(&from_b64u(&device.sig_pub)?)?;
        point(&from_b64u(&device.kem_pub)?)?;
        if key_id(&sig) != device.id {
            return Err(Error::Rejected("device id is not its key id".into()));
        }
        if device.name.chars().count() > 64 || device.model.len() > 64 {
            return Err(Error::Rejected("device name too long".into()));
        }
        Ok(())
    }

    /// Already registered (same keys): answer `paired` again (retries).
    fn already(&self, hub_id: &str, device: &DeviceInfo) -> Option<Vec<Action>> {
        let d = self.find(&device.id)?;
        if d.info.sig_pub != device.sig_pub {
            return Some(Self::refuse(hub_id, device, ErrorCode::Unauthorized, "device id collision"));
        }
        Some(vec![Self::reply(hub_id, &d.info, SealedMsg::Paired { camera: self.camera_info(), role: d.role })])
    }

    /// Read a setup code and waiting for its phone to claim the camera.
    pub fn setup_pending(&self) -> bool {
        self.setup.is_some()
    }

    /// How many setup claims succeeded since start.
    pub fn claims(&self) -> u64 {
        self.claims
    }

    /// Give up on the setup code that was read (no phone claimed the camera).
    pub fn cancel_setup(&mut self) {
        if self.setup.take().is_some() {
            self.save_setup();
            log::info!("trust: setup code dropped");
        }
    }

    /// The camera read a setup code: start saying hello at its rendezvous.
    pub fn start_setup(&mut self, secret: String) -> Result<()> {
        crate::setup::rendezvous(&secret)?;
        self.setup = Some(SetupPending { secret, sent: 0 });
        self.save_setup();
        log::info!("trust: read a setup code; waiting for the phone to claim the camera");
        Ok(())
    }

    /// The next hello `(to, hello)` for the phone whose code was read, until
    /// it claims the camera (or after [`SETUP_HELLOS`]).
    pub fn setup_hello(&mut self) -> Option<(String, String)> {
        let s = self.setup.as_mut()?;
        if s.sent >= SETUP_HELLOS {
            log::warn!("trust: no phone claimed the camera; setup expired");
            self.setup = None;
            self.save_setup();
            return None;
        }
        s.sent += 1;
        let save = s.sent % SETUP_SAVE_EVERY == 0;
        let secret = s.secret.clone();
        if save {
            self.save_setup();
        }
        let to = format!("rv:{}", crate::setup::rendezvous(&secret).ok()?);
        Some((to, crate::setup::seal_hello(&secret, &self.camera_info()).ok()?))
    }

    /// A claim from the phone whose setup code the camera read.
    fn claim_by(&mut self, hub_id: &str, secret: &str, device: DeviceInfo, now_ms: u64) -> Vec<Action> {
        let ok = self.setup.as_ref().is_some_and(|s| ct_eq(s.secret.as_bytes(), secret.as_bytes()));
        if !ok {
            return self.already(hub_id, &device).unwrap_or_else(|| {
                Self::refuse(hub_id, &device, ErrorCode::Unauthorized, "this camera isn't waiting for that setup code")
            });
        }
        match self.claim(device.clone(), now_ms) {
            Ok(mut actions) => {
                self.setup = None;
                self.claims += 1;
                self.save_setup();
                actions.push(Self::reply(hub_id, &device, SealedMsg::Paired { camera: self.camera_info(), role: DeviceRole::Owner }));
                actions
            }
            Err(e) => Self::refuse(hub_id, &device, ErrorCode::BadRequest, &e.to_string()),
        }
    }

    /// Make `device` the only owner; everyone else is removed (physical
    /// presence at the camera trumps earlier owners).
    fn claim(&mut self, device: DeviceInfo, now_ms: u64) -> Result<Vec<Action>> {
        Self::checked(&device)?;
        let mut actions = Vec::new();
        for old in std::mem::take(&mut self.devices) {
            if old.info.id != device.id {
                actions.push(Action::Revoked(old.info.id.clone()));
                actions.push(Self::reply(&old.info.id, &old.info, SealedMsg::Revoked));
            }
        }
        self.invites.clear();
        self.pending.clear();
        self.devices.push(Device { info: device.clone(), role: DeviceRole::Owner, added_ms: now_ms, added_by: None });
        actions.extend(self.save_and_publish());
        log::info!("trust: set up by {} ({}), now its owner", device.name, device.id);
        Ok(actions)
    }

    fn expire(&mut self, now_ms: u64) {
        self.invites.retain(|i| i.expires_ms > now_ms);
        self.pending.retain(|p| p.expires_ms > now_ms);
    }

    fn join(&mut self, hub_id: &str, secret: &str, device: DeviceInfo, now_ms: u64) -> Vec<Action> {
        if let Err(e) = Self::checked(&device) {
            return Self::refuse(hub_id, &device, ErrorCode::BadRequest, &e.to_string());
        }
        if let Some(a) = self.already(hub_id, &device) {
            return a;
        }
        self.expire(now_ms);
        if let Some(p) = self.pending.iter_mut().find(|p| p.request.device.id == device.id) {
            // Same device again (reconnected): it may have a new guest socket.
            p.hub_id = hub_id.to_string();
            let msg = SealedMsg::JoinPending { request_id: p.request.request_id.clone(), safety: p.request.safety.clone() };
            return vec![Self::reply(hub_id, &device, msg)];
        }
        let secret = from_b64u(secret).unwrap_or_default();
        let Some(i) = self.invites.iter().position(|i| ct_eq(&i.secret, &secret)) else {
            return Self::refuse(hub_id, &device, ErrorCode::Unauthorized, "invite expired or already used");
        };
        if self.pending.len() >= MAX_PENDING {
            return Self::refuse(hub_id, &device, ErrorCode::Busy, "too many devices waiting for approval");
        }
        self.invites.remove(i);
        let request = PendingJoin {
            request_id: b64u(&crate::random::<9>()),
            safety: safety_code(self.identity.sig_pub(), &from_b64u(&device.sig_pub).unwrap_or_default()),
            device: device.clone(),
            requested_ms: now_ms,
        };
        let mut actions = vec![Self::reply(
            hub_id,
            &device,
            SealedMsg::JoinPending { request_id: request.request_id.clone(), safety: request.safety.clone() },
        )];
        for owner in self.devices.iter().filter(|d| d.role == DeviceRole::Owner) {
            actions.push(Self::reply(&owner.info.id, &owner.info, SealedMsg::JoinRequest { request: request.clone() }));
        }
        actions.push(Action::JoinRequested(request.clone()));
        log::info!("trust: {} ({}) asks to join; safety {}", device.name, device.id, request.safety);
        self.pending.push(Pending { request, hub_id: hub_id.to_string(), expires_ms: now_ms + PENDING_TTL_MS });
        actions
    }

    fn owner(&self, me: &str) -> Result<()> {
        match self.role(me) {
            Some(DeviceRole::Owner) => Ok(()),
            _ => Err(Error::Denied("only an owner device can do that".into())),
        }
    }

    // ───────────────── control channel (from a connected device) ─────────────────

    /// `devices` for device `me`.
    pub fn list(&mut self, me: &str, now_ms: u64) -> ControlMsg {
        self.expire(now_ms);
        let owner = self.owner(me).is_ok();
        ControlMsg::Devices {
            devices: self
                .devices
                .iter()
                .map(|d| DeviceSummary {
                    id: d.info.id.clone(),
                    name: d.info.name.clone(),
                    model: d.info.model.clone(),
                    role: d.role,
                    added_ms: d.added_ms,
                    added_by: d.added_by.clone(),
                })
                .collect(),
            pending: if owner { self.pending.iter().map(|p| p.request.clone()).collect() } else { Vec::new() },
            you: me.to_string(),
        }
    }

    /// A one-time invite; returns `(secret b64u, expires_ms)`.
    pub fn create_invite(&mut self, me: &str, now_ms: u64) -> Result<(String, u64)> {
        self.owner(me)?;
        self.expire(now_ms);
        if self.invites.len() >= MAX_INVITES {
            self.invites.remove(0);
        }
        let invite = Invite { secret: crate::random(), expires_ms: now_ms + INVITE_TTL_MS };
        let out = (b64u(&invite.secret), invite.expires_ms);
        self.invites.push(invite);
        Ok(out)
    }

    pub fn approve(&mut self, me: &str, request_id: &str, as_owner: bool, now_ms: u64) -> Result<Vec<Action>> {
        self.owner(me)?;
        self.expire(now_ms);
        let i = self
            .pending
            .iter()
            .position(|p| p.request.request_id == request_id)
            .ok_or_else(|| Error::Denied("that request has expired".into()))?;
        let p = self.pending.remove(i);
        let role = if as_owner { DeviceRole::Owner } else { DeviceRole::Member };
        let device = p.request.device;
        self.devices.retain(|d| d.info.id != device.id);
        self.devices.push(Device { info: device.clone(), role, added_ms: now_ms, added_by: Some(me.to_string()) });
        let mut actions = self.save_and_publish();
        actions.push(Self::reply(&p.hub_id, &device, SealedMsg::Paired { camera: self.camera_info(), role }));
        log::info!("trust: {me} approved {} ({}) as {role:?}", device.name, device.id);
        Ok(actions)
    }

    pub fn deny(&mut self, me: &str, request_id: &str, now_ms: u64) -> Result<Vec<Action>> {
        self.owner(me)?;
        self.expire(now_ms);
        let i = self
            .pending
            .iter()
            .position(|p| p.request.request_id == request_id)
            .ok_or_else(|| Error::Denied("that request has expired".into()))?;
        let p = self.pending.remove(i);
        Ok(vec![Self::reply(&p.hub_id, &p.request.device, SealedMsg::JoinDenied { request_id: request_id.to_string() })])
    }

    /// An owner removes a device, or any device removes itself. The last
    /// owner can only remove itself, and only when no other device is
    /// paired: the camera is then unowned and back in setup mode.
    pub fn revoke(&mut self, me: &str, device_id: &str) -> Result<Vec<Action>> {
        if me != device_id {
            self.owner(me)?;
        }
        let d = self.find(device_id).cloned().ok_or_else(|| Error::Denied("no such device".into()))?;
        let leaving_alone = me == device_id && self.devices.len() == 1;
        if d.role == DeviceRole::Owner && self.owners().count() == 1 && !leaving_alone {
            return Err(Error::Denied("can't remove the only owner while other devices are paired: make one of them an owner or remove them first".into()));
        }
        self.devices.retain(|x| x.info.id != device_id);
        // Tell the device before publishing: the hub closes a socket as soon
        // as its device leaves the registry, and the phone forgets the camera
        // only on this sealed message (never on a relay refusal).
        let mut actions = vec![Action::Revoked(device_id.to_string()), Self::reply(device_id, &d.info, SealedMsg::Revoked)];
        actions.extend(self.save_and_publish());
        log::info!("trust: {me} removed {} ({device_id})", d.info.name);
        Ok(actions)
    }

    fn save_and_publish(&mut self) -> Vec<Action> {
        if let Some(path) = &self.path {
            let text = serde_json::to_vec_pretty(&Stored { devices: self.devices.clone() }).expect("serializes");
            if let Err(e) = write_private(path, &text) {
                log::error!("trust: saving the device registry: {e}");
            }
        }
        vec![Action::Publish(self.hub_devices())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sealed::{open_from, seal_msg};
    use wb_proto::HubMsg;

    struct Phone {
        id: Identity,
        name: &'static str,
    }

    impl Phone {
        fn new(name: &'static str) -> Self {
            Self { id: Identity::generate(), name }
        }
        fn info(&self) -> DeviceInfo {
            DeviceInfo {
                id: self.id.id(),
                name: self.name.into(),
                model: "iPhone18,1".into(),
                sig_pub: b64u(self.id.sig_pub()),
                kem_pub: b64u(self.id.kem_pub()),
            }
        }
        fn send(&self, cam: &Trust, msg: SealedMsg) -> (String, String) {
            let HubMsg::Sealed { enc, ct } = seal_msg(&self.id, &cam.identity.id(), cam.identity.kem_pub(), msg, 1).unwrap() else {
                unreachable!()
            };
            (enc, ct)
        }
        fn send_at(&self, cam: &Trust, msg: SealedMsg, ts: u64) -> (String, String) {
            let HubMsg::Sealed { enc, ct } = seal_msg(&self.id, &cam.identity.id(), cam.identity.kem_pub(), msg, ts).unwrap() else {
                unreachable!()
            };
            (enc, ct)
        }
        /// Messages in `actions` addressed to this phone, opened and verified.
        fn inbox(&self, cam: &Trust, actions: &[Action]) -> Vec<SealedMsg> {
            actions
                .iter()
                .filter_map(|a| match a {
                    Action::Send { to_id, to_kem_pub, msg, .. } if *to_id == self.id.id() => {
                        // Seal for real and open, to exercise the whole path.
                        let HubMsg::Sealed { enc, ct } = seal_msg(&cam.identity, to_id, to_kem_pub, msg.clone(), 1).unwrap() else {
                            unreachable!()
                        };
                        Some(open_from(&self.id, cam.identity.sig_pub(), &enc, &ct).unwrap().msg)
                    }
                    _ => None,
                })
                .collect()
        }
    }

    fn handled(r: Result<Incoming>) -> Vec<Action> {
        match r.unwrap() {
            Incoming::Handled(a) => a,
            other => panic!("expected handled, got {other:?}"),
        }
    }

    const SECRET: &str = "AwMDAwMDAwMDAwMDAwMDAw";

    /// Read a setup code, then the phone claims the camera with it.
    fn setup_by(cam: &mut Trust, phone: &Phone, now: u64) -> Vec<Action> {
        cam.start_setup(SECRET.into()).unwrap();
        let (to, hello) = cam.setup_hello().unwrap();
        assert_eq!(to, format!("rv:{}", crate::setup::rendezvous(SECRET).unwrap()));
        assert_eq!(crate::setup::open_hello(SECRET, &hello).unwrap(), cam.camera_info());
        let (enc, ct) = phone.send(cam, SealedMsg::Claim { secret: SECRET.into(), device: phone.info() });
        handled(cam.receive("g-setup", &enc, &ct, now))
    }

    fn paired_owner() -> (Trust, Phone) {
        let mut cam = Trust::new(Identity::generate(), "Camera", None).unwrap();
        cam.set_hub_id("pan");
        let owner = Phone::new("owner");
        let a = setup_by(&mut cam, &owner, 1000);
        assert!(a.iter().any(|x| matches!(x, Action::Publish(d) if d.len() == 1)));
        assert!(matches!(&owner.inbox(&cam, &a)[..], [SealedMsg::Paired { role: DeviceRole::Owner, .. }]));
        (cam, owner)
    }

    #[test]
    fn guests_are_expected_only_with_something_open() {
        let mut cam = Trust::new(Identity::generate(), "Camera", None).unwrap();
        assert!(!cam.accepting_guests(0));
        cam.start_setup(SECRET.into()).unwrap();
        assert!(cam.accepting_guests(0), "a read setup code waits for its claim");
        let (mut cam, owner) = paired_owner();
        assert!(!cam.accepting_guests(2000), "set up, nothing open");
        cam.create_invite(&owner.id.id(), 2000).unwrap();
        assert!(cam.accepting_guests(2000));
        assert!(!cam.accepting_guests(2000 + INVITE_TTL_MS), "the invite expired");
    }

    #[test]
    fn a_removed_device_is_told_before_the_hub_drops_it() {
        let (mut cam, owner) = paired_owner();
        let (secret, _) = cam.create_invite(&owner.id.id(), 2000).unwrap();
        let member = Phone::new("member");
        let (enc, ct) = member.send(&cam, SealedMsg::Join { secret, device: member.info() });
        let a = handled(cam.receive("g-m", &enc, &ct, 2000));
        let SealedMsg::JoinPending { request_id, .. } = &member.inbox(&cam, &a)[0] else { panic!() };
        cam.approve(&owner.id.id(), request_id, false, 2000).unwrap();
        let a = cam.revoke(&owner.id.id(), &member.id.id()).unwrap();
        let told = a.iter().position(|x| matches!(x, Action::Send { msg: SealedMsg::Revoked, .. })).unwrap();
        let published = a.iter().position(|x| matches!(x, Action::Publish(_))).unwrap();
        assert!(told < published, "{a:?}");
    }

    #[test]
    fn setup_makes_an_owner_and_stops_hellos() {
        let (mut cam, owner) = paired_owner();
        assert_eq!(cam.role(&owner.id.id()), Some(DeviceRole::Owner));
        assert!(cam.setup_hello().is_none());
    }

    #[test]
    fn claims_need_the_secret_the_camera_read() {
        let mut cam = Trust::new(Identity::generate(), "Camera", None).unwrap();
        let p = Phone::new("p");
        // Not in setup at all.
        let (enc, ct) = p.send(&cam, SealedMsg::Claim { secret: SECRET.into(), device: p.info() });
        let a = handled(cam.receive("g", &enc, &ct, 0));
        assert!(matches!(&p.inbox(&cam, &a)[..], [SealedMsg::Error { .. }]));
        // Another code.
        cam.start_setup("BAQEBAQEBAQEBAQEBAQEBA".into()).unwrap();
        let (enc, ct) = p.send(&cam, SealedMsg::Claim { secret: SECRET.into(), device: p.info() });
        let a = handled(cam.receive("g", &enc, &ct, 0));
        assert!(matches!(&p.inbox(&cam, &a)[..], [SealedMsg::Error { .. }]));
        assert!(!cam.has_owner());
    }

    #[test]
    fn a_restart_does_not_extend_setup() {
        let dir = std::env::temp_dir().join(format!("wb-trust-setup-{}", b64u(&crate::random::<6>())));
        let registry = dir.join("devices.json");
        let id = || Identity::load_or_create(&dir.join("identity.json")).unwrap().0;
        let mut cam = Trust::new(id(), "Camera", Some(registry.clone())).unwrap();
        cam.start_setup(SECRET.into()).unwrap();
        for _ in 0..30 {
            cam.setup_hello().unwrap();
        }
        let mut again = Trust::new(id(), "Camera", Some(registry)).unwrap();
        assert!(again.setup_pending());
        let left = std::iter::from_fn(|| again.setup_hello()).count();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left as u32, SETUP_HELLOS - 30);
    }

    #[test]
    fn old_boxes_cannot_be_replayed_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("wb-trust-replay-{}", b64u(&crate::random::<6>())));
        let registry = dir.join("devices.json");
        let id = || Identity::load_or_create(&dir.join("identity.json")).unwrap().0;
        let mut cam = Trust::new(id(), "Camera", Some(registry.clone())).unwrap();
        let owner = Phone::new("owner");
        setup_by(&mut cam, &owner, 1000);
        let offer = || SealedMsg::Offer { session: "s".into(), sdp: "v=0".into(), standby: false };
        let t0 = 1_800_000_000_000;
        let recorded = owner.send_at(&cam, offer(), t0);
        assert!(matches!(cam.receive(&owner.id.id(), &recorded.0, &recorded.1, 0), Ok(Incoming::Device { .. })));
        // Later traffic moves the newest time on (and saves it).
        let later = owner.send_at(&cam, offer(), t0 + 20 * 60 * 1000);
        assert!(cam.receive(&owner.id.id(), &later.0, &later.1, 0).is_ok());
        // A bit out of order is fine.
        let late = owner.send_at(&cam, offer(), t0 + 15 * 60 * 1000);
        assert!(cam.receive(&owner.id.id(), &late.0, &late.1, 0).is_ok());
        // Restart: the nonce memory is gone, but the old box is still refused.
        let mut again = Trust::new(id(), "Camera", Some(registry)).unwrap();
        let r = again.receive(&owner.id.id(), &recorded.0, &recorded.1, 0);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r.unwrap_err(), Error::Replay);
    }

    #[test]
    fn hellos_give_up() {
        let mut cam = Trust::new(Identity::generate(), "Camera", None).unwrap();
        cam.start_setup(SECRET.into()).unwrap();
        let n = std::iter::from_fn(|| cam.setup_hello()).count();
        assert_eq!(n as u32, SETUP_HELLOS);
    }

    #[test]
    fn setup_again_replaces_everyone() {
        let (mut cam, owner) = paired_owner();
        let (invite, _) = cam.create_invite(&owner.id.id(), 0).unwrap();
        let next = Phone::new("next");
        let a = setup_by(&mut cam, &next, 5);
        assert!(a.contains(&Action::Revoked(owner.id.id())));
        assert_eq!(owner.inbox(&cam, &a), vec![SealedMsg::Revoked]);
        assert_eq!(cam.role(&next.id.id()), Some(DeviceRole::Owner));
        assert_eq!(cam.role(&owner.id.id()), None);
        let p = Phone::new("p");
        let (enc, ct) = p.send(&cam, SealedMsg::Join { secret: invite, device: p.info() });
        let a = handled(cam.receive("g", &enc, &ct, 6));
        assert!(matches!(&p.inbox(&cam, &a)[..], [SealedMsg::Error { .. }]));
    }

    #[test]
    fn strangers_and_replays_are_rejected() {
        let (mut cam, owner) = paired_owner();
        let stranger = Phone::new("s");
        let (enc, ct) = stranger.send(&cam, SealedMsg::Offer { session: "s".into(), sdp: "v=0".into(), standby: false });
        assert!(matches!(cam.receive("x", &enc, &ct, 0), Err(Error::Rejected(_))));

        let (enc, ct) = owner.send(&cam, SealedMsg::Offer { session: "s".into(), sdp: "v=0".into(), standby: false });
        assert!(matches!(cam.receive("x", &enc, &ct, 0).unwrap(), Incoming::Device { .. }));
        assert_eq!(cam.receive("x", &enc, &ct, 0).unwrap_err(), Error::Replay);
    }

    #[test]
    fn join_flow_with_owner_approval() {
        let (mut cam, owner) = paired_owner();
        let o = owner.id.id();
        let (invite, _) = cam.create_invite(&o, 0).unwrap();

        let ipad = Phone::new("iPad");
        let (enc, ct) = ipad.send(&cam, SealedMsg::Join { secret: invite.clone(), device: ipad.info() });
        let a = handled(cam.receive("g-2", &enc, &ct, 10));
        let inbox = ipad.inbox(&cam, &a);
        let [SealedMsg::JoinPending { request_id, safety }] = &inbox[..] else { panic!("{a:?}") };
        assert_eq!(*safety, safety_code(cam.identity.sig_pub(), ipad.id.sig_pub()));
        assert!(matches!(&owner.inbox(&cam, &a)[..], [SealedMsg::JoinRequest { .. }]));
        assert!(a.iter().any(|x| matches!(x, Action::JoinRequested(_))));

        // The invite is single use.
        let other = Phone::new("other");
        let (enc, ct) = other.send(&cam, SealedMsg::Join { secret: invite, device: other.info() });
        let a = handled(cam.receive("g-3", &enc, &ct, 10));
        assert!(matches!(&other.inbox(&cam, &a)[..], [SealedMsg::Error { .. }]));

        // A pending device can't connect yet, and a member can't approve.
        assert_eq!(cam.role(&ipad.id.id()), None);
        let a = cam.approve(&o, request_id, false, 20).unwrap();
        assert!(matches!(&ipad.inbox(&cam, &a)[..], [SealedMsg::Paired { role: DeviceRole::Member, .. }]));
        assert_eq!(cam.role(&ipad.id.id()), Some(DeviceRole::Member));
        assert!(cam.create_invite(&ipad.id.id(), 30).is_err());

        // Retrying join once approved just answers paired.
        let (enc, ct) = ipad.send(&cam, SealedMsg::Join { secret: "x".into(), device: ipad.info() });
        let a = handled(cam.receive("g-4", &enc, &ct, 40));
        assert!(matches!(&ipad.inbox(&cam, &a)[..], [SealedMsg::Paired { .. }]));
    }

    #[test]
    fn join_retry_while_pending_and_expiry() {
        let (mut cam, owner) = paired_owner();
        let (invite, _) = cam.create_invite(&owner.id.id(), 0).unwrap();
        let p = Phone::new("p");
        let (enc, ct) = p.send(&cam, SealedMsg::Join { secret: invite.clone(), device: p.info() });
        handled(cam.receive("g-1", &enc, &ct, 0));
        let (enc, ct) = p.send(&cam, SealedMsg::Join { secret: invite, device: p.info() });
        let a = handled(cam.receive("g-2", &enc, &ct, 5));
        let [Action::Send { hub_id, msg: SealedMsg::JoinPending { request_id, .. }, .. }] = &a[..] else { panic!("{a:?}") };
        assert_eq!(hub_id, "g-2");
        let rid = request_id.clone();
        assert!(cam.approve(&owner.id.id(), &rid, false, PENDING_TTL_MS + 1).is_err());
    }

    #[test]
    fn deny_and_revoke() {
        let (mut cam, owner) = paired_owner();
        let o = owner.id.id();
        let (invite, _) = cam.create_invite(&o, 0).unwrap();
        let p = Phone::new("p");
        let (enc, ct) = p.send(&cam, SealedMsg::Join { secret: invite, device: p.info() });
        let a = handled(cam.receive("g", &enc, &ct, 0));
        let [SealedMsg::JoinPending { request_id, .. }] = &p.inbox(&cam, &a)[..] else { panic!() };
        let a = cam.deny(&o, &request_id.clone(), 1).unwrap();
        assert!(matches!(&p.inbox(&cam, &a)[..], [SealedMsg::JoinDenied { .. }]));

        let (invite, _) = cam.create_invite(&o, 0).unwrap();
        let (enc, ct) = p.send(&cam, SealedMsg::Join { secret: invite, device: p.info() });
        let a = handled(cam.receive("g", &enc, &ct, 0));
        let [SealedMsg::JoinPending { request_id, .. }] = &p.inbox(&cam, &a)[..] else { panic!() };
        cam.approve(&o, &request_id.clone(), false, 1).unwrap();
        assert!(cam.revoke(&o, &o).is_err(), "the only owner stays while a member is paired");
        assert!(cam.revoke(&p.id.id(), &o).is_err(), "members can't remove others");
        let a = cam.revoke(&o, &p.id.id()).unwrap();
        assert!(a.contains(&Action::Revoked(p.id.id())));
        assert_eq!(p.inbox(&cam, &a), vec![SealedMsg::Revoked]);
        assert_eq!(cam.hub_devices().len(), 1);

        // Alone, the owner can leave: the camera is unowned (setup mode).
        let a = cam.revoke(&o, &o).unwrap();
        assert!(a.contains(&Action::Revoked(o.clone())));
        assert!(!cam.has_owner());
        assert!(cam.hub_devices().is_empty());
    }

    #[test]
    fn rename() {
        let (mut cam, _owner) = paired_owner();
        cam.set_name("Front Door");
        assert_eq!(cam.name(), "Front Door");
        assert_eq!(cam.camera_info().name, "Front Door");
    }

    #[test]
    fn registry_and_setup_persist() {
        let dir = std::env::temp_dir().join(format!("wbtrust-{}", b64u(&crate::random::<6>())));
        let path = dir.join("devices.json");
        let identity = Identity::generate();
        let (s, k) = identity.secrets();
        let mut cam = Trust::new(identity, "Camera", Some(path.clone())).unwrap();
        // Read a code, then reboot onto new Wi-Fi: still saying hello afterwards.
        cam.start_setup(SECRET.into()).unwrap();
        let mut again = Trust::new(Identity::from_secrets(&s, &k).unwrap(), "Camera", Some(path.clone())).unwrap();
        assert!(again.setup_hello().is_some());
        let owner = Phone::new("owner");
        setup_by(&mut again, &owner, 0);
        let third = Trust::new(Identity::from_secrets(&s, &k).unwrap(), "Camera", Some(path)).unwrap();
        assert_eq!(third.role(&owner.id.id()), Some(DeviceRole::Owner));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
