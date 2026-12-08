//! # whitebox wire protocol, v2
//!
//! One source of truth for every message between the camera (`whiteboxd`),
//! the cloud hub (Cloudflare Worker + Durable Object) and viewers (the PWA).
//! TypeScript types are generated from these definitions
//! (`cargo xtask proto`), and `proto/fixtures/*.json` are golden messages
//! checked by both the Rust and TypeScript sides.
//!
//! ## Layers
//! * **Hub frames** ([`HubFrame`]) over the WebSocket to the hub: link
//!   (hello / welcome / ping / pong / cameras / error), the camera's device
//!   registry ([`HubMsg::Devices`]), [`HubMsg::Sealed`] boxes, and push
//!   alerts the camera asks the hub to send ([`HubMsg::Push`]).
//! * **Sealed messages** ([`SealedBody`] / [`SealedMsg`]) inside a sealed box:
//!   encrypted to the recipient and signed by the sender (HPKE + ECDSA P-256,
//!   see `docs/security.md` and the `wb-trust` crate). Signaling (offer /
//!   answer / hangup), pairing, joining and events travel only this way, so
//!   the hub can neither read nor forge them. Setup itself happens offline:
//!   the camera reads a QR code the phone shows it (docs/security.md).
//! * **Control frames** ([`ControlFrame`]) over the WebRTC data channel
//!   `"control"`, end to end between a paired device and the camera (DTLS,
//!   whose fingerprints the sealed SDP authenticates).
//!
//! ## Versioning rules
//! * v2 replaced v1's plaintext signaling with sealed boxes (breaking).
//! * The WebSocket subprotocol is [`SUBPROTOCOL`] (`whitebox.v2`); the hub
//!   refuses clients that don't offer it. Every frame also carries `v`.
//! * Within a major version, changes are **additive only**: new optional
//!   fields (`#[serde(default)]`) and new message types. Receivers ignore
//!   unknown fields and map unknown types to `Unknown`, so old peers keep
//!   working. Breaking changes bump [`VERSION`] and the subprotocol.
//! * Requests carry an `id`; the matching `ack` / response echoes it.
//! * Envelope field names (`v`, `id`, `to`, `from`, `type`) are reserved:
//!   message payloads must not reuse them (they are flattened together).
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 2;
pub const SUBPROTOCOL: &str = "whitebox.v2";
/// Data channel label for [`ControlFrame`]s.
pub const CONTROL_CHANNEL: &str = "control";
/// Data channel label for recording thumbnails (binary, camera → device;
/// see [`ThumbReply`]). Asked for with [`ControlMsg::Thumbs`].
pub const THUMBS_CHANNEL: &str = "thumbs";

#[cfg(feature = "ts")]
use ts_rs::TS;

// ─────────────────────────────── hub ───────────────────────────────

/// A frame on the hub WebSocket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct HubFrame {
    /// Protocol version of the sender.
    pub v: u16,
    /// Correlation id for request/response pairs (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    /// Destination hub id: the camera (from a device or guest), or one device
    /// or guest (from the camera). Omitted for messages addressed to the hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Sender hub id. **Set by the hub**; anything a client puts here is overwritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(flatten)]
    pub msg: HubMsg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubMsg {
    // link
    /// First frame from every client.
    Hello {
        role: Role,
        /// e.g. `whiteboxd/0.1.0`, `pwa/0.1.0`.
        client: String,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    /// Hub → client after a valid hello.
    Welcome {
        /// The id other peers use to address this connection. (Not `id`:
        /// that name is the envelope's correlation id.)
        peer_id: String,
        server: String,
        /// Deployment version of the hub that accepted this socket. Clients
        /// compare it with `GET /api/version`: during a deploy, existing
        /// sockets can stay on the old version while new ones reach the new
        /// one (split brain); a mismatch means reconnect. (Added in v1, optional.)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        build: Option<String>,
    },
    /// Keepalive. The hub answers at the edge without waking (hibernation
    /// auto-response), so the exact serialisation matters: see [`PING_TEXT`].
    Ping,
    Pong,
    /// Hub → viewers: camera presence (sent on connect and on every change).
    Cameras { cameras: Vec<CameraPresence> },

    /// A hub-level error (e.g. `camera_offline`, `unauthorized`). Errors
    /// from the camera itself travel sealed ([`SealedMsg::Error`]).
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        code: ErrorCode,
        message: String,
    },

    /// A sealed box, routed by the hub, opaque to it (see `docs/security.md`).
    Sealed {
        /// HPKE encapsulated key (b64u, 65 bytes).
        enc: String,
        /// HPKE ciphertext of `signature ‖ body` (b64u).
        ct: String,
    },

    /// Camera → hub: the devices allowed to open a device socket. The hub
    /// closes the sockets of devices no longer listed.
    Devices { devices: Vec<HubDevice> },

    /// Setup: camera → the phone waiting at `to: "rv:<rendezvous>"`. The
    /// camera's info, sealed with a key derived from the setup code's secret
    /// (see wb-trust setup.rs).
    SetupHello { hello: String },

    /// Camera → hub: whether the camera is waiting for a guest (it read a
    /// setup code, or an invite or a join request is open). While it isn't,
    /// the hub refuses guests that aren't at a setup rendezvous and drops
    /// guests' sealed boxes, so strangers can't make the camera open them.
    Guests { open: bool },

    /// Camera → hub: send an alert through Apple push to the paired device
    /// `to`. `payload` is a [`PushNote`] sealed with that device's push key
    /// (wb-trust push.rs): the hub and Apple see only that *a* push went to
    /// this phone. The hub refuses devices not in the camera's registry.
    Push {
        /// APNs device token (hex).
        token: String,
        env: PushEnv,
        /// The camera's key id: the phone picks the key to open `payload` with.
        camera: String,
        payload: String,
    },
    /// Hub → camera: Apple refused a push. `gone` means the token is dead
    /// (the app was deleted, or it registered again): forget it.
    PushFailed {
        device: String,
        status: u16,
        reason: String,
        #[serde(default)]
        gone: bool,
    },

    /// Hub → camera: a paired device says whether it is at home (its
    /// geofence). `blob` is sealed with a key derived from the device's push
    /// key for this camera (wb-trust push.rs), so the hub can't read or forge
    /// it. Phones send it over plain HTTPS (`POST /api/presence`) because a
    /// locked phone can't use its Secure Enclave keys; the hub keeps the
    /// latest per device and repeats it when the camera connects.
    Presence { device: String, blob: String },

    /// Camera → hub: the picture for the push alerts about to go out, sealed
    /// with a key only those alerts carry (wb-trust push.rs). The hub keeps it
    /// a few minutes for `GET /api/alert-image?camera=&id=`; it can't open it.
    /// `image` is its id (16 random bytes, b64u), `blob` the sealed picture (b64u).
    AlertImage { image: String, blob: String },

    /// A message type this build doesn't know (newer peer). Ignore it.
    #[serde(other)]
    Unknown,
}

/// The exact keepalive texts (`{"v":2,"type":"ping"}` / `pong`), registered
/// with the Durable Object as a hibernation auto-response pair.
pub const PING_TEXT: &str = r#"{"v":2,"type":"ping"}"#;
pub const PONG_TEXT: &str = r#"{"v":2,"type":"pong"}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Camera,
    /// A paired device (iPhone), authenticated by its signing key.
    Device,
    /// An unpaired device that is pairing or asking to join.
    Guest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct CameraPresence {
    pub id: String,
    pub online: bool,
    /// Client string from the camera's hello, when online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    Unauthorized,
    UnsupportedVersion,
    CameraOffline,
    Busy,
    NotFound,
    Unavailable,
    Internal,
    /// An error code this build doesn't know.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CameraEvent {
    MotionStarted {
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        at_ms: u64,
    },
    MotionEnded {
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        start_ms: u64,
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        end_ms: u64,
        peak_permille: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<DetectClass>,
    },
    #[serde(other)]
    Unknown,
}

// ───────────────────────────── sealed ─────────────────────────────

/// The registry entry the camera publishes to the hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct HubDevice {
    pub id: String,
    /// X9.63 uncompressed P-256 point, b64u.
    pub sig_pub: String,
}

/// The signed, encrypted body of a sealed box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct SealedBody {
    /// Sender key id.
    pub from: String,
    /// Recipient key id.
    pub to: String,
    /// Sender wall clock, ms (informational).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub ts: u64,
    /// 16 random bytes, b64u (replay detection).
    pub n: String,
    pub msg: SealedMsg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SealedMsg {
    // device → camera
    Offer {
        session: String,
        sdp: String,
        /// Connect ICE/DTLS/SCTP without starting live media yet. The viewer
        /// starts video/audio with [`ControlMsg::Live`] (or `Play`) and pauses
        /// it again with [`ControlMsg::Standby`]. Absent/false: live at once.
        #[serde(default, skip_serializing_if = "is_false")]
        standby: bool,
    },
    Hangup { session: String },
    /// Setup: claim the camera with the secret from the setup code it read.
    Claim { secret: String, device: DeviceInfo },
    /// Ask to join, with the secret from an owner's invite.
    Join { secret: String, device: DeviceInfo },

    // camera → device
    Answer { session: String, sdp: String },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        code: ErrorCode,
        message: String,
    },
    /// Setup or a join finished: the device is registered.
    Paired { camera: CameraInfo, role: DeviceRole },
    JoinPending { request_id: String, safety: String },
    JoinDenied { request_id: String },
    /// To owners: someone asks to join.
    JoinRequest { request: PendingJoin },
    Event { event: CameraEvent },
    /// This device was removed from the camera.
    Revoked,

    // device → camera: alerts
    /// Where and when to send this device push alerts. Sent again whenever
    /// the phone connects; replaces the previous settings. (Whether the phone
    /// is home arrives as [`HubMsg::Presence`]: a locked phone can't seal.)
    Notify { settings: NotifySettings },

    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct DeviceInfo {
    /// Key id of `sig_pub`.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub model: String,
    pub sig_pub: String,
    pub kem_pub: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct CameraInfo {
    /// Key id of `sig_pub`.
    pub id: String,
    /// The camera's id on the hub.
    pub hub_id: String,
    pub name: String,
    pub sig_pub: String,
    pub kem_pub: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    /// Can invite, approve and revoke devices.
    Owner,
    /// Can watch and control.
    Member,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct PendingJoin {
    pub request_id: String,
    pub device: DeviceInfo,
    /// 8-digit safety code both phones show.
    pub safety: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub requested_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct DeviceSummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub model: String,
    pub role: DeviceRole,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub added_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<String>,
}

/// A device's push alert settings, sealed to the camera.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct NotifySettings {
    /// APNs device token (hex); empty: no pushes.
    pub token: String,
    pub env: PushEnv,
    /// 32 random bytes (b64u) the phone made for this camera: the camera
    /// seals each [`PushNote`] with it (AES-256-GCM), and only the phone's
    /// notification extension can open it.
    pub key: String,
    pub mode: NotifyMode,
    /// Include a picture in alerts (sealed; fetched from the relay by the
    /// notification extension). Absent from older apps: on.
    #[serde(default = "yes")]
    pub images: bool,
    /// Object classes to alert on (e.g. `[Person, Pet]`). Empty (or absent
    /// from older apps): alert on any motion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub classes: Vec<DetectClass>,
}

fn yes() -> bool {
    true
}

/// Which APNs gateway a token belongs to (development builds use the sandbox).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PushEnv {
    Sandbox,
    Production,
}

/// When a device wants motion alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NotifyMode {
    /// Never.
    Off,
    /// Every time.
    Always,
    /// Unless this device is home.
    Away,
    /// Unless any paired device is home.
    #[default]
    EveryoneAway,
    #[serde(other)]
    Unknown,
}

/// What a [`HubMsg::Presence`] blob says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct PresenceNote {
    pub home: bool,
    /// The phone's clock (ms): the camera keeps only newer reports.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub ts: u64,
}

/// What a push alert says, sealed with the device's push key; the phone's
/// notification extension opens it and writes the alert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct PushNote {
    /// The camera's key id.
    pub camera: String,
    /// The camera's name.
    pub name: String,
    pub kind: PushKind,
    /// Camera clock.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at_ms: u64,
    /// The alert's picture, kept by the relay ([`HubMsg::AlertImage`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub img: Option<AlertImageRef>,
    /// Detected object classes for this alert (empty: generic motion).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<DetectClass>,
}

/// Where an alert's picture is and the key that opens it. Only inside a
/// sealed [`PushNote`]: a phone that isn't alerted never learns the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct AlertImageRef {
    /// The relay's name for the blob (16 random bytes, b64u).
    pub id: String,
    /// 32 random bytes (b64u), made for this one picture.
    pub key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PushKind {
    Motion,
    #[serde(other)]
    Unknown,
}

/// Coarse object class detected on the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DetectClass {
    Person,
    Pet,
    Vehicle,
    #[serde(other)]
    Unknown,
}

impl DetectClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Pet => "pet",
            Self::Vehicle => "vehicle",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse_known(s: &str) -> Option<Self> {
        match s {
            "person" => Some(Self::Person),
            "pet" => Some(Self::Pet),
            "vehicle" => Some(Self::Vehicle),
            _ => None,
        }
    }
}

// ───────────────────────────── control ─────────────────────────────

/// A frame on the WebRTC `control` data channel (device ↔ camera).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct ControlFrame {
    pub v: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    #[serde(flatten)]
    pub msg: ControlMsg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMsg {
    // viewer → camera requests (answered with `ack` or a typed response, same id)
    /// Relative pan/tilt in motor steps (+pan right, +tilt up).
    Ptz { pan: i32, tilt: i32 },
    PtzStop,
    Night { mode: NightMode },
    GetState,
    /// Recorded spans and motion bookmarks between two wall times (ms).
    ListRecordings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        from_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        to_ms: Option<u64>,
    },
    /// Switch this viewer's recorded track pair to playback from `start_ms`.
    Play {
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        start_ms: u64,
        #[serde(default = "one")]
        speed: f32,
    },
    Pause,
    Resume,
    SetSpeed { speed: f32 },
    /// Stop playback (or leave standby) and start live video/audio.
    Live,
    /// Pause live/playback media while keeping the WebRTC peer and control
    /// channel open (e.g. while browsing the camera list).
    Standby,
    /// Paired devices and pending join requests (answered with `devices`).
    ListDevices,
    /// Owner only: a one-time invite for another device (answered with `invite`).
    CreateInvite,
    /// Owner only: let a pending device in.
    ApproveJoin {
        request_id: String,
        /// Make it an owner too (default: member).
        #[serde(default)]
        owner: bool,
    },
    /// Owner only.
    DenyJoin { request_id: String },
    /// Owner only; the last owner cannot be revoked.
    RevokeDevice { device_id: String },
    /// Turn motion tracking (the camera turns to follow what moves) on or
    /// off. Kept across restarts. Unavailable on a camera without PTZ.
    SetTracking { on: bool },
    /// Privacy mode on or off. While on, the camera sends no live video or
    /// sound, records nothing, detects no motion (no alerts), takes no
    /// pictures, keeps its night lights off, and turns its lens down into its
    /// base. Recordings made before stay viewable. Kept across restarts.
    /// Every connected viewer is told with [`ControlMsg::Privacy`].
    SetPrivacy { on: bool },
    /// Owner only: developer mode. On, the camera's SSH server runs and
    /// accepts `root` with `password` (required, [`DEV_PASSWORD_MIN`] to
    /// [`DEV_PASSWORD_MAX`] characters, no `:` or control characters); off,
    /// root has no password and the SSH server stops. Kept across restarts.
    /// The app asks for Face ID before sending either. Never log this message.
    SetDevMode {
        on: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
    /// Owner only: the camera's name, as every device shows it (see
    /// [`check_camera_name`]). Kept across restarts; every connected viewer
    /// is told with [`ControlMsg::Name`].
    SetName { name: String },
    /// Owner only: check GitHub Releases for a signed firmware update
    /// (answered with [`ControlMsg::UpdateInfo`]).
    CheckUpdate,
    /// Owner only: download, verify, flash and reboot into a signed GitHub
    /// Release (`tag`, or the latest release when omitted). Acknowledged once
    /// started; progress follows as [`ControlMsg::OtaProgress`] to every viewer.
    StartUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
    },
    /// Recording thumbnails near these wall times (ms; at most
    /// [`MAX_THUMBS`]). Acknowledged at once; one [`ThumbReply`] per time then
    /// follows on the `thumbs` data channel, in order. A newer request from
    /// the same viewer cancels what is left of an older one. Times with no
    /// thumbnail within `tolerance_ms` (at most [`MAX_THUMB_TOLERANCE_MS`])
    /// get a reply with no picture.
    Thumbs {
        req: u32,
        #[cfg_attr(feature = "ts", ts(type = "number[]"))]
        times_ms: Vec<u64>,
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        tolerance_ms: u64,
    },
    /// Owner only: update smart local retention and E2E cloud storage settings.
    /// Kept across restarts; pushed to every viewer via [`ControlMsg::StorageConfig`].
    SetStorageConfig { config: StorageConfig },
    /// Query current local SD and E2E cloud storage usage (answered with
    /// [`ControlMsg::StorageStats`]).
    GetStorageStats,
    /// Pin or unpin a recorded segment by `start_ms` so smart retention protects it.
    PinSegment {
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        start_ms: u64,
        pinned: bool,
    },

    // camera → viewer
    Ack {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<ErrorCode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    State { state: CameraState },
    Recordings {
        spans: Vec<RecordingSpan>,
        motion: Vec<MotionSpan>,
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        now_ms: u64,
    },
    /// Sent about once a second while playing.
    Playback {
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        position_ms: u64,
        speed: f32,
        paused: bool,
    },
    PlaybackEnded,
    Motion { active: bool },
    /// Privacy mode changed (pushed to every connected viewer).
    Privacy { on: bool },
    /// The camera was renamed (pushed to every connected viewer).
    Name { name: String },
    /// Where things are moving, for drawing boxes over the live picture.
    /// Pushed a few times a second while motion is active and something
    /// moved; an empty list clears the boxes. Largest first.
    MotionBoxes { boxes: Vec<MotionBox> },
    /// Pushed to every viewer whenever the counts change: connected streams
    /// watching live, and watching a recording. Includes the receiver.
    Viewers { live: u8, playback: u8 },
    Devices {
        devices: Vec<DeviceSummary>,
        /// Empty unless the receiver is an owner.
        pending: Vec<PendingJoin>,
        /// The receiver's own device id.
        you: String,
    },
    Invite {
        secret: String,
        /// Camera clock.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        expires_ms: u64,
    },
    /// Pushed to connected owners when a device asks to join.
    JoinRequest { request: PendingJoin },
    /// Answer to [`ControlMsg::CheckUpdate`].
    UpdateInfo {
        current: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        available: Option<OtaRelease>,
        up_to_date: bool,
    },
    /// Pushed to every connected viewer as an OTA update progresses.
    OtaProgress { status: OtaStatus },
    /// Pushed to every connected viewer when storage/cloud settings change.
    StorageConfig { config: StorageConfig },
    /// Answer to [`ControlMsg::GetStorageStats`].
    StorageStats { stats: StorageStats },

    #[serde(other)]
    Unknown,
}

fn one() -> f32 {
    1.0
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NightMode {
    Day,
    Night,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct CameraState {
    /// Firmware/app version, e.g. `whiteboxd 0.1.0`.
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night: Option<NightMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ptz: Option<PtzState>,
    #[serde(default)]
    pub recording: bool,
    #[serde(default)]
    pub talkback: bool,
    /// Viewers with a connected stream (live or playback).
    #[serde(default)]
    pub viewers: u8,
    /// Of `viewers`, how many are watching a recording rather than live.
    #[serde(default)]
    pub playback_viewers: u8,
    /// Motion tracking on or off; absent if the camera can't track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracking: Option<bool>,
    /// Recordings have thumbnails ([`ControlMsg::Thumbs`]).
    #[serde(default)]
    pub thumbnails: bool,
    /// Privacy mode is on ([`ControlMsg::SetPrivacy`]).
    #[serde(default)]
    pub privacy: bool,
    /// Developer mode is on: SSH with a password ([`ControlMsg::SetDevMode`]).
    #[serde(default)]
    pub dev_mode: bool,
    /// While developer mode is on: the camera's address on its network, for
    /// `ssh root@<address>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_address: Option<String>,
    /// The camera's name ([`ControlMsg::SetName`]); absent from older cameras.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Installed firmware version/tag (from `/etc/whitebox-version`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    /// GitHub `owner/repo` used for signed OTA updates; absent if OTA is disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ota_repo: Option<String>,
    /// Current OTA update status, when an update is running or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ota: Option<OtaStatus>,
    /// Camera supports standby WebRTC connections (`Offer.standby` / `ControlMsg::Standby`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub standby: bool,
    /// On-camera object detection (person / pet / vehicle) is active.
    #[serde(default, skip_serializing_if = "is_false")]
    pub detection: bool,
    /// Configurable smart local retention & E2E R2 cloud backup settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageConfig>,
    /// Snapshot of local SD and cloud R2 storage usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_stats: Option<StorageStats>,
}

/// Which footage the camera backs up to Cloudflare R2 (E2E encrypted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CloudMode {
    /// Cloud uploads paused.
    Off,
    /// Only motion/AI-detected segments (plus boundary context pads).
    Events,
    /// 24/7 continuous cloud backup (important events uploaded first).
    #[default]
    Continuous,
    #[serde(other)]
    Unknown,
}

fn default_true() -> bool {
    true
}
fn default_hot_window_hours() -> u32 {
    12
}
fn default_hot_reserve_pct() -> u8 {
    15
}
fn default_context_pad_secs() -> u32 {
    15
}
fn default_cloud_max_mb() -> u64 {
    10_240
}
fn default_cloud_retention_days() -> u32 {
    30
}

/// Configurable local smart retention + E2E cloud backup policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct StorageConfig {
    /// Use smart importance-based eviction locally (`false` = FIFO oldest-first).
    #[serde(default = "default_true")]
    pub smart_retention: bool,
    /// Protect the newest N hours of continuous local footage from smart pruning.
    #[serde(default = "default_hot_window_hours")]
    pub hot_window_hours: u32,
    /// Minimum % of local SD budget reserved for recent continuous footage.
    #[serde(default = "default_hot_reserve_pct")]
    pub hot_reserve_pct: u8,
    /// Pre/post-roll boundary context pad (seconds) around important events.
    #[serde(default = "default_context_pad_secs")]
    pub context_pad_secs: u32,
    /// Enable E2E encrypted backup to Cloudflare R2.
    #[serde(default)]
    pub cloud_enabled: bool,
    /// What to upload when `cloud_enabled` is true (`continuous` = 24/7, `events`, `off`).
    #[serde(default)]
    pub cloud_mode: CloudMode,
    /// Cloud storage cap for this camera in MiB (enforced by smart cloud retention + hub quota).
    #[serde(default = "default_cloud_max_mb")]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cloud_max_mb: u64,
    /// Maximum cloud age in days (`0` = unlimited, bounded only by `cloud_max_mb`).
    #[serde(default = "default_cloud_retention_days")]
    pub cloud_retention_days: u32,
    /// Use smart importance-based eviction for R2 cloud archive (`false` = FIFO).
    #[serde(default = "default_true")]
    pub cloud_smart_retention: bool,
    /// Pause background cloud uploads while live viewers are streaming to protect 2.4 GHz uplink.
    #[serde(default = "default_true")]
    pub cloud_pause_on_live: bool,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            smart_retention: default_true(),
            hot_window_hours: default_hot_window_hours(),
            hot_reserve_pct: default_hot_reserve_pct(),
            context_pad_secs: default_context_pad_secs(),
            cloud_enabled: false,
            cloud_mode: CloudMode::Continuous,
            cloud_max_mb: default_cloud_max_mb(),
            cloud_retention_days: default_cloud_retention_days(),
            cloud_smart_retention: default_true(),
            cloud_pause_on_live: default_true(),
        }
    }
}

/// Live local SD and Cloudflare R2 cloud storage usage snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct StorageStats {
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub local_used_bytes: u64,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub local_budget_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub local_free_bytes: Option<u64>,
    #[serde(default)]
    pub local_segments: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub local_oldest_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub local_newest_ms: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub local_idle_bytes: u64,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub local_motion_bytes: u64,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub local_object_bytes: u64,
    /// True when no SD card is mounted and footage is staging in a bounded RAM spool for cloud upload.
    #[serde(default, skip_serializing_if = "is_false")]
    pub local_using_spool: bool,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cloud_used_bytes: u64,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cloud_quota_bytes: u64,
    #[serde(default)]
    pub cloud_segments: u32,
    #[serde(default)]
    pub cloud_pending_uploads: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub cloud_oldest_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub cloud_newest_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub cloud_uploading: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_last_error: Option<String>,
}

/// A verified GitHub Release ready for the camera to install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct OtaRelease {
    pub tag: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// True when the camera's current rootfs partition is smaller than the
    /// release's squashfs, so it will perform a config-preserving full flash.
    #[serde(default)]
    pub layout_migration: bool,
}

/// Progress of an OTA firmware update on the camera.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum OtaStatus {
    Idle,
    Checking,
    Downloading { tag: String, percent: u8 },
    Verifying { tag: String },
    Flashing { tag: String },
    Rebooting { tag: String },
    Failed { message: String },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct PtzState {
    pub pan: i32,
    pub tilt: i32,
    pub pan_max: u32,
    pub tilt_max: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct RecordingSpan {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub start_ms: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub end_ms: u64,
}

/// A box around something moving (or a detected object), in fractions of the
/// picture (0..=1 from the left and top edges; the whole frame, before any
/// cropping to fit).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct MotionBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<DetectClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct MotionSpan {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub start_ms: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub end_ms: u64,
    pub peak_permille: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<DetectClass>,
}

// ───────────────────────────── helpers ─────────────────────────────

impl HubFrame {
    pub fn new(msg: HubMsg) -> Self {
        Self { v: VERSION, id: None, to: None, from: None, msg }
    }
    pub fn to(mut self, to: impl Into<String>) -> Self {
        self.to = Some(to.into());
        self
    }
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("HubFrame serializes")
    }
    pub fn decode(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

impl SealedBody {
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("SealedBody serializes")
    }
    pub fn decode(b: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(b)
    }
}

impl ControlFrame {
    pub fn new(msg: ControlMsg) -> Self {
        Self { v: VERSION, id: None, msg }
    }
    pub fn reply_to(id: Option<u32>, msg: ControlMsg) -> Self {
        Self { v: VERSION, id, msg }
    }
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("ControlFrame serializes")
    }
    pub fn decode(b: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(b)
    }
    pub fn ok(id: Option<u32>) -> Self {
        Self::reply_to(id, ControlMsg::Ack { ok: true, code: None, message: None })
    }
    pub fn err(id: Option<u32>, code: ErrorCode, message: impl Into<String>) -> Self {
        Self::reply_to(id, ControlMsg::Ack { ok: false, code: Some(code), message: Some(message.into()) })
    }
}

// ──────────────────────────── thumbnails ────────────────────────────

/// Most times in one [`ControlMsg::Thumbs`].
pub const MAX_THUMBS: usize = 64;

/// Length limits for the developer-mode SSH password, in characters.
pub const DEV_PASSWORD_MIN: usize = 12;
pub const DEV_PASSWORD_MAX: usize = 128;

/// Longest camera name, in characters ([`ControlMsg::SetName`]).
pub const CAMERA_NAME_MAX: usize = 32;

/// A camera name as it is kept: trimmed, 1 to [`CAMERA_NAME_MAX`]
/// characters, no control characters.
pub fn check_camera_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the name can't be empty".into());
    }
    if name.chars().count() > CAMERA_NAME_MAX {
        return Err(format!("the name can be at most {CAMERA_NAME_MAX} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("the name can't contain control characters".into());
    }
    Ok(name.to_string())
}
/// Largest `tolerance_ms` honoured (larger ones are clamped).
pub const MAX_THUMB_TOLERANCE_MS: u64 = 10 * 60 * 1000;

/// One binary message on the `thumbs` data channel, answering one time of a
/// [`ControlMsg::Thumbs`]:
/// `ver u8 (1) | status u8 (0 picture, 1 none) | flags u8 (bit0 motion) |
/// pad u8 | req u32 | asked_ms u64 | wall_ms u64 | JPEG…`, little-endian.
/// The channel is DTLS between the phone and the camera, like the video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbReply {
    pub req: u32,
    /// The time asked for.
    pub asked_ms: u64,
    /// When the picture was taken (0 with no picture).
    pub wall_ms: u64,
    /// Taken when motion started.
    pub motion: bool,
    /// The JPEG; `None`: nothing near that time.
    pub jpeg: Option<Vec<u8>>,
}

impl ThumbReply {
    pub const HEADER_LEN: usize = 24;

    pub fn encode(&self) -> Vec<u8> {
        let jpeg = self.jpeg.as_deref().unwrap_or_default();
        let mut b = Vec::with_capacity(Self::HEADER_LEN + jpeg.len());
        b.push(1);
        b.push(if self.jpeg.is_some() { 0 } else { 1 });
        b.push(self.motion as u8);
        b.push(0);
        b.extend_from_slice(&self.req.to_le_bytes());
        b.extend_from_slice(&self.asked_ms.to_le_bytes());
        b.extend_from_slice(&self.wall_ms.to_le_bytes());
        b.extend_from_slice(jpeg);
        b
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < Self::HEADER_LEN || b[0] != 1 || b[1] > 1 {
            return None;
        }
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"));
        Some(Self {
            req: u32::from_le_bytes(b[4..8].try_into().expect("4 bytes")),
            asked_ms: u64_at(8),
            wall_ms: u64_at(16),
            motion: b[2] & 1 != 0,
            jpeg: (b[1] == 0).then(|| b[Self::HEADER_LEN..].to_vec()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn ping_text_is_canonical() {
        assert_eq!(HubFrame::new(HubMsg::Ping).encode(), PING_TEXT);
        assert_eq!(HubFrame::new(HubMsg::Pong).encode(), PONG_TEXT);
    }

    #[test]
    fn unknown_types_and_fields_are_tolerated() {
        let f = HubFrame::decode(r#"{"v":2,"type":"teleport","whatever":3}"#).unwrap();
        assert_eq!(f.msg, HubMsg::Unknown);
        let f = HubFrame::decode(r#"{"v":2,"type":"sealed","enc":"e","ct":"c","future_field":true}"#).unwrap();
        assert_eq!(f.msg, HubMsg::Sealed { enc: "e".into(), ct: "c".into() });
        let b = SealedBody::decode(br#"{"from":"a","to":"b","ts":1,"n":"x","msg":{"type":"teleport"}}"#).unwrap();
        assert_eq!(b.msg, SealedMsg::Unknown);
        let c = ControlFrame::decode(br#"{"v":2,"id":7,"type":"zoom","x":2}"#).unwrap();
        assert_eq!((c.id, c.msg), (Some(7), ControlMsg::Unknown));
    }

    #[test]
    fn play_speed_defaults_to_one() {
        let c = ControlFrame::decode(br#"{"v":2,"type":"play","start_ms":5}"#).unwrap();
        assert_eq!(c.msg, ControlMsg::Play { start_ms: 5, speed: 1.0 });
        let c = ControlFrame::decode(br#"{"v":2,"type":"approve_join","request_id":"r"}"#).unwrap();
        assert_eq!(c.msg, ControlMsg::ApproveJoin { request_id: "r".into(), owner: false });
    }

    #[test]
    fn thumb_reply_round_trip() {
        let r = ThumbReply { req: 7, asked_ms: 1_764_547_200_000, wall_ms: 1_764_547_201_234, motion: true, jpeg: Some(vec![0xff, 0xd8, 1, 2]) };
        let b = r.encode();
        assert_eq!(b.len(), ThumbReply::HEADER_LEN + 4);
        assert_eq!(ThumbReply::decode(&b), Some(r));
        let none = ThumbReply { req: 1, asked_ms: 5, wall_ms: 0, motion: false, jpeg: None };
        assert_eq!(ThumbReply::decode(&none.encode()), Some(none));
        assert_eq!(ThumbReply::decode(&[1, 0, 0]), None);
        assert_eq!(ThumbReply::decode(&[9; 24]), None);
    }

    #[test]
    fn camera_names() {
        assert_eq!(check_camera_name("  Front Door ").as_deref(), Ok("Front Door"));
        assert!(check_camera_name("   ").is_err());
        assert!(check_camera_name("a\nb").is_err());
        assert!(check_camera_name(&"x".repeat(CAMERA_NAME_MAX)).is_ok());
        assert!(check_camera_name(&"x".repeat(CAMERA_NAME_MAX + 1)).is_err());
        assert!(check_camera_name(&"é".repeat(CAMERA_NAME_MAX)).is_ok());
    }

    /// Every golden fixture parses and re-serialises to the same JSON value.
    #[test]
    fn golden_fixtures_round_trip() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../proto/fixtures");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().is_file()) {
            let text = std::fs::read_to_string(e.path()).unwrap();
            let want: serde_json::Value = serde_json::from_str(&text).unwrap();
            let name = e.file_name().into_string().unwrap();
            let got = if name.starts_with("hub.") {
                serde_json::to_value(HubFrame::decode(&text).unwrap()).unwrap()
            } else if name.starts_with("sealed.") {
                serde_json::to_value(SealedBody::decode(text.as_bytes()).unwrap()).unwrap()
            } else {
                serde_json::to_value(ControlFrame::decode(text.as_bytes()).unwrap()).unwrap()
            };
            assert_eq!(got, want, "fixture {name}");
            n += 1;
        }
        assert!(n >= 10, "expected fixtures in {}", dir.display());
    }
}
