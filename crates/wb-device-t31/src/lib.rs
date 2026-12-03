//! The Wyze Cam Pan v3 behind the `wb-core` traits.
//!
//! [`PanV3::open`] brings the whole device up in the vendor's required order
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

pub use audio::{AudioSettings, PanV3Mic, PanV3PcmFrame, PanV3Speaker};
pub use motion::{MotionSettings, PanV3Motion, THUMB_QUALITY};
pub use night::PanV3Night;
pub use owners::{audio_owners, hardware_owners};
pub use ptz::PanV3Ptz;
pub use video::{PanV3Frame, PanV3Video};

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
pub struct PanV3 {
    video: Option<PanV3Video>,
    motion: Option<PanV3Motion>,
    mic: Option<PanV3Mic>,
    speaker: Option<PanV3Speaker>,
    night: Option<PanV3Night>,
    ptz: Option<PanV3Ptz>,
    system: Option<imp::System>,
}

impl PanV3 {
    pub fn open(cfg: &Config) -> Result<PanV3> {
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
            (Some(sys), Some(v)) => Some(PanV3Video::open(sys, &v)?),
            _ => None,
        };
        let motion = match (&system, cfg.motion) {
            (Some(sys), Some(m)) => Some(PanV3Motion::open(sys, &m)?),
            _ => None,
        };
        let night = match (&system, cfg.night_vision) {
            (Some(sys), true) => Some(PanV3Night::open(sys.isp())?),
            _ => None,
        };
        if cfg.mic.is_some() || cfg.speaker.is_some() {
            owners::ensure_audio_free()?;
        }
        let mic = cfg.mic.map(|a| PanV3Mic::open(&a)).transpose()?;
        let speaker = cfg.speaker.map(|a| PanV3Speaker::open(&a)).transpose()?;
        let ptz = if cfg.ptz {
            Some(PanV3Ptz::open()?)
        } else {
            None
        };
        Ok(PanV3 {
            video,
            motion,
            mic,
            speaker,
            night,
            ptz,
            system,
        })
    }

    pub fn video(&mut self) -> Option<&mut PanV3Video> {
        self.video.as_mut()
    }
    pub fn motion(&mut self) -> Option<&mut PanV3Motion> {
        self.motion.as_mut()
    }
    pub fn mic(&mut self) -> Option<&mut PanV3Mic> {
        self.mic.as_mut()
    }
    pub fn speaker(&mut self) -> Option<&mut PanV3Speaker> {
        self.speaker.as_mut()
    }
    pub fn night(&mut self) -> Option<&mut PanV3Night> {
        self.night.as_mut()
    }
    pub fn ptz(&self) -> Option<&PanV3Ptz> {
        self.ptz.as_ref()
    }
    /// Direct ISP access for tuning not covered by the traits.
    pub fn isp(&self) -> Option<imp::Isp> {
        self.system.as_ref().map(|s| s.isp())
    }
}

impl Drop for PanV3 {
    fn drop(&mut self) {
        // Explicit, readable order (fields would drop in this order anyway).
        drop(self.video.take());
        drop(self.motion.take());
        drop(self.mic.take());
        drop(self.speaker.take());
        drop(self.night.take());
        drop(self.ptz.take());
        drop(self.system.take());
        log::debug!("pan-v3: closed");
    }
}
