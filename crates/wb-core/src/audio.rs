//! PCM audio in/out. Capture is zero-copy like video: frames borrow device
//! memory and are released on drop.
use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    /// Always 1 on the cameras we support; kept explicit for codecs.
    pub channels: u8,
    /// Samples per channel in one capture frame (e.g. 320 = 20 ms @ 16 kHz).
    pub frame_samples: u32,
}

/// One captured frame of 16-bit interleaved PCM.
pub trait PcmFrame {
    fn samples(&self) -> &[i16];
    fn pts_us(&self) -> i64;
}

pub trait AudioSource {
    type Frame<'a>: PcmFrame
    where
        Self: 'a;
    fn format(&self) -> AudioFormat;
    /// Next frame, waiting up to `timeout_ms` (0 = don't wait).
    fn read(&mut self, timeout_ms: u32) -> Result<Option<Self::Frame<'_>>>;
}

pub trait AudioSink {
    fn format(&self) -> AudioFormat;
    /// Queue PCM for playback. Non-blocking writes fail when the buffer is full.
    fn write(&mut self, pcm: &[i16], block: bool) -> Result<()>;
    /// Discard queued audio (e.g. when a talk-back session ends).
    fn clear(&mut self) -> Result<()>;
}
