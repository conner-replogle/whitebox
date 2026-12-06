//! The camera contract every layer above the device talks to.
//!
//! Devices (`wb-device-t31`, a future mock) implement these traits; services
//! and apps depend only on this crate, so they build and test on the host
//! with no vendor SDK. Pure policy (e.g. day/night switching) lives here too.
#![forbid(unsafe_code)]

pub mod audio;
pub mod error;
pub mod logger;
pub mod media;
pub mod motion;
pub mod night;
pub mod ptz;
pub mod track;

pub use audio::{AudioFormat, AudioSink, AudioSource, PcmFrame};
pub use error::{Error, Result};
pub use media::{EncodedFrame, Snapshot, StreamInfo, VideoCodec, VideoSource};
pub use motion::{
    MotionEvent, MotionEvents, MotionEventsConfig, MotionMap, MotionSample, MotionSensor, MotionTransition,
};
pub use night::{AutoDayNight, AutoDayNightConfig, DayNight, LightLevel, NightVision};
pub use ptz::{Ptz, PtzPosition};
pub use track::{HighlightConfig, Highlighter, Rect, TrackDet, TrackKind, TrackMove, Tracker, TrackerConfig};
