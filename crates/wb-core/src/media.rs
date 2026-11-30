//! Encoded video. Zero-copy across the abstraction: a `VideoSource` hands
//! out frames that borrow the device's encoder memory (`Frame<'a>`), and the
//! borrow checker guarantees one outstanding frame, released on drop.
use std::os::fd::RawFd;

use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    H265,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamInfo {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// One encoded access unit (Annex-B, start codes included).
pub trait EncodedFrame {
    /// Capture time in µs on the device's monotonic media clock.
    fn pts_us(&self) -> i64;
    fn is_keyframe(&self) -> bool;
    /// The whole frame as one borrowed slice, when the device can provide it
    /// without copying (the normal case). `None` means use [`copy_to`].
    ///
    /// [`copy_to`]: EncodedFrame::copy_to
    fn as_contiguous(&self) -> Option<&[u8]>;
    /// Append the frame to `out` (always works; copies).
    fn copy_to(&self, out: &mut Vec<u8>);
}

/// A live encoded video stream.
pub trait VideoSource {
    type Frame<'a>: EncodedFrame
    where
        Self: 'a;

    fn info(&self) -> StreamInfo;
    /// An fd that polls readable when a frame is ready, for a single
    /// `poll()` event loop. Never read from it.
    fn ready_fd(&self) -> Option<RawFd>;
    /// Next frame. With `block = false`, `Ok(None)` if none is ready.
    fn next_frame(&mut self, block: bool) -> Result<Option<Self::Frame<'_>>>;
    fn request_keyframe(&self) -> Result<()>;
    fn set_bitrate_kbps(&self, kbps: u32) -> Result<()>;
}

/// Still-image capture from the live pipeline.
pub trait Snapshot {
    /// One JPEG of the current scene.
    fn snapshot_jpeg(&mut self) -> Result<Vec<u8>>;
}
