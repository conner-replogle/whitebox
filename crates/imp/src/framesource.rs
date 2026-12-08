use std::cell::Cell;
use std::rc::Rc;

use imp_sys as sys;

use crate::error::{check, teardown, Result};
use crate::system::{System, SystemInner};

/// A FrameSource (ISP output) channel configuration.
#[derive(Debug, Clone, Copy)]
pub struct FrameSourceConfig {
    /// Output size. If it differs from the sensor size the hardware scaler is used.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Sensor size (the scaler input). Usually 1920×1080 on 1080p T31 sensors.
    pub sensor_width: u32,
    pub sensor_height: u32,
    /// Video buffers in the channel pool. raptor uses 3; 2 saves rmem.
    pub nr_vbs: u32,
}

impl FrameSourceConfig {
    pub fn main_1080p(fps: u32) -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps,
            sensor_width: 1920,
            sensor_height: 1080,
            nr_vbs: 2,
        }
    }
    pub fn scaled(width: u32, height: u32, fps: u32) -> Self {
        Self {
            width,
            height,
            fps,
            sensor_width: 1920,
            sensor_height: 1080,
            nr_vbs: 2,
        }
    }

    fn to_raw(&self) -> sys::IMPFSChnAttr {
        let mut a = sys::IMPFSChnAttr::default();
        a.picWidth = self.width as i32;
        a.picHeight = self.height as i32;
        a.pixFmt = sys::PIX_FMT_NV12;
        a.outFrmRateNum = self.fps as i32;
        a.outFrmRateDen = 1;
        a.nrVBs = self.nr_vbs as i32;
        a.type_ = sys::FS_PHY_CHANNEL;
        if (self.width, self.height) != (self.sensor_width, self.sensor_height) {
            a.scaler.enable = 1;
            a.scaler.outwidth = self.width as i32;
            a.scaler.outheight = self.height as i32;
        }
        a
    }
}

pub(crate) struct FsInner {
    pub(crate) chn: i32,
    pub(crate) enabled: Cell<bool>,
    _sys: Rc<SystemInner>,
}

impl FsInner {
    /// Idempotent. Called by whichever of {FrameSource, Binding, Encoder} is
    /// torn down first, so the source is always stopped before anything
    /// downstream of it is unbound or destroyed.
    pub(crate) fn disable(&self) {
        if self.enabled.replace(false) {
            teardown("IMP_FrameSource_DisableChn", unsafe {
                sys::IMP_FrameSource_DisableChn(self.chn)
            });
        }
    }
}

impl Drop for FsInner {
    fn drop(&mut self) {
        self.disable();
        teardown("IMP_FrameSource_DestroyChn", unsafe {
            sys::IMP_FrameSource_DestroyChn(self.chn)
        });
    }
}

/// An ISP output channel. Created disabled; call [`FrameSource::enable`] once
/// everything downstream is created and bound.
pub struct FrameSource {
    pub(crate) inner: Rc<FsInner>,
}

impl FrameSource {
    pub fn new(system: &System, chn: i32, cfg: &FrameSourceConfig) -> Result<FrameSource> {
        let mut attr = cfg.to_raw();
        unsafe {
            check(
                "IMP_FrameSource_CreateChn",
                sys::IMP_FrameSource_CreateChn(chn, &mut attr),
            )?;
        }
        // From here, Drop destroys the channel on any error.
        let inner = Rc::new(FsInner {
            chn,
            enabled: Cell::new(false),
            _sys: system.inner.clone(),
        });
        unsafe {
            check(
                "IMP_FrameSource_SetChnAttr",
                sys::IMP_FrameSource_SetChnAttr(chn, &mut attr),
            )?;
            // No user-side frame FIFO: every frame goes straight to the bound encoder.
            let mut fifo = sys::IMPFSChnFifoAttr {
                maxdepth: 0,
                type_: sys::FIFO_CACHE_PRIORITY,
            };
            check(
                "IMP_FrameSource_SetChnFifoAttr",
                sys::IMP_FrameSource_SetChnFifoAttr(chn, &mut fifo),
            )?;
            check(
                "IMP_FrameSource_SetFrameDepth",
                sys::IMP_FrameSource_SetFrameDepth(chn, 0),
            )?;
        }
        log::debug!("imp: fs{chn} {}x{}@{}", cfg.width, cfg.height, cfg.fps);
        Ok(FrameSource { inner })
    }

    pub fn channel(&self) -> i32 {
        self.inner.chn
    }

    /// Start frames flowing. Encoders must already be created, registered and bound.
    pub fn enable(&self) -> Result<()> {
        if !self.inner.enabled.get() {
            check("IMP_FrameSource_EnableChn", unsafe {
                sys::IMP_FrameSource_EnableChn(self.inner.chn)
            })?;
            self.inner.enabled.set(true);
        }
        Ok(())
    }

    pub fn disable(&self) {
        self.inner.disable();
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.enabled.get()
    }

    /// Copy the current picture as NV12 (`width × height` luma, then
    /// interleaved chroma at half resolution) into `out`. `width`/`height`
    /// must be this channel's output size. Slow (a full-frame copy by the
    /// vendor library): for occasional stills such as reading a QR code, not
    /// for streaming. The channel must be enabled.
    pub fn snap_nv12(&self, width: u32, height: u32, out: &mut Vec<u8>) -> Result<()> {
        if !self.inner.enabled.get() {
            return Err(crate::error::usage("snap_nv12: channel not enabled"));
        }
        out.clear();
        out.resize(width as usize * height as usize * 3 / 2, 0);
        // IMPFrameInfo ends in a vendor-private flexible array the library may
        // write into: give it a zeroed, generously sized, 8-byte-aligned buffer.
        let mut info = [0u64; 128];
        check("IMP_FrameSource_SnapFrame", unsafe {
            // SAFETY: `out` holds exactly one NV12 frame of the requested size and
            // `info` is larger than IMPFrameInfo plus its private tail; both outlive
            // the call, which copies synchronously.
            sys::IMP_FrameSource_SnapFrame(
                self.inner.chn,
                sys::PIX_FMT_NV12,
                width as i32,
                height as i32,
                out.as_mut_ptr().cast(),
                info.as_mut_ptr().cast(),
            )
        })
    }
}

impl crate::bind::sealed::Sealed for FrameSource {}
#[allow(private_interfaces)]
impl crate::bind::BindPoint for FrameSource {
    fn cell(&self) -> sys::IMPCell {
        sys::IMPCell {
            deviceID: sys::DEV_ID_FS,
            groupID: self.inner.chn,
            outputID: 0,
        }
    }
    fn node(&self) -> Rc<dyn crate::bind::Node> {
        self.inner.clone()
    }
    fn root_source(&self) -> Option<Rc<FsInner>> {
        Some(self.inner.clone())
    }
}

impl crate::bind::Node for FsInner {
    fn root_slot(&self) -> Option<&std::cell::RefCell<std::rc::Weak<FsInner>>> {
        None
    }
}
