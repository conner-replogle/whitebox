//! Recording and playback for whitebox (ported from whitebox-rebirth).
//!
//! * One frame currency, [`MediaFrame`]: the H.264 we encode and the Opus we
//!   send live, recorded as-is (never re-encoded) and replayed over WebRTC.
//! * [`recorder`]: a thread fed by a bounded channel; the live loop hands it
//!   frames with a non-blocking send, so storage stalls drop *recorded*
//!   frames, never live ones. Rolling segments start on keyframes; a byte
//!   budget keeps the store bounded.
//! * [`player`]: re-timed reader across segments, seeking to the keyframe at
//!   or before the requested time, with pause / resume / speed. Time is an
//!   input, so it is deterministic under test.
#![forbid(unsafe_code)]

pub mod container;
pub mod player;
pub mod recorder;
pub mod retention;
pub mod store;
pub mod thumbs;

pub use container::{Reader, RecordingKey, RecordingKeyring, Writer};
pub use player::Player;
pub use recorder::{Recorder, RecorderConfig, RecorderStats, SpoolConfig};
pub use retention::{CloudState, RetentionPolicy, SegmentClass, StorageBreakdown, TrackedSegment};
pub use store::{list_events, list_segments, list_segments_live, MotionBookmark, Segment};
pub use thumbs::ThumbIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Video,
    Audio,
}

/// One owned encoded frame: Annex-B H.264/H.265 access unit or one Opus packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFrame {
    /// Capture timestamp, µs, on the device's monotonic media clock.
    pub pts_us: u64,
    pub kind: FrameKind,
    /// Video only: a keyframe (safe segment / seek start).
    pub keyframe: bool,
    pub data: Vec<u8>,
}

impl MediaFrame {
    pub fn video(pts_us: u64, keyframe: bool, data: Vec<u8>) -> Self {
        Self { pts_us, kind: FrameKind::Video, keyframe, data }
    }
    pub fn audio(pts_us: u64, data: Vec<u8>) -> Self {
        Self { pts_us, kind: FrameKind::Audio, keyframe: false, data }
    }
}

/// Wall-clock epoch milliseconds (segment names and bookmarks use wall time).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
