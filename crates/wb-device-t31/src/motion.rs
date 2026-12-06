use std::time::{Duration, Instant};

use wb_core::{MotionMap, MotionSample, MotionSensor, Result};

use crate::error;

#[derive(Debug, Clone, Copy)]
pub struct MotionSettings {
    /// Analysis resolution (FrameSource 1, hardware-scaled from the sensor).
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub cols: u32,
    pub rows: u32,
    /// 0..=4
    pub sensitivity: u8,
    /// Also run the block detector (8x8-pixel map: where things moved, for
    /// highlighting and tracking).
    pub blocks: bool,
    /// JPEG thumbnails of this (scaled) picture at this quality (1..=98), from
    /// a hardware JPEG channel chained after the detectors. `None`: off.
    pub thumb_quality: Option<u8>,
}

impl Default for MotionSettings {
    fn default() -> Self {
        Self {
            width: 640,
            height: 360,
            // 10 fps with skip 3 (zone) / skip 1 (block) keeps the same 2.5 fps /
            // 5.0 fps analysis rates as 15 fps with skip 5 / skip 2 while cutting
            // FrameSource 1 scaling and libimp group_update overhead by a third.
            fps: 10,
            cols: 4,
            rows: 4,
            sensitivity: 3,
            blocks: true,
            thumb_quality: Some(THUMB_QUALITY),
        }
    }
}

/// Thumbnail JPEG quality: 640x360 at 60 is ~15-30 KB.
pub const THUMB_QUALITY: u8 = 60;
/// Encoder group and channel of the thumbnail JPEG (the main stream uses
/// group 0 with channels 0 (H.264) and 2 (full-size JPEG)).
const THUMB_GROUP: i32 = 1;
const THUMB_CHN: i32 = 3;
/// A thumbnail not delivered within this is abandoned.
const THUMB_TIMEOUT: Duration = Duration::from_secs(2);

/// FrameSource 1 → IVS group 0 → vendor move detector (channel 0) and,
/// optionally, the block detector (channel 1); and, optionally, IVS group 0
/// → encoder group 1 → a JPEG channel for thumbnails.
/// Field order = teardown order after `Drop::drop` stops the detectors + source.
pub struct PanV3Motion {
    _thumb_bind: Option<imp::Binding>,
    bind: imp::Binding,
    thumb: Option<imp::Encoder>,
    _thumb_grp: Option<imp::EncoderGroup>,
    /// A thumbnail was asked for at this time and hasn't arrived yet.
    thumb_since: Option<Instant>,
    blocks: Option<imp::BlockMotionDetector>,
    det: imp::MotionDetector,
    _grp: imp::IvsGroup,
    fs: imp::FrameSource,
    width: u32,
    height: u32,
}

impl PanV3Motion {
    pub(crate) fn open(sys: &imp::System, m: &MotionSettings) -> Result<Self> {
        let fs = imp::FrameSource::new(
            sys,
            1,
            &imp::FrameSourceConfig::scaled(m.width, m.height, m.fps),
        )
        .map_err(error::imp)?;
        let grp = imp::IvsGroup::new(sys, 0).map_err(error::imp)?;
        let bind = imp::Binding::new(&fs, &grp).map_err(error::imp)?;
        let mut cfg = imp::MotionConfig::grid(m.width, m.height, m.cols, m.rows);
        cfg.sensitivity = m.sensitivity;
        // FrameSource 1 delivers frames at the sensor rate (~30 fps on T31);
        // skip 11 analyses ~2.5 Hz (1 sample / 400 ms), matching the 5 s motion debouncer
        // while keeping IVS(0) CPU around ~1.4%.
        cfg.skip_frames = 11;
        let det = imp::MotionDetector::new(&grp, 0, &cfg).map_err(error::imp)?;
        det.start().map_err(error::imp)?;
        // The block map is an extra: without it motion events still work.
        let blocks = if m.blocks {
            let mut bcfg = imp::BlockMotionConfig::new(m.width, m.height);
            // ~5 Hz block analysis on the 30 fps source when active.
            bcfg.skip_frames = 5;
            match imp::BlockMotionDetector::new(&grp, 1, &bcfg)
                .and_then(|b| b.start().map(|_| b))
            {
                Ok(b) => Some(b),
                Err(e) => {
                    log::warn!("pan-v3: block motion detector unavailable: {e}");
                    None
                }
            }
        } else {
            None
        };
        // Thumbnails are an extra too: a camera without them still records.
        let (thumb_grp, thumb, thumb_bind) = match m.thumb_quality {
            Some(q) => match Self::open_thumb(sys, &grp, m, q) {
                Ok((g, e, b)) => (Some(g), Some(e), Some(b)),
                Err(e) => {
                    log::warn!("pan-v3: thumbnail encoder unavailable: {e}");
                    (None, None, None)
                }
            },
            None => (None, None, None),
        };
        fs.enable().map_err(error::imp)?; // only after the detectors are registered
        log::info!(
            "pan-v3: motion {}x{}@{} {}x{} zones, block map {}, thumbnails {}",
            m.width,
            m.height,
            m.fps,
            m.cols,
            m.rows,
            if blocks.is_some() { "on" } else { "off" },
            if thumb.is_some() { "on" } else { "off" }
        );
        Ok(Self {
            _thumb_bind: thumb_bind,
            bind,
            thumb,
            _thumb_grp: thumb_grp,
            thumb_since: None,
            blocks,
            det,
            _grp: grp,
            fs,
            width: m.width,
            height: m.height,
        })
    }

    fn open_thumb(
        sys: &imp::System,
        ivs: &imp::IvsGroup,
        m: &MotionSettings,
        quality: u8,
    ) -> imp::Result<(imp::EncoderGroup, imp::Encoder, imp::Binding)> {
        let grp = imp::EncoderGroup::new(sys, THUMB_GROUP)?;
        let enc = imp::Encoder::new_jpeg(&grp, THUMB_CHN, m.width, m.height, m.fps, quality)?;
        let bind = imp::Binding::new(ivs, &grp)?;
        Ok((grp, enc, bind))
    }

    /// Whether thumbnails can be taken.
    pub fn has_thumbnails(&self) -> bool {
        self.thumb.is_some()
    }

    /// Copy the current scaled picture (640×360 by default) as NV12 into `buf`,
    /// returning `(width, height)`. Uses FrameSource 1 so callers don't pay
    /// for a 1080p copy.
    pub fn snap_nv12(&self, buf: &mut Vec<u8>) -> Result<(u32, u32)> {
        self.fs.snap_nv12(self.width, self.height, buf).map_err(error::imp)?;
        Ok((self.width, self.height))
    }

    /// Ask for a thumbnail of the current picture; collect it with
    /// [`poll_thumbnail`](Self::poll_thumbnail). Never blocks. The channel
    /// encodes only between this and the delivery, so it costs nothing in
    /// between.
    pub fn request_thumbnail(&mut self) -> Result<()> {
        let Some(enc) = self.thumb.as_mut() else {
            return Err(wb_core::Error::Unsupported("no thumbnail encoder"));
        };
        if self.thumb_since.is_some() {
            return Ok(());
        }
        // Anything left over is from an earlier picture: not this one.
        drain(enc);
        enc.start().map_err(error::imp)?;
        self.thumb_since = Some(Instant::now());
        Ok(())
    }

    /// The requested thumbnail (a JPEG), once it is ready. Never blocks.
    /// `Ok(None)` while it is pending or when none was asked for; an error
    /// when it didn't come in time.
    pub fn poll_thumbnail(&mut self) -> Result<Option<Vec<u8>>> {
        let (Some(enc), Some(since)) = (self.thumb.as_mut(), self.thumb_since) else { return Ok(None) };
        let got = match enc.get_stream(false) {
            Ok(Some(frame)) => {
                let mut out = Vec::with_capacity(frame.len());
                frame.copy_into(&mut out);
                Some(Ok(out))
            }
            Ok(None) if since.elapsed() >= THUMB_TIMEOUT => {
                Some(Err(wb_core::Error::Hardware { op: "thumbnail: timeout", code: -110 }))
            }
            Ok(None) => None,
            Err(e) => Some(Err(error::imp(e))),
        };
        match got {
            None => Ok(None),
            Some(r) => {
                enc.stop();
                // A picture encoded between the frame and the stop would be
                // taken as the next thumbnail: drop it now.
                drain(enc);
                self.thumb_since = None;
                r.map(Some)
            }
        }
    }

    /// Pause or resume the block motion channel (IVS chn 1). Stopping it when
    /// neither tracking nor live-viewer motion boxes are needed saves ~5% CPU
    /// on the single-core T31 without disturbing zone events or thumbnails.
    pub fn set_blocks_active(&mut self, active: bool) -> Result<()> {
        let Some(b) = self.blocks.as_ref() else { return Ok(()) };
        if active {
            b.start().map_err(error::imp)?;
        } else {
            b.stop();
            // Drain any stale results queued before stop.
            for _ in 0..8 {
                match b.poll(0) {
                    Ok(Some(_)) => {}
                    _ => break,
                }
            }
        }
        Ok(())
    }

    /// The raw block map with libimp's diagnostics (probing tools).
    pub fn poll_blocks(&mut self, timeout_ms: u32) -> Result<Option<imp::BlockMap>> {
        match &self.blocks {
            Some(b) => b.poll(timeout_ms).map_err(error::imp),
            None => Ok(None),
        }
    }
}

/// Release every frame waiting in a (stopped or idle) channel.
fn drain(enc: &mut imp::Encoder) {
    for _ in 0..8 {
        match enc.get_stream(false) {
            Ok(Some(_)) => {}
            _ => break,
        }
    }
}

impl Drop for PanV3Motion {
    fn drop(&mut self) {
        if let Some(t) = &self.thumb {
            t.stop();
        }
        if let Some(b) = &self.blocks {
            b.stop();
        }
        self.det.stop();
        self.fs.disable();
        let _ = &self.bind;
    }
}

impl MotionSensor for PanV3Motion {
    fn poll(&mut self, timeout_ms: u32) -> Result<Option<MotionSample>> {
        Ok(self
            .det
            .poll(timeout_ms)
            .map_err(error::imp)?
            .map(|r| MotionSample {
                zones: r.zones,
                zone_count: r.zone_count,
                cols: r.cols,
            }))
    }

    fn poll_map(&mut self, timeout_ms: u32) -> Result<Option<MotionMap>> {
        // Frames the detector skips (`skip_frames = 5`) still produce a result,
        // with ret 0 and an empty map: not a "nothing moved" answer. Drain up
        // to 16 skipped frames so a real map sitting behind skipped frames is
        // never stranded until the next tick.
        let mut wait = timeout_ms;
        for _ in 0..16 {
            match self.poll_blocks(wait)? {
                Some(m) if m.ret != 0 => {
                    return Ok(Some(MotionMap {
                        cols: m.cols,
                        rows: m.rows,
                        cells: m.data,
                    }))
                }
                Some(_) => wait = 0,
                None => return Ok(None),
            }
        }
        Ok(None)
    }
}
