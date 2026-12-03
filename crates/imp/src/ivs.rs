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

/// One IVS channel with its algorithm interface, registered in a group.
/// Shared by both detectors: creation order, partial-failure cleanup and
/// teardown are the same for every interface.
struct Chn {
    chn: i32,
    iface: *mut sys::IMPIVSInterface,
    destroy: unsafe extern "C" fn(*mut sys::IMPIVSInterface),
    receiving: Cell<bool>,
    grp: Rc<IvsGroupInner>,
    _not_send: PhantomData<*const ()>,
}

impl Chn {
    /// Takes ownership of `iface` (destroyed with `destroy` on any failure).
    fn register(
        group: &IvsGroup,
        chn: i32,
        op: &'static str,
        iface: *mut sys::IMPIVSInterface,
        destroy: unsafe extern "C" fn(*mut sys::IMPIVSInterface),
    ) -> Result<Chn> {
        if iface.is_null() {
            return Err(crate::Error { op, code: -1 });
        }
        let fail = |op: &'static str, r: i32, created: bool| {
            unsafe {
                if created {
                    teardown("IMP_IVS_DestroyChn", sys::IMP_IVS_DestroyChn(chn));
                }
                destroy(iface);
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
        Ok(Chn {
            chn,
            iface,
            destroy,
            receiving: Cell::new(false),
            grp: group.inner.clone(),
            _not_send: PhantomData,
        })
    }

    fn start(&self) -> Result<()> {
        if !self.receiving.get() {
            check("IMP_IVS_StartRecvPic", unsafe {
                sys::IMP_IVS_StartRecvPic(self.chn)
            })?;
            self.receiving.set(true);
        }
        Ok(())
    }

    fn stop(&self) {
        if self.receiving.replace(false) {
            teardown("IMP_IVS_StopRecvPic", unsafe {
                sys::IMP_IVS_StopRecvPic(self.chn)
            });
        }
    }

    /// Wait for the next result and hand it to `read` before releasing it.
    fn poll<T>(&self, timeout_ms: u32, read: impl FnOnce(*const core::ffi::c_void) -> T) -> Result<Option<T>> {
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
        let v = read(ptr);
        teardown("IMP_IVS_ReleaseResult", unsafe {
            sys::IMP_IVS_ReleaseResult(self.chn, ptr)
        });
        Ok(Some(v))
    }
}

impl Drop for Chn {
    fn drop(&mut self) {
        self.stop();
        self.grp.stop_source();
        unsafe {
            teardown(
                "IMP_IVS_UnRegisterChn",
                sys::IMP_IVS_UnRegisterChn(self.chn),
            );
            teardown("IMP_IVS_DestroyChn", sys::IMP_IVS_DestroyChn(self.chn));
            (self.destroy)(self.iface);
        }
    }
}

fn check_not_enabled(group: &IvsGroup, what: &'static str) -> Result<()> {
    if group.inner.source_enabled() {
        return Err(usage(what));
    }
    Ok(())
}

/// A motion-detection channel registered in an [`IvsGroup`].
pub struct MotionDetector {
    chn: Chn,
    zone_count: u8,
    cols: u8,
}

impl MotionDetector {
    pub fn new(group: &IvsGroup, chn: i32, cfg: &MotionConfig) -> Result<MotionDetector> {
        check_not_enabled(
            group,
            "MotionDetector: create before enabling the FrameSource (libimp aborts otherwise)",
        )?;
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
        let chn = Chn::register(
            group,
            chn,
            "IMP_IVS_CreateMoveInterface",
            iface,
            sys::IMP_IVS_DestroyMoveInterface,
        )?;
        log::debug!(
            "imp: ivs move chn{} {}x{} {}x{} zones sense={}",
            chn.chn,
            cfg.width,
            cfg.height,
            cfg.cols,
            cfg.rows,
            cfg.sensitivity
        );
        Ok(MotionDetector {
            chn,
            zone_count: zones as u8,
            cols: cfg.cols as u8,
        })
    }

    pub fn start(&self) -> Result<()> {
        self.chn.start()
    }

    pub fn stop(&self) {
        self.chn.stop()
    }

    /// Wait up to `timeout_ms` for the next analysed frame. `Ok(None)` on timeout.
    pub fn poll(&self, timeout_ms: u32) -> Result<Option<MotionResult>> {
        let n = self.zone_count as usize;
        let zones = self.chn.poll(timeout_ms, |ptr| {
            // SAFETY: for a move-interface channel the result is an
            // IMP_IVS_MoveOutput, valid until ReleaseResult (after this closure).
            let out = unsafe { &*(ptr as *const sys::IMP_IVS_MoveOutput) };
            let mut zones = 0u64;
            for (i, &v) in out.retRoi.iter().take(n).enumerate() {
                if v != 0 {
                    zones |= 1 << i;
                }
            }
            zones
        })?;
        Ok(zones.map(|zones| MotionResult {
            zones,
            zone_count: self.zone_count,
            cols: self.cols,
        }))
    }
}

/// Settings for the block-level ("base move") detector.
#[derive(Debug, Clone, Copy)]
pub struct BlockMotionConfig {
    /// Frame size of the FrameSource feeding the IVS group.
    pub width: u32,
    pub height: u32,
    /// Analyse every (n+1)th frame.
    pub skip_frames: u32,
    /// Compare with the frame this many analysed frames back.
    pub reference: u32,
    /// Vendor sensitivity, 0 (least) ..= 3 (most).
    pub sensitivity: u8,
}

impl BlockMotionConfig {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            skip_frames: 2,
            reference: 1,
            sensitivity: 2,
        }
    }
}

/// Side of one block of a [`BlockMap`], in pixels of the analysed frame.
pub const BLOCK: u32 = 8;

/// One analysed frame from the block detector: a value per 8x8 block, row-major.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockMap {
    pub cols: u16,
    pub rows: u16,
    /// What libimp returned (`ret`, `datalen`), for diagnostics.
    pub ret: i32,
    pub reported_len: i32,
    pub data: Vec<u8>,
}

/// A block-level motion channel: where in the frame things moved, at 8x8
/// pixel resolution (the zone detector only says which of ≤52 zones did).
pub struct BlockMotionDetector {
    chn: Chn,
    cols: u16,
    rows: u16,
}

impl BlockMotionDetector {
    pub fn new(group: &IvsGroup, chn: i32, cfg: &BlockMotionConfig) -> Result<BlockMotionDetector> {
        check_not_enabled(
            group,
            "BlockMotionDetector: create before enabling the FrameSource (libimp aborts otherwise)",
        )?;
        if cfg.width < BLOCK || cfg.height < BLOCK {
            return Err(usage("BlockMotionDetector: need a frame size"));
        }
        let mut p = sys::IMP_IVS_BaseMoveParam::default();
        p.skipFrameCnt = cfg.skip_frames as i32;
        p.referenceNum = cfg.reference.max(1) as i32;
        p.sadMode = 0; // 8x8 blocks
        p.sense = cfg.sensitivity.min(3) as i32;
        p.frameInfo.width = cfg.width;
        p.frameInfo.height = cfg.height;
        let iface = unsafe { sys::IMP_IVS_CreateBaseMoveInterface(&mut p) };
        let chn = Chn::register(
            group,
            chn,
            "IMP_IVS_CreateBaseMoveInterface",
            iface,
            sys::IMP_IVS_DestroyBaseMoveInterface,
        )?;
        log::debug!(
            "imp: ivs base-move chn{} {}x{} sense={}",
            chn.chn,
            cfg.width,
            cfg.height,
            cfg.sensitivity
        );
        Ok(BlockMotionDetector {
            chn,
            cols: (cfg.width / BLOCK) as u16,
            rows: (cfg.height / BLOCK) as u16,
        })
    }

    pub fn start(&self) -> Result<()> {
        self.chn.start()
    }

    pub fn stop(&self) {
        self.chn.stop()
    }

    /// Wait up to `timeout_ms` for the next analysed frame. `Ok(None)` on
    /// timeout. The map is copied out (libimp reuses its buffer).
    pub fn poll(&self, timeout_ms: u32) -> Result<Option<BlockMap>> {
        let (cols, rows) = (self.cols, self.rows);
        self.chn.poll(timeout_ms, |ptr| {
            // SAFETY: for a base-move channel the result is an
            // IMP_IVS_BaseMoveOutput whose `data` holds `datalen` bytes, valid
            // until ReleaseResult (after this closure). Never trust datalen
            // beyond the block count we configured.
            let out = unsafe { &*(ptr as *const sys::IMP_IVS_BaseMoveOutput) };
            let want = cols as usize * rows as usize;
            let len = (out.datalen.max(0) as usize).min(want);
            let mut data = vec![0u8; want];
            if !out.data.is_null() {
                data[..len].copy_from_slice(unsafe { core::slice::from_raw_parts(out.data, len) });
            }
            BlockMap {
                cols,
                rows,
                ret: out.ret,
                reported_len: out.datalen,
                data,
            }
        })
    }
}
