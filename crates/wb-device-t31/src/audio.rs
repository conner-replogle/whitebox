use wb_core::{AudioFormat, AudioSink, AudioSource, PcmFrame, Result};

use crate::error;

#[derive(Debug, Clone, Copy)]
pub struct AudioSettings {
    pub sample_rate: u32,
    /// Frame length in ms (20 is typical for Opus).
    pub frame_ms: u32,
    /// Volume -30..=120 (vendor scale) and analog gain 0..=31; None = driver default.
    pub volume: Option<i32>,
    pub gain: Option<i32>,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            frame_ms: 20,
            volume: None,
            gain: None,
        }
    }
}

impl AudioSettings {
    fn imp(&self) -> imp::AudioConfig {
        imp::AudioConfig {
            sample_rate: self.sample_rate,
            samples_per_frame: self.sample_rate * self.frame_ms / 1000,
            depth: 20,
        }
    }
    fn format(&self) -> AudioFormat {
        AudioFormat {
            sample_rate: self.sample_rate,
            channels: 1,
            frame_samples: self.sample_rate * self.frame_ms / 1000,
        }
    }
}

/// The analog microphone.
pub struct PanV3Mic {
    ai: imp::AudioIn,
    format: AudioFormat,
}

impl PanV3Mic {
    pub(crate) fn open(s: &AudioSettings) -> Result<Self> {
        let ai = imp::AudioIn::open(&s.imp()).map_err(error::imp)?;
        if let Some(v) = s.volume {
            ai.set_volume(v).map_err(error::imp)?;
        }
        if let Some(g) = s.gain {
            ai.set_gain(g).map_err(error::imp)?;
        }
        log::info!("pan-v3: mic {} Hz, {} ms frames", s.sample_rate, s.frame_ms);
        Ok(Self {
            ai,
            format: s.format(),
        })
    }
}

pub struct PanV3PcmFrame<'a>(imp::AudioFrame<'a>);

impl PcmFrame for PanV3PcmFrame<'_> {
    fn samples(&self) -> &[i16] {
        self.0.samples()
    }
    fn pts_us(&self) -> i64 {
        self.0.timestamp_us()
    }
}

impl AudioSource for PanV3Mic {
    type Frame<'a> = PanV3PcmFrame<'a>;
    fn format(&self) -> AudioFormat {
        self.format
    }
    fn read(&mut self, timeout_ms: u32) -> Result<Option<PanV3PcmFrame<'_>>> {
        Ok(self
            .ai
            .read(timeout_ms)
            .map_err(error::imp)?
            .map(PanV3PcmFrame))
    }
}

/// The speaker (amp enable is handled by the kernel audio driver).
pub struct PanV3Speaker {
    ao: imp::AudioOut,
    format: AudioFormat,
}

impl PanV3Speaker {
    pub(crate) fn open(s: &AudioSettings) -> Result<Self> {
        let ao = imp::AudioOut::open(&s.imp()).map_err(error::imp)?;
        if let Some(v) = s.volume {
            ao.set_volume(v).map_err(error::imp)?;
        }
        if let Some(g) = s.gain {
            ao.set_gain(g).map_err(error::imp)?;
        }
        log::info!("pan-v3: speaker {} Hz (vol {:?}, gain {:?})", s.sample_rate, s.volume, s.gain);
        Ok(Self {
            ao,
            format: s.format(),
        })
    }
}

impl AudioSink for PanV3Speaker {
    fn format(&self) -> AudioFormat {
        self.format
    }
    fn write(&mut self, pcm: &[i16], block: bool) -> Result<()> {
        self.ao.write(pcm, block).map_err(error::imp)
    }
    fn clear(&mut self) -> Result<()> {
        self.ao.clear().map_err(error::imp)
    }
}
