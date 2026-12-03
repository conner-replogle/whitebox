use std::os::fd::RawFd;

use wb_core::{EncodedFrame, Error, Result, Snapshot, StreamInfo, VideoCodec, VideoSource};

use crate::error;
use crate::VideoSettings;

/// Main stream: FrameSource 0 → bind → encoder group 0 → channel 0.
///
/// Field order is the vendor's teardown order after `Drop::drop` has stopped
/// the encoder and source: unbind, destroy channel, destroy group, destroy
/// source.
pub struct PanV3Video {
    bind: imp::Binding,
    enc: imp::Encoder,
    jpeg: Option<imp::Encoder>,
    _grp: imp::EncoderGroup,
    fs: imp::FrameSource,
    fd: Option<RawFd>,
    info: StreamInfo,
}

impl PanV3Video {
    pub(crate) fn open(sys: &imp::System, v: &VideoSettings) -> Result<Self> {
        let fs_cfg = if (v.width, v.height) == (1920, 1080) {
            imp::FrameSourceConfig::main_1080p(v.fps)
        } else {
            imp::FrameSourceConfig::scaled(v.width, v.height, v.fps)
        };
        let fs = imp::FrameSource::new(sys, 0, &fs_cfg).map_err(error::imp)?;
        let grp = imp::EncoderGroup::new(sys, 0).map_err(error::imp)?;
        let mut cfg = imp::VideoConfig::h264(v.width, v.height, v.fps, v.bitrate_kbps);
        cfg.gop = v.gop;
        cfg.codec = match v.codec {
            VideoCodec::H264 => imp::Codec::H264,
            VideoCodec::H265 => imp::Codec::H265,
        };
        if v.codec == VideoCodec::H265 {
            cfg.profile = imp::Profile::Main;
        }
        let enc = imp::Encoder::new(&grp, 0, &cfg).map_err(error::imp)?;
        // JPEG snapshots share the main group (raptor uses channel 2 for this).
        let jpeg = match v.jpeg_quality {
            Some(q) => {
                Some(imp::Encoder::new_jpeg(&grp, 2, v.width, v.height, v.fps, q).map_err(error::imp)?)
            }
            None => None,
        };
        let bind = imp::Binding::new(&fs, &grp).map_err(error::imp)?;
        enc.start().map_err(error::imp)?;
        fs.enable().map_err(error::imp)?;
        let fd = enc.fd().ok();
        log::info!(
            "pan-v3: video {}x{}@{} {:?} {}kbps (fd {:?})",
            v.width,
            v.height,
            v.fps,
            v.codec,
            v.bitrate_kbps,
            fd
        );
        Ok(Self {
            bind,
            enc,
            jpeg,
            _grp: grp,
            fs,
            fd,
            info: StreamInfo {
                codec: v.codec,
                width: v.width,
                height: v.height,
                fps: v.fps,
            },
        })
    }

    /// The current picture's luma plane at full resolution, into `buf`
    /// (`width × height` bytes); returns the size. Slow: for reading QR codes
    /// during setup, never per frame.
    pub fn snap_luma(&self, buf: &mut Vec<u8>) -> Result<(u32, u32)> {
        let (w, h) = (self.info.width, self.info.height);
        self.fs.snap_nv12(w, h, buf).map_err(error::imp)?;
        buf.truncate(w as usize * h as usize);
        Ok((w, h))
    }

    /// Escape hatch for encoder controls not in the trait (GOP, fps).
    pub fn encoder(&self) -> &imp::Encoder {
        &self.enc
    }
}

impl Drop for PanV3Video {
    fn drop(&mut self) {
        self.enc.stop();
        if let Some(j) = &self.jpeg {
            j.stop();
        }
        self.fs.disable();
        let _ = &self.bind; // unbinds as the first field to drop
    }
}

/// A borrowed encoded frame from the Pan v3's hardware encoder.
pub struct PanV3Frame<'a>(imp::Stream<'a>);

impl EncodedFrame for PanV3Frame<'_> {
    fn pts_us(&self) -> i64 {
        self.0.timestamp_us()
    }
    fn is_keyframe(&self) -> bool {
        self.0.is_keyframe()
    }
    fn as_contiguous(&self) -> Option<&[u8]> {
        self.0.contiguous()
    }
    fn copy_to(&self, out: &mut Vec<u8>) {
        self.0.copy_into(out)
    }
}

impl VideoSource for PanV3Video {
    type Frame<'a> = PanV3Frame<'a>;

    fn info(&self) -> StreamInfo {
        self.info
    }
    fn ready_fd(&self) -> Option<RawFd> {
        self.fd
    }
    fn next_frame(&mut self, block: bool) -> Result<Option<PanV3Frame<'_>>> {
        Ok(self
            .enc
            .get_stream(block)
            .map_err(error::imp)?
            .map(PanV3Frame))
    }
    fn request_keyframe(&self) -> Result<()> {
        self.enc.request_idr().map_err(error::imp)
    }
    fn set_bitrate_kbps(&self, kbps: u32) -> Result<()> {
        if kbps == 0 {
            return Err(Error::Invalid("bitrate must be > 0"));
        }
        self.enc.set_bitrate_kbps(kbps).map_err(error::imp)
    }
}

impl Snapshot for PanV3Video {
    fn snapshot_jpeg(&mut self) -> Result<Vec<u8>> {
        let jpeg = self.jpeg.as_mut().ok_or(Error::Unsupported(
            "snapshots not enabled (VideoSettings::jpeg_quality)",
        ))?;
        jpeg.snapshot(2000).map_err(error::imp)
    }
}
