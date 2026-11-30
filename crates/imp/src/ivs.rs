//! IVS: hardware-assisted video analytics. Today: the vendor "move" motion
//! detector, run on a (usually downscaled) FrameSource channel.
//!
//! Order constraints (enforced): the detector must be created and registered
//! before its FrameSource is enabled, or libimp aborts the process.
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

use imp_sys as sys;

use crate::bind::{sealed, BindPoint, Node};
use crate::error::{check, teardown, usage, Result};
use crate::framesource::FsInner;
use crate::system::{System, SystemInner};

pub(crate) struct IvsGroupInner {
    grp: i32,
    pub(crate) source: RefCell<Weak<FsInner>>,
    _sys: Rc<SystemInner>,
}

impl IvsGroupInner {
    fn source_enabled(&self) -> bool {
        self.source
            .borrow()
            .upgrade()
            .is_some_and(|fs| fs.enabled.get())
    }
    fn stop_source(&self) {
        if let Some(fs) = self.source.borrow().upgrade() {
            fs.disable();
        }
    }
}

impl Drop for IvsGroupInner {
    fn drop(&mut self) {
        teardown("IMP_IVS_DestroyGroup", unsafe {
            sys::IMP_IVS_DestroyGroup(self.grp)
        });
    }
}

impl Node for IvsGroupInner {
    fn root_slot(&self) -> Option<&RefCell<Weak<FsInner>>> {
        Some(&self.source)
    }
}

/// An IVS group: bind a FrameSource (or a chain) into it, register detectors.
pub struct IvsGroup {
    inner: Rc<IvsGroupInner>,
}

impl IvsGroup {
    pub fn new(system: &System, grp: i32) -> Result<IvsGroup> {
        check("IMP_IVS_CreateGroup", unsafe {
            sys::IMP_IVS_CreateGroup(grp)
        })?;
        Ok(IvsGroup {
            inner: Rc::new(IvsGroupInner {
                grp,
                source: RefCell::new(Weak::new()),
                _sys: system.inner.clone(),
            }),
        })
    }
}

impl sealed::Sealed for IvsGroup {}
#[allow(private_interfaces)]
impl BindPoint for IvsGroup {
    fn cell(&self) -> sys::IMPCell {
        sys::IMPCell {
            deviceID: sys::DEV_ID_IVS,
            groupID: self.inner.grp,
            outputID: 0,
        }
    }
    fn node(&self) -> Rc<dyn Node> {
        self.inner.clone()
    }
    fn root_source(&self) -> Option<Rc<FsInner>> {
        self.inner.source.borrow().upgrade()
    }
}

/// Max zones the vendor move detector supports.
pub const MAX_ZONES: usize = 52;

#[derive(Debug, Clone, Copy)]
pub struct MotionConfig {
    /// Frame size of the FrameSource feeding the IVS group.
    pub width: u32,
    pub height: u32,
    /// Split the frame into `cols × rows` zones (≤ 52 total).
    pub cols: u32,
    pub rows: u32,
    /// Vendor sensitivity, 0 (least) ..= 4 (most).
    pub sensitivity: u8,
    /// Analyse every (n+1)th frame.
    pub skip_frames: u32,
}

impl MotionConfig {
    pub fn grid(width: u32, height: u32, cols: u32, rows: u32) -> Self {
        Self {
            width,
            height,
            cols,
            rows,
            sensitivity: 3,
            skip_frames: 5,
        }
    }
}

/// Which zones saw motion in one analysed frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionResult {
    /// Bit `i` set = zone `i` (row-major) moved.
    pub zones: u64,
    pub zone_count: u8,
    pub cols: u8,
}

impl MotionResult {
    pub fn any(&self) -> bool {
        self.zones != 0
    }
    pub fn active_zones(&self) -> u32 {
        self.zones.count_ones()
    }
    /// Fraction of zones that moved, 0.0..=1.0.
    pub fn coverage(&self) -> f32 {
        if self.zone_count == 0 {
            0.0
        } else {
            self.active_zones() as f32 / self.zone_count as f32
        }
    }
}

/// A motion-detection channel registered in an [`IvsGroup`].
pub struct MotionDetector {
    chn: i32,
    iface: *mut sys::IMPIVSInterface,
    zone_count: u8,
    cols: u8,
    receiving: Cell<bool>,
    grp: Rc<IvsGroupInner>,
    _not_send: PhantomData<*const ()>,
}

impl MotionDetector {
    pub fn new(group: &IvsGroup, chn: i32, cfg: &MotionConfig) -> Result<MotionDetector> {
        if group.inner.source_enabled() {
            return Err(usage(
                "MotionDetector: create before enabling the FrameSource (libimp aborts otherwise)",
            ));
        }
        let zones = (cfg.cols * cfg.rows) as usize;
        if zones == 0 || zones > MAX_ZONES || cfg.width == 0 || cfg.height == 0 {
            return Err(usage("MotionDetector: need 1..=52 zones and a frame size"));
        }
        let mut p = sys::IMP_IVS_MoveParam::default();
        p.skipFrameCnt = cfg.skip_frames as i32;
        p.frameInfo.width = cfg.width;
        p.frameInfo.height = cfg.height;
        p.roiRectCnt = zones as i32;
        let (cw, ch) = (
            (cfg.width / cfg.cols) as i32,
            (cfg.height / cfg.rows) as i32,
        );
        for row in 0..cfg.rows as i32 {
            for col in 0..cfg.cols as i32 {
                let i = (row * cfg.cols as i32 + col) as usize;
                p.roiRect[i] = sys::IMPRect {
                    p0: sys::IMPPoint {
                        x: col * cw,
                        y: row * ch,
                    },
                    p1: sys::IMPPoint {
                        x: (col + 1) * cw - 1,
                        y: (row + 1) * ch - 1,
                    },
                };
                p.sense[i] = cfg.sensitivity.min(4) as i32;
            }
        }
        let iface = unsafe { sys::IMP_IVS_CreateMoveInterface(&mut p) };
        if iface.is_null() {
            return Err(crate::Error {
                op: "IMP_IVS_CreateMoveInterface",
                code: -1,
            });
        }
        // Undo partial setup on any failure below.
        let fail = |op: &'static str, r: i32, created: bool| {
            unsafe {
                if created {
                    teardown("IMP_IVS_DestroyChn", sys::IMP_IVS_DestroyChn(chn));
                }
                sys::IMP_IVS_DestroyMoveInterface(iface);
            }
            crate::Error { op, code: r }
        };
        let r = unsafe { sys::IMP_IVS_CreateChn(chn, iface) };
        if r != 0 {
            return Err(fail("IMP_IVS_CreateChn", r, false));
        }
        let r = unsafe { sys::IMP_IVS_RegisterChn(group.inner.grp, chn) };
        if r != 0 {
            return Err(fail("IMP_IVS_RegisterChn", r, true));
        }
        log::debug!(
            "imp: ivs move chn{chn} {}x{} {}x{} zones sense={}",
            cfg.width,
            cfg.height,
            cfg.cols,
            cfg.rows,
            cfg.sensitivity
        );
        Ok(MotionDetector {
            chn,
            iface,
            zone_count: zones as u8,
            cols: cfg.cols as u8,
            receiving: Cell::new(false),
            grp: group.inner.clone(),
            _not_send: PhantomData,
        })
    }

    pub fn start(&self) -> Result<()> {
        if !self.receiving.get() {
            check("IMP_IVS_StartRecvPic", unsafe {
                sys::IMP_IVS_StartRecvPic(self.chn)
            })?;
            self.receiving.set(true);
        }
        Ok(())
    }

    pub fn stop(&self) {
        if self.receiving.replace(false) {
            teardown("IMP_IVS_StopRecvPic", unsafe {
                sys::IMP_IVS_StopRecvPic(self.chn)
            });
        }
    }

    /// Wait up to `timeout_ms` for the next analysed frame. `Ok(None)` on timeout.
    pub fn poll(&self, timeout_ms: u32) -> Result<Option<MotionResult>> {
        if unsafe { sys::IMP_IVS_PollingResult(self.chn, timeout_ms as i32) } != 0 {
            return Ok(None);
        }
        let mut ptr: *mut core::ffi::c_void = core::ptr::null_mut();
        check("IMP_IVS_GetResult", unsafe {
            sys::IMP_IVS_GetResult(self.chn, &mut ptr)
        })?;
        if ptr.is_null() {
            return Ok(None);
        }
        // SAFETY: for a move-interface channel the result is an
        // IMP_IVS_MoveOutput, valid until ReleaseResult. Copy what we need.
        let out = unsafe { &*(ptr as *const sys::IMP_IVS_MoveOutput) };
        let mut zones = 0u64;
        for (i, &v) in out.retRoi.iter().take(self.zone_count as usize).enumerate() {
            if v != 0 {
                zones |= 1 << i;
            }
        }
        teardown("IMP_IVS_ReleaseResult", unsafe {
            sys::IMP_IVS_ReleaseResult(self.chn, ptr)
        });
        Ok(Some(MotionResult {
            zones,
            zone_count: self.zone_count,
            cols: self.cols,
        }))
    }
}

impl Drop for MotionDetector {
    fn drop(&mut self) {
        self.stop();
        self.grp.stop_source();
        unsafe {
            teardown(
                "IMP_IVS_UnRegisterChn",
                sys::IMP_IVS_UnRegisterChn(self.chn),
            );
            teardown("IMP_IVS_DestroyChn", sys::IMP_IVS_DestroyChn(self.chn));
            sys::IMP_IVS_DestroyMoveInterface(self.iface);
        }
    }
}
