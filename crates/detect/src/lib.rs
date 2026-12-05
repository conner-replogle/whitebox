//! Safe on-camera object detector (FastestDet over MXU2-accelerated ncnn).
//!
//! Maps COCO 80-class detections down to the security-relevant classes
//! (`Person`, `Pet`, `Vehicle`), applies per-class thresholds and NMS, and
//! returns normalized `[0..1]` boxes.
//!
//! On non-MIPS hosts, [`Detector::open`] returns [`Error::Unsupported`] while
//! the class mapping and NMS post-processing stay fully testable on the host.
use std::fmt;
use std::path::Path;

/// Coarse detection class surfaced to the rest of the stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    Person,
    Pet,
    Vehicle,
}

/// One detected object, in fractions of the input frame (`0..=1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Detection {
    pub class: Class,
    pub score: f32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Detection {
    pub fn area(&self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }
}

/// Detector configuration and per-class confidence thresholds.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Model input width/height (FastestDet default: 352; 256 is faster).
    pub input_size: u32,
    pub person_thresh: f32,
    pub pet_thresh: f32,
    pub vehicle_thresh: f32,
    /// IoU threshold for per-class NMS.
    pub nms_iou: f32,
    /// Ignore tiny noisy boxes smaller than this fraction of frame area.
    pub min_area: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            input_size: 352,
            person_thresh: 0.55,
            pet_thresh: 0.50,
            vehicle_thresh: 0.55,
            nms_iou: 0.45,
            min_area: 0.002,
        }
    }
}

impl Config {
    fn thresh_for(&self, c: Class) -> f32 {
        match c {
            Class::Person => self.person_thresh,
            Class::Pet => self.pet_thresh,
            Class::Vehicle => self.vehicle_thresh,
        }
    }

    #[cfg(target_arch = "mips")]
    fn min_thresh(&self) -> f32 {
        self.person_thresh
            .min(self.pet_thresh)
            .min(self.vehicle_thresh)
    }
}

#[derive(Debug)]
pub enum Error {
    Unsupported,
    InvalidPath,
    InvalidFrame,
    LoadFailed,
    InferenceFailed(i32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => write!(f, "object detector is only built for mips camera targets"),
            Error::InvalidPath => write!(f, "model path contains a NUL byte or is not UTF-8"),
            Error::InvalidFrame => write!(f, "invalid NV12 frame size"),
            Error::LoadFailed => write!(f, "failed to load FastestDet model files"),
            Error::InferenceFailed(c) => write!(f, "detector inference failed ({c})"),
        }
    }
}

impl std::error::Error for Error {}

/// Map a COCO 80-class index to our security class set.
pub fn map_coco(coco_id: i32) -> Option<Class> {
    match coco_id {
        0 => Some(Class::Person),
        // bird(14), cat(15), dog(16), horse(17), sheep(18), cow(19), bear(21)
        14..=19 | 21 => Some(Class::Pet),
        // bicycle(1), car(2), motorcycle(3), bus(5), truck(7)
        1 | 2 | 3 | 5 | 7 => Some(Class::Vehicle),
        _ => None,
    }
}

/// Raw pre-NMS detection from the C++ runtime.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RawDet {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub coco_class: i32,
    pub score: f32,
}

/// Filter, map classes, drop tiny boxes, and apply per-class NMS.
pub fn postprocess(raw: &[RawDet], cfg: &Config) -> Vec<Detection> {
    let mut cands: Vec<Detection> = raw
        .iter()
        .filter_map(|r| {
            let class = map_coco(r.coco_class)?;
            if r.score < cfg.thresh_for(class) {
                return None;
            }
            let x1 = r.x1.clamp(0.0, 1.0);
            let y1 = r.y1.clamp(0.0, 1.0);
            let x2 = r.x2.clamp(0.0, 1.0);
            let y2 = r.y2.clamp(0.0, 1.0);
            let w = (x2 - x1).max(0.0);
            let h = (y2 - y1).max(0.0);
            if w * h < cfg.min_area {
                return None;
            }
            Some(Detection { class, score: r.score, x: x1, y: y1, w, h })
        })
        .collect();

    cands.sort_by(|a, b| b.score.total_cmp(&a.score));

    let mut out: Vec<Detection> = Vec::with_capacity(cands.len());
    for c in cands {
        let suppressed = out.iter().any(|k| k.class == c.class && iou(&c, k) > cfg.nms_iou);
        if !suppressed {
            out.push(c);
        }
    }
    out
}

fn iou(a: &Detection, b: &Detection) -> f32 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.w).min(b.x + b.w);
    let y2 = (a.y + a.h).min(b.y + b.h);
    let iw = (x2 - x1).max(0.0);
    let ih = (y2 - y1).max(0.0);
    let inter = iw * ih;
    let denom = a.area() + b.area() - inter;
    if denom <= 1e-6 { 0.0 } else { inter / denom }
}

#[cfg(target_arch = "mips")]
mod ffi {
    use super::RawDet;
    use std::ffi::c_char;

    #[repr(C)]
    pub struct wb_detector {
        _private: [u8; 0],
    }

    unsafe extern "C" {
        pub fn wb_detector_open(
            param_path: *const c_char,
            bin_path: *const c_char,
            input_size: i32,
        ) -> *mut wb_detector;
        pub fn wb_detector_close(det: *mut wb_detector);
        pub fn wb_detector_run_nv12(
            det: *mut wb_detector,
            nv12: *const u8,
            width: i32,
            height: i32,
            min_thresh: f32,
            out: *mut RawDet,
            max_out: i32,
        ) -> i32;
    }
}

/// Owned object detector handle (RAII, single-threaded use; `Send` so it can be
/// opened or moved onto a dedicated worker thread).
pub struct Detector {
    #[cfg(target_arch = "mips")]
    raw: *mut ffi::wb_detector,
    cfg: Config,
    buf: Vec<RawDet>,
}

// SAFETY: `wb_detector` owns its ncnn::Net, scratch buffer and unlocked pool
// allocators exclusively, with no thread-local state; moving ownership between
// threads (with `&mut self` for inference) is safe.
unsafe impl Send for Detector {}

impl Detector {
    /// Load `FastestDet` from `.param` and `.bin` paths.
    pub fn open(param: &Path, bin: &Path, cfg: Config) -> Result<Self, Error> {
        #[cfg(target_arch = "mips")]
        {
            use std::ffi::CString;
            let p = CString::new(param.to_str().ok_or(Error::InvalidPath)?)
                .map_err(|_| Error::InvalidPath)?;
            let b = CString::new(bin.to_str().ok_or(Error::InvalidPath)?)
                .map_err(|_| Error::InvalidPath)?;
            // SAFETY: `p` and `b` are valid NUL-terminated C strings.
            let raw = unsafe { ffi::wb_detector_open(p.as_ptr(), b.as_ptr(), cfg.input_size as i32) };
            if raw.is_null() {
                return Err(Error::LoadFailed);
            }
            log::info!(
                "detect: loaded {} ({}x{}, thresholds person={:.2} pet={:.2} vehicle={:.2})",
                param.display(),
                cfg.input_size,
                cfg.input_size,
                cfg.person_thresh,
                cfg.pet_thresh,
                cfg.vehicle_thresh
            );
            Ok(Self { raw, cfg, buf: vec![RawDet::default(); 64] })
        }
        #[cfg(not(target_arch = "mips"))]
        {
            let _ = (param, bin, cfg);
            Err(Error::Unsupported)
        }
    }

    /// Run detection on an NV12 frame (`width * height * 3 / 2` bytes, even dims).
    pub fn detect_nv12(&mut self, nv12: &[u8], width: u32, height: u32) -> Result<Vec<Detection>, Error> {
        let need = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(3))
            .map(|n| n / 2)
            .ok_or(Error::InvalidFrame)?;
        if width == 0 || height == 0 || (width & 1) != 0 || (height & 1) != 0 || nv12.len() < need {
            return Err(Error::InvalidFrame);
        }
        #[cfg(target_arch = "mips")]
        {
            // SAFETY: `self.raw` is a live `wb_detector`, `nv12` has at least
            // `width * height * 3 / 2` bytes, and `self.buf` has `buf.len()` slots.
            let n = unsafe {
                ffi::wb_detector_run_nv12(
                    self.raw,
                    nv12.as_ptr(),
                    width as i32,
                    height as i32,
                    self.cfg.min_thresh(),
                    self.buf.as_mut_ptr(),
                    self.buf.len() as i32,
                )
            };
            if n < 0 {
                return Err(Error::InferenceFailed(n));
            }
            Ok(postprocess(&self.buf[..n as usize], &self.cfg))
        }
        #[cfg(not(target_arch = "mips"))]
        {
            let _ = (&self.cfg, &self.buf);
            Err(Error::Unsupported)
        }
    }
}

#[cfg(target_arch = "mips")]
impl Drop for Detector {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `wb_detector_open` and is dropped once.
        unsafe { ffi::wb_detector_close(self.raw) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coco_mapping_covers_target_classes() {
        assert_eq!(map_coco(0), Some(Class::Person));
        assert_eq!(map_coco(15), Some(Class::Pet)); // cat
        assert_eq!(map_coco(16), Some(Class::Pet)); // dog
        assert_eq!(map_coco(14), Some(Class::Pet)); // bird
        assert_eq!(map_coco(2), Some(Class::Vehicle)); // car
        assert_eq!(map_coco(7), Some(Class::Vehicle)); // truck
        assert_eq!(map_coco(56), None); // chair
    }

    #[test]
    fn nms_suppresses_same_class_overlap_only() {
        let cfg = Config::default();
        let raw = [
            RawDet { x1: 0.1, y1: 0.1, x2: 0.5, y2: 0.5, coco_class: 0, score: 0.90 },
            RawDet { x1: 0.12, y1: 0.12, x2: 0.52, y2: 0.52, coco_class: 0, score: 0.75 },
            // Different class overlapping same area (e.g. person on bicycle) stays.
            RawDet { x1: 0.12, y1: 0.12, x2: 0.52, y2: 0.52, coco_class: 1, score: 0.80 },
            // Tiny noise box dropped.
            RawDet { x1: 0.0, y1: 0.0, x2: 0.01, y2: 0.01, coco_class: 2, score: 0.99 },
            // Non-target class dropped.
            RawDet { x1: 0.2, y1: 0.2, x2: 0.8, y2: 0.8, coco_class: 56, score: 0.95 },
        ];
        let out = postprocess(&raw, &cfg);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].class, Class::Person);
        assert_eq!(out[0].score, 0.90);
        assert_eq!(out[1].class, Class::Vehicle);
        assert_eq!(out[1].score, 0.80);
    }
}
