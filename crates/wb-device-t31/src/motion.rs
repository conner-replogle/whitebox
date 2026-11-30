use wb_core::{MotionSample, MotionSensor, Result};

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
}

impl Default for MotionSettings {
    fn default() -> Self {
        Self {
            width: 640,
            height: 360,
            fps: 15,
            cols: 4,
            rows: 4,
            sensitivity: 3,
        }
    }
}

/// FrameSource 1 → IVS group 0 → vendor move detector (channel 0).
/// Field order = teardown order after `Drop::drop` stops the detector + source.
pub struct PanV3Motion {
    bind: imp::Binding,
    det: imp::MotionDetector,
    _grp: imp::IvsGroup,
    fs: imp::FrameSource,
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
        let det = imp::MotionDetector::new(&grp, 0, &cfg).map_err(error::imp)?;
        det.start().map_err(error::imp)?;
        fs.enable().map_err(error::imp)?; // only after the detector is registered
        log::info!(
            "pan-v3: motion {}x{}@{} {}x{} zones",
            m.width,
            m.height,
            m.fps,
            m.cols,
            m.rows
        );
        Ok(Self {
            bind,
            det,
            _grp: grp,
            fs,
        })
    }
}

impl Drop for PanV3Motion {
    fn drop(&mut self) {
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
}
