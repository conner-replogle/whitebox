//! Ingenic T31 camera behind the `wb-core` traits.
//!
//! [`T31Camera::open`] brings the whole device up in the vendor's required order
//! and [`Drop`] takes it down in reverse. Subsystems are opt-in so a tool can
//! open just what it needs (e.g. PTZ without video).
#![forbid(unsafe_code)]

mod audio;
mod error;
mod motion;
mod night;
mod owners;
mod ptz;
mod video;

use wb_core::{Result, VideoCodec};

pub use audio::{AudioSettings, T31Mic, T31PcmFrame, T31Speaker};
pub use motion::{MotionSettings, T31Motion, THUMB_QUALITY};
pub use night::T31Night;
pub use owners::{audio_owners, hardware_owners};
pub use ptz::T31Ptz;
pub use video::{T31Frame, T31Video};
/// The reset button (evdev); whiteboxd handles it itself (no thingino-button).
pub use t31_hal::{Button, ButtonEvent, T31Board};

#[derive(Debug, Clone, Copy)]
pub struct VideoSettings {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Frames between scheduled IDRs (on-demand IDRs are always available).
    pub gop: u32,
    /// Enable JPEG snapshots at this quality (1..=98).
    pub jpeg_quality: Option<u8>,
}

impl VideoSettings {
    pub fn h264_1080p(fps: u32, bitrate_kbps: u32) -> Self {
        Self {
            codec: VideoCodec::H264,
            width: 1920,
            height: 1080,
            fps,
            bitrate_kbps,
            gop: fps * 2,
            jpeg_quality: Some(80),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Config {
    /// Main stream (FrameSource 0 → encoder group 0 / channel 0).
    pub video: Option<VideoSettings>,
    /// Pan/tilt motors. Requires exclusive `/dev/motor`.
    pub ptz: bool,
    /// IR-cut + IR LED + ISP day/night (needs video, since ISP is libimp).
    pub night_vision: bool,
    /// Hardware motion detection on a scaled second FrameSource.
    pub motion: Option<MotionSettings>,
    /// Microphone (independent of the video system).
    pub mic: Option<AudioSettings>,
    /// Speaker.
    pub speaker: Option<AudioSettings>,
}

/// The device. Field order is drop order: streams first, then auxiliary
/// hardware, then the libimp system root last.
pub struct T31Camera {
    video: Option<T31Video>,
    motion: Option<T31Motion>,
    mic: Option<T31Mic>,
    speaker: Option<T31Speaker>,
    night: Option<T31Night>,
    ptz: Option<T31Ptz>,
    system: Option<imp::System>,
}

impl T31Camera {
    pub fn open(cfg: &Config) -> Result<T31Camera> {
        let needs_imp = cfg.video.is_some() || cfg.night_vision || cfg.motion.is_some();
        let system = if needs_imp {
            owners::ensure_free()?;
            let sensor = imp::Sensor::detect().map_err(error::imp)?;
            Some(
                imp::System::init(&imp::SystemConfig {
                    sensor,
                    osd_pool_bytes: 0,
                })
                .map_err(error::imp)?,
            )
        } else {
            None
        };
        let video = match (&system, cfg.video) {
            (Some(sys), Some(v)) => Some(T31Video::open(sys, &v)?),
            _ => None,
        };
        let motion = match (&system, cfg.motion) {
            (Some(sys), Some(m)) => Some(T31Motion::open(sys, &m)?),
            _ => None,
        };
        let night = match (&system, cfg.night_vision) {
            (Some(sys), true) => Some(T31Night::open(sys.isp())?),
            _ => None,
        };
        if cfg.mic.is_some() || cfg.speaker.is_some() {
            owners::ensure_audio_free()?;
        }
        let mic = cfg.mic.map(|a| T31Mic::open(&a)).transpose()?;
        let speaker = cfg.speaker.map(|a| T31Speaker::open(&a)).transpose()?;
        let ptz = if cfg.ptz {
            Some(T31Ptz::open()?)
        } else {
            None
        };
        Ok(T31Camera {
            video,
            motion,
            mic,
            speaker,
            night,
            ptz,
            system,
        })
    }

    pub fn video(&mut self) -> Option<&mut T31Video> {
        self.video.as_mut()
    }
    pub fn motion(&mut self) -> Option<&mut T31Motion> {
        self.motion.as_mut()
    }
    pub fn mic(&mut self) -> Option<&mut T31Mic> {
        self.mic.as_mut()
    }
    pub fn speaker(&mut self) -> Option<&mut T31Speaker> {
        self.speaker.as_mut()
    }
    pub fn night(&mut self) -> Option<&mut T31Night> {
        self.night.as_mut()
    }
    pub fn ptz(&self) -> Option<&T31Ptz> {
        self.ptz.as_ref()
    }
    /// Direct ISP access for tuning not covered by the traits.
    pub fn isp(&self) -> Option<imp::Isp> {
        self.system.as_ref().map(|s| s.isp())
    }
}

impl Drop for T31Camera {
    fn drop(&mut self) {
        // Explicit, readable order (fields would drop in this order anyway).
        drop(self.video.take());
        drop(self.motion.take());
        drop(self.mic.take());
        drop(self.speaker.take());
        drop(self.night.take());
        drop(self.ptz.take());
        drop(self.system.take());
        log::debug!("t31: closed");
    }
}
