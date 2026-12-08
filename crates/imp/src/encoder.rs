use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::os::fd::RawFd;
use std::rc::{Rc, Weak};

use imp_sys as sys;

use crate::error::{check, teardown, Result};
use crate::framesource::FsInner;
use crate::system::{System, SystemInner};

// ───────────────────────────── groups ─────────────────────────────

pub(crate) struct GroupInner {
    grp: i32,
    /// The FrameSource at the root of the chain feeding this group (set by
    /// `Binding`), so whatever is torn down first can stop the source.
    pub(crate) source: RefCell<Weak<FsInner>>,
    _sys: Rc<SystemInner>,
}

impl GroupInner {
    fn stop_source(&self) {
        if let Some(fs) = self.source.borrow().upgrade() {
            fs.disable();
        }
    }
}

impl Drop for GroupInner {
    fn drop(&mut self) {
        teardown("IMP_Encoder_DestroyGroup", unsafe {
            sys::IMP_Encoder_DestroyGroup(self.grp)
        });
    }
}

/// An encoder group: the bind target for one FrameSource, holding one or
/// more channels (e.g. H.264 + JPEG snapshots).
pub struct EncoderGroup {
    pub(crate) inner: Rc<GroupInner>,
}

impl EncoderGroup {
    pub fn new(system: &System, grp: i32) -> Result<EncoderGroup> {
        check("IMP_Encoder_CreateGroup", unsafe {
            sys::IMP_Encoder_CreateGroup(grp)
        })?;
        Ok(EncoderGroup {
            inner: Rc::new(GroupInner {
                grp,
                source: RefCell::new(Weak::new()),
                _sys: system.inner.clone(),
            }),
        })
    }

    pub fn group(&self) -> i32 {
        self.inner.grp
    }
}

impl crate::bind::sealed::Sealed for EncoderGroup {}
#[allow(private_interfaces)]
impl crate::bind::BindPoint for EncoderGroup {
    fn cell(&self) -> sys::IMPCell {
        sys::IMPCell {
            deviceID: sys::DEV_ID_ENC,
            groupID: self.inner.grp,
            outputID: 0,
        }
    }
    fn node(&self) -> Rc<dyn crate::bind::Node> {
        self.inner.clone()
    }
    fn root_source(&self) -> Option<Rc<FsInner>> {
        self.inner.source.borrow().upgrade()
    }
}

impl crate::bind::Node for GroupInner {
    fn root_slot(&self) -> Option<&RefCell<Weak<FsInner>>> {
        Some(&self.source)
    }
}

// ──────────────────────────── channels ────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
    /// Still images (one pack per frame, a complete JPEG file).
    Jpeg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateControl {
    Cbr,
    Vbr,
    CappedVbr,
    CappedQuality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Baseline,
    Main,
    High,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoConfig {
    pub codec: Codec,
    pub profile: Profile,
    pub rc: RateControl,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Frames between IDRs. Long GOPs are fine: we request IDRs on demand.
    pub gop: u32,
    pub bitrate_kbps: u32,
}

impl VideoConfig {
    pub fn h264(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Self {
        Self {
            codec: Codec::H264,
            profile: Profile::High,
            // CappedVbr keeps sustained bitrate and I-frame bursts bounded for
            // 2.4 GHz Wi-Fi (CappedQuality let 1080p keyframes spike to ~200 KB
            // / ~170 RTP packets and blew past the target bitrate by 60%).
            rc: RateControl::CappedVbr,
            width,
            height,
            fps,
            gop: fps * 2,
            bitrate_kbps,
        }
    }

    fn profile_raw(&self) -> sys::IMPEncoderProfile {
        match (self.codec, self.profile) {
            (Codec::Jpeg, _) => sys::IMP_ENC_PROFILE_JPEG,
            (Codec::H265, _) => sys::IMP_ENC_PROFILE_HEVC_MAIN,
            (Codec::H264, Profile::Baseline) => sys::IMP_ENC_PROFILE_AVC_BASELINE,
            (Codec::H264, Profile::Main) => sys::IMP_ENC_PROFILE_AVC_MAIN,
            (Codec::H264, Profile::High) => sys::IMP_ENC_PROFILE_AVC_HIGH,
        }
    }

    fn rc_raw(&self) -> sys::IMPEncoderRcMode {
        match self.rc {
            RateControl::Cbr => sys::IMP_ENC_RC_MODE_CBR,
            RateControl::Vbr => sys::IMP_ENC_RC_MODE_VBR,
            RateControl::CappedVbr => sys::IMP_ENC_RC_MODE_CAPPED_VBR,
            RateControl::CappedQuality => sys::IMP_ENC_RC_MODE_CAPPED_QUALITY,
        }
    }
}

/// One hardware encoder channel registered in a group.
///
/// Frames are pulled with [`Encoder::get_stream`], which borrows the channel
/// mutably: at most one frame is outstanding and frames are returned in
/// order, which is what libimp requires.
pub struct Encoder {
    chn: i32,
    codec: Codec,
    receiving: Cell<bool>,
    grp: Rc<GroupInner>,
    _not_send: PhantomData<*const ()>,
}

impl Encoder {
    pub fn new(group: &EncoderGroup, chn: i32, cfg: &VideoConfig) -> Result<Encoder> {
        if cfg.codec == Codec::Jpeg {
            return Err(crate::error::usage(
                "Encoder::new: use Encoder::new_jpeg for JPEG",
            ));
        }
        let mut attr = sys::IMPEncoderChnAttr::default();
        unsafe {
            check(
                "IMP_Encoder_SetDefaultParam",
                sys::IMP_Encoder_SetDefaultParam(
                    &mut attr,
                    cfg.profile_raw(),
                    cfg.rc_raw(),
                    cfg.width as u16,
                    cfg.height as u16,
                    cfg.fps,
                    1,
                    cfg.gop,
                    1,  // uMaxSameSenceCnt=1: honour gop (2 s) instead of stretching to 4 s
                    -1, // initial QP: let the SDK choose
                    cfg.bitrate_kbps,
                ),
            )?;
            // Cap max bitrate and single-frame (I-frame) size in kbits so
            // keyframes stay ~60-85 KB (~50-75 RTP pkts) instead of 200 KB
            // bursts that overflow 2.4 GHz Wi-Fi and stall WebRTC decoders.
            let max_bitrate = (cfg.bitrate_kbps * 5 / 4).max(cfg.bitrate_kbps);
            let max_pic_kbits = (cfg.bitrate_kbps / 3).max(400);
            match cfg.rc {
                RateControl::CappedVbr => {
                    let rc = &mut attr.rcAttr.attrRcMode.__bindgen_anon_1.attrCappedVbr;
                    rc.uMaxBitRate = max_bitrate;
                    rc.uMaxPictureSize = max_pic_kbits;
                }
                RateControl::CappedQuality => {
                    let rc = &mut attr.rcAttr.attrRcMode.__bindgen_anon_1.attrCappedQuality;
                    rc.uMaxBitRate = max_bitrate;
                    rc.uMaxPictureSize = max_pic_kbits;
                }
                RateControl::Cbr => {
                    let rc = &mut attr.rcAttr.attrRcMode.__bindgen_anon_1.attrCbr;
                    rc.uMaxPictureSize = max_pic_kbits;
                }
                RateControl::Vbr => {
                    let rc = &mut attr.rcAttr.attrRcMode.__bindgen_anon_1.attrVbr;
                    rc.uMaxBitRate = max_bitrate;
                    rc.uMaxPictureSize = max_pic_kbits;
                }
            }
            check(
                "IMP_Encoder_CreateChn",
                sys::IMP_Encoder_CreateChn(chn, &mut attr),
            )?;
            let r = sys::IMP_Encoder_RegisterChn(group.inner.grp, chn);
            if r != 0 {
                teardown("IMP_Encoder_DestroyChn", sys::IMP_Encoder_DestroyChn(chn));
                return Err(crate::Error {
                    op: "IMP_Encoder_RegisterChn",
                    code: r,
                });
            }
        }
        log::debug!(
            "imp: enc{chn} {:?} {}x{}@{} {}kbps gop={}",
            cfg.codec,
            cfg.width,
            cfg.height,
            cfg.fps,
            cfg.bitrate_kbps,
            cfg.gop
        );
        Ok(Encoder {
            chn,
            codec: cfg.codec,
            receiving: Cell::new(false),
            grp: group.inner.clone(),
            _not_send: PhantomData,
        })
    }

    /// A JPEG channel in an existing group (shares the group's source, e.g.
    /// alongside H.264). Quality 1..=98. Create it before the source is
    /// enabled; call [`start`](Self::start) only while you want snapshots.
    /// `fps` is the source's rate: libimp paces a JPEG channel to it, so a
    /// lower one delays a snapshot (at 1, every grab after the first waited
    /// about a second).
    pub fn new_jpeg(
        group: &EncoderGroup,
        chn: i32,
        width: u32,
        height: u32,
        fps: u32,
        quality: u8,
    ) -> Result<Encoder> {
        let mut attr = sys::IMPEncoderChnAttr::default();
        unsafe {
            check(
                "IMP_Encoder_SetDefaultParam(jpeg)",
                sys::IMP_Encoder_SetDefaultParam(
                    &mut attr,
                    sys::IMP_ENC_PROFILE_JPEG,
                    sys::IMP_ENC_RC_MODE_FIXQP,
                    width as u16,
                    height as u16,
                    fps.max(1),
                    1,
                    0,
                    0,
                    quality.clamp(1, 98) as i32,
                    0,
                ),
            )?;
            check(
                "IMP_Encoder_CreateChn",
                sys::IMP_Encoder_CreateChn(chn, &mut attr),
            )?;
            let r = sys::IMP_Encoder_RegisterChn(group.inner.grp, chn);
            if r != 0 {
                teardown("IMP_Encoder_DestroyChn", sys::IMP_Encoder_DestroyChn(chn));
                return Err(crate::Error {
                    op: "IMP_Encoder_RegisterChn",
                    code: r,
                });
            }
        }
        log::debug!("imp: enc{chn} JPEG {width}x{height} q{quality}");
        Ok(Encoder {
            chn,
            codec: Codec::Jpeg,
            receiving: Cell::new(false),
            grp: group.inner.clone(),
            _not_send: PhantomData,
        })
    }

    /// Grab one JPEG: start receiving, take a frame, stop. Returns an owned
    /// copy (snapshots outlive the borrow by design).
    pub fn snapshot(&mut self, timeout_ms: u32) -> Result<Vec<u8>> {
        if self.codec != Codec::Jpeg {
            return Err(crate::error::usage("snapshot: not a JPEG channel"));
        }
        let was_running = self.receiving.get();
        self.start()?;
        let result = (|| {
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
            loop {
                if let Some(frame) = self.get_stream(false)? {
                    let mut out = Vec::with_capacity(frame.len());
                    frame.copy_into(&mut out);
                    return Ok(out);
                }
                if std::time::Instant::now() >= deadline {
                    return Err(crate::Error {
                        op: "snapshot: timeout",
                        code: -110,
                    });
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        })();
        if !was_running {
            self.stop();
        }
        result
    }

    pub fn channel(&self) -> i32 {
        self.chn
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Start accepting frames from the bound source.
    pub fn start(&self) -> Result<()> {
        if !self.receiving.get() {
            check("IMP_Encoder_StartRecvPic", unsafe {
                sys::IMP_Encoder_StartRecvPic(self.chn)
            })?;
            self.receiving.set(true);
        }
        Ok(())
    }

    pub fn stop(&self) {
        if self.receiving.replace(false) {
            teardown("IMP_Encoder_StopRecvPic", unsafe {
                sys::IMP_Encoder_StopRecvPic(self.chn)
            });
        }
    }

    /// A pollable fd that becomes readable when a frame is ready. Poll it,
    /// never read it (libimp consumes the counter inside `GetStream`).
    pub fn fd(&self) -> Result<RawFd> {
        let fd = unsafe { sys::IMP_Encoder_GetFd(self.chn) };
        if fd < 0 {
            Err(crate::Error {
                op: "IMP_Encoder_GetFd",
                code: fd,
            })
        } else {
            Ok(fd)
        }
    }

    /// Wait up to `timeout_ms` for a frame. `Ok(false)` on timeout.
    pub fn wait(&self, timeout_ms: u32) -> Result<bool> {
        Ok(unsafe { sys::IMP_Encoder_PollingStream(self.chn, timeout_ms) } == 0)
    }

    /// Take the next encoded frame. Zero-copy: the returned [`Stream`]
    /// borrows encoder memory and gives it back on drop.
    ///
    /// With `block = false`, returns `Ok(None)` when no frame is ready.
    /// Vendor quirk handled here: libimp's `GetStream(.., false)` still does
    /// a blocking `read()` on its eventfd, so readiness is checked with a
    /// zero-timeout `poll()` first (which does not consume the counter).
    pub fn get_stream(&mut self, block: bool) -> Result<Option<Stream<'_>>> {
        if !block && !self.ready_now()? {
            return Ok(None);
        }
        let mut raw = sys::IMPEncoderStream::default();
        let r = unsafe { sys::IMP_Encoder_GetStream(self.chn, &mut raw, 1) };
        if r != 0 {
            return Err(crate::Error {
                op: "IMP_Encoder_GetStream",
                code: r,
            });
        }
        let stream = Stream {
            chn: self.chn,
            codec: self.codec,
            raw,
            _enc: PhantomData,
        };
        // Every slice we hand out is built from these vendor-supplied numbers, so
        // a frame whose packs do not fit its buffer is dropped (and released by
        // Drop) here, before anything can read past the mapping. Seen once on
        // T31 hardware: a ~1.9 GB "frame" that aborted the daemon on allocation.
        // libimp writes C bools that are not 0/1 (see imp-sys/wrapper.h); they
        // are plain bytes now. Note the first one seen, as evidence.
        if stream.raw.isVI > 1 || stream.packs_raw().iter().any(|p| p.frameEnd > 1) {
            static SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
            if !SEEN.swap(true, core::sync::atomic::Ordering::Relaxed) {
                log::info!(
                    "imp: libimp wrote non-0/1 C bools (isVI {}, frameEnd {:?}); read as bytes",
                    stream.raw.isVI,
                    stream.packs_raw().iter().map(|p| p.frameEnd).collect::<Vec<_>>()
                );
            }
        }
        if let Err(why) = stream.validate() {
            log::warn!(
                "imp: encoder chn {}: dropping malformed frame seq {} ({why}; {} packs, buffer {} bytes)",
                self.chn,
                stream.raw.seq,
                stream.raw.packCount,
                stream.raw.streamSize
            );
            return Ok(None);
        }
        Ok(Some(stream))
    }

    fn ready_now(&self) -> Result<bool> {
        let fd = self.fd()?;
        let mut p = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, zero timeout.
        let n = unsafe { libc::poll(&mut p, 1, 0) };
        Ok(n == 1 && p.revents & libc::POLLIN != 0)
    }

    pub fn request_idr(&self) -> Result<()> {
        check("IMP_Encoder_RequestIDR", unsafe {
            sys::IMP_Encoder_RequestIDR(self.chn)
        })
    }

    /// Change bitrate live (kbps). Max is set to 4/3 of target, as raptor does.
    pub fn set_bitrate_kbps(&self, kbps: u32) -> Result<()> {
        let bps = (kbps as i32).saturating_mul(1000);
        check("IMP_Encoder_SetChnBitRate", unsafe {
            sys::IMP_Encoder_SetChnBitRate(self.chn, bps, bps / 3 * 4)
        })
    }

    pub fn set_gop(&self, frames: u32) -> Result<()> {
        check("IMP_Encoder_SetChnGopLength", unsafe {
            sys::IMP_Encoder_SetChnGopLength(self.chn, frames as i32)
        })
    }

    pub fn set_fps(&self, fps: u32) -> Result<()> {
        let mut r = sys::IMPEncoderFrmRate {
            frmRateNum: fps,
            frmRateDen: 1,
        };
        check("IMP_Encoder_SetChnFrmRate", unsafe {
            sys::IMP_Encoder_SetChnFrmRate(self.chn, &mut r)
        })
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // Vendor order: stop receiving, idle the source, unregister, destroy.
        self.stop();
        self.grp.stop_source();
        unsafe {
            teardown(
                "IMP_Encoder_UnRegisterChn",
                sys::IMP_Encoder_UnRegisterChn(self.chn),
            );
            teardown(
                "IMP_Encoder_DestroyChn",
                sys::IMP_Encoder_DestroyChn(self.chn),
            );
        }
    }
}

// ───────────────────────────── frames ─────────────────────────────

/// One encoded frame, borrowed from encoder memory. Released on drop.
pub struct Stream<'a> {
    chn: i32,
    codec: Codec,
    raw: sys::IMPEncoderStream,
    _enc: PhantomData<&'a mut Encoder>,
}

/// One NAL unit (Annex-B, with start code) inside a [`Stream`].
#[derive(Debug, Clone, Copy)]
pub struct Pack<'a> {
    /// The bytes. `second` is non-empty only if the pack wraps around the end
    /// of the encoder's circular buffer (not observed on T31, but handled).
    pub first: &'a [u8],
    pub second: &'a [u8],
    /// Capture timestamp in µs (libimp clock).
    pub timestamp_us: i64,
    /// Raw NAL type (H.264 or H.265 numbering depending on the codec).
    pub nal_type: u32,
    pub frame_end: bool,
}

impl Pack<'_> {
    pub fn len(&self) -> usize {
        self.first.len() + self.second.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Sanity caps for one encoded frame. A 1080p H.264/H.265 I-frame is a few
/// hundred KB; the T31 stream ring is a few MB.
const MAX_FRAME_BYTES: usize = 4 << 20;
const MAX_STREAM_BUFFER: usize = 32 << 20;
const MAX_PACKS: u32 = 64;

impl<'a> Stream<'a> {
    /// Check the vendor's pack table against its buffer before any slice is
    /// made from it. `packs`/`contiguous` rely on this having passed.
    fn validate(&self) -> core::result::Result<(), &'static str> {
        let size = self.raw.streamSize as usize;
        if self.raw.packCount == 0 {
            return Ok(());
        }
        if self.raw.packCount > MAX_PACKS {
            return Err("too many packs");
        }
        if self.raw.pack.is_null() || self.raw.virAddr == 0 {
            return Err("null pack table or buffer");
        }
        if size > MAX_STREAM_BUFFER {
            return Err("implausible buffer size");
        }
        let mut total = 0usize;
        for p in self.packs_raw() {
            let (off, len) = (p.offset as usize, p.length as usize);
            if len > MAX_FRAME_BYTES || (size != 0 && (off >= size || len > size)) {
                return Err("pack outside the stream buffer");
            }
            total += len;
        }
        if total > MAX_FRAME_BYTES {
            return Err("frame too large");
        }
        Ok(())
    }

    fn packs_raw(&self) -> &[sys::IMPEncoderPack] {
        if self.raw.pack.is_null() || self.raw.packCount == 0 {
            return &[];
        }
        // SAFETY: libimp returned `packCount` packs at `pack`, valid until release.
        unsafe { core::slice::from_raw_parts(self.raw.pack, self.raw.packCount as usize) }
    }

    /// The frame's NAL units, in order, as zero-copy slices.
    pub fn packs(&self) -> impl Iterator<Item = Pack<'_>> + '_ {
        let base = self.raw.virAddr as usize as *const u8;
        let size = self.raw.streamSize as usize;
        let codec = self.codec;
        self.packs_raw().iter().map(move |p| {
            let (off, len) = (p.offset as usize, p.length as usize);
            // SAFETY: virAddr..virAddr+streamSize is the mapped stream buffer,
            // held by us until ReleaseStream. Bounds are clamped to it.
            let (first, second) = unsafe {
                if size == 0 || off + len <= size {
                    (core::slice::from_raw_parts(base.add(off), len), &[][..])
                } else {
                    let head = size.saturating_sub(off);
                    (
                        core::slice::from_raw_parts(base.add(off.min(size)), head),
                        core::slice::from_raw_parts(base, (len - head).min(size)),
                    )
                }
            };
            let nal_type = unsafe {
                match codec {
                    Codec::H264 | Codec::Jpeg => p.nalType.h264NalType,
                    Codec::H265 => p.nalType.h265NalType,
                }
            } as u32;
            Pack {
                first,
                second,
                timestamp_us: p.timestamp,
                nal_type,
                frame_end: p.frameEnd != 0,
            }
        })
    }

    /// The whole frame as one slice, if its packs are contiguous in memory
    /// (the normal case on T31). This is the zero-copy fast path.
    pub fn contiguous(&self) -> Option<&[u8]> {
        let packs = self.packs_raw();
        let first = packs.first()?;
        let mut end = first.offset as usize;
        for p in packs {
            if p.offset as usize != end {
                return None;
            }
            end += p.length as usize;
        }
        let size = self.raw.streamSize as usize;
        let start = first.offset as usize;
        if (size != 0 && end > size) || end - start > MAX_FRAME_BYTES {
            return None;
        }
        // SAFETY: as in `packs`.
        Some(unsafe {
            core::slice::from_raw_parts(
                (self.raw.virAddr as usize as *const u8).add(start),
                end - start,
            )
        })
    }

    /// Append the frame (Annex-B) to `out`. Use when not contiguous, or to keep a copy.
    pub fn copy_into(&self, out: &mut Vec<u8>) {
        for p in self.packs() {
            out.extend_from_slice(p.first);
            out.extend_from_slice(p.second);
        }
    }

    pub fn len(&self) -> usize {
        self.packs().map(|p| p.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Capture timestamp (µs) of the first pack.
    pub fn timestamp_us(&self) -> i64 {
        self.packs_raw().first().map(|p| p.timestamp).unwrap_or(0)
    }

    /// Encoder frame sequence number.
    pub fn seq(&self) -> u32 {
        self.raw.seq
    }

    /// True if the frame contains an IDR (H.264 type 5, H.265 IDR_W_RADL/N_LP).
    pub fn is_keyframe(&self) -> bool {
        self.packs().any(|p| match self.codec {
            Codec::H264 => p.nal_type == sys::IMP_H264_NAL_SLICE_IDR as u32,
            Codec::H265 => p.nal_type == 19 || p.nal_type == 20,
            Codec::Jpeg => true,
        })
    }
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        teardown("IMP_Encoder_ReleaseStream", unsafe {
            sys::IMP_Encoder_ReleaseStream(self.chn, &mut self.raw)
        });
    }
}
