//! # whitebox wire protocol, v1
//!
//! One source of truth for every message between the camera (`whiteboxd`),
//! the cloud hub (Cloudflare Worker + Durable Object) and viewers (the PWA).
//! TypeScript types are generated from these definitions
//! (`cargo xtask proto`), and `proto/fixtures/*.json` are golden messages
//! checked by both the Rust and TypeScript sides.
//!
//! ## Layers
//! * **Hub frames** ([`HubFrame`]) over the WebSocket to the hub:
//!   link (hello / welcome / ping / pong / cameras) and signaling (offer /
//!   answer / hangup / error), plus camera → viewer events.
//! * **Control frames** ([`ControlFrame`]) over the WebRTC data channel
//!   `"control"`, end to end between viewer and camera.
//!
//! ## Versioning rules
//! * The WebSocket subprotocol is [`SUBPROTOCOL`] (`whitebox.v1`); the hub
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

pub const VERSION: u16 = 1;
pub const SUBPROTOCOL: &str = "whitebox.v1";
/// Data channel label for [`ControlFrame`]s.
pub const CONTROL_CHANNEL: &str = "control";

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
    /// Destination hub id (`"*"` from a camera = all viewers). Omitted for
    /// messages addressed to the hub itself.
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

    // signaling (viewer ↔ camera, routed by the hub)
    Offer { session: String, sdp: String },
    Answer { session: String, sdp: String },
    Hangup { session: String },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        code: ErrorCode,
        message: String,
    },

    // camera → viewers
    Event { event: CameraEvent },

    /// A message type this build doesn't know (newer peer). Ignore it.
    #[serde(other)]
    Unknown,
}

/// The exact keepalive texts (`{"v":1,"type":"ping"}` / `pong`), registered
/// with the Durable Object as a hibernation auto-response pair.
pub const PING_TEXT: &str = r#"{"v":1,"type":"ping"}"#;
pub const PONG_TEXT: &str = r#"{"v":1,"type":"pong"}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Camera,
    Viewer,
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
    },
    #[serde(other)]
    Unknown,
}

// ───────────────────────────── control ─────────────────────────────

/// A frame on the WebRTC `control` data channel (viewer ↔ camera).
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
    /// Stop playback and return to live.
    Live,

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
    /// Pushed to every viewer whenever the counts change: connected streams
    /// watching live, and watching a recording. Includes the receiver.
    Viewers { live: u8, playback: u8 },

    #[serde(other)]
    Unknown,
}

fn one() -> f32 {
    1.0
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct MotionSpan {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub start_ms: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub end_ms: u64,
    pub peak_permille: u32,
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
        let f = HubFrame::decode(r#"{"v":1,"type":"teleport","whatever":3}"#).unwrap();
        assert_eq!(f.msg, HubMsg::Unknown);
        let f = HubFrame::decode(r#"{"v":1,"type":"hangup","session":"s","future_field":true}"#).unwrap();
        assert_eq!(f.msg, HubMsg::Hangup { session: "s".into() });
        let c = ControlFrame::decode(br#"{"v":1,"id":7,"type":"zoom","x":2}"#).unwrap();
        assert_eq!((c.id, c.msg), (Some(7), ControlMsg::Unknown));
    }

    #[test]
    fn play_speed_defaults_to_one() {
        let c = ControlFrame::decode(br#"{"v":1,"type":"play","start_ms":5}"#).unwrap();
        assert_eq!(c.msg, ControlMsg::Play { start_ms: 5, speed: 1.0 });
    }

    /// Every golden fixture parses and re-serialises to the same JSON value.
    #[test]
    fn golden_fixtures_round_trip() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../proto/fixtures");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let text = std::fs::read_to_string(e.path()).unwrap();
            let want: serde_json::Value = serde_json::from_str(&text).unwrap();
            let name = e.file_name().into_string().unwrap();
            let got = if name.starts_with("hub.") {
                serde_json::to_value(HubFrame::decode(&text).unwrap()).unwrap()
            } else {
                serde_json::to_value(ControlFrame::decode(text.as_bytes()).unwrap()).unwrap()
            };
            assert_eq!(got, want, "fixture {name}");
            n += 1;
        }
        assert!(n >= 10, "expected fixtures in {}", dir.display());
    }
}
