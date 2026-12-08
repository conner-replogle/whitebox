//! Live object detection diagnostic on FrameSource 1 (640×360 NV12 -> YOLO11n INT8).
//!
//! Usage: `detecttest [frames=10] [param=/usr/share/whitebox/yolo11n_int8.param] [bin=/usr/share/whitebox/yolo11n_int8.bin]`
use std::path::Path;
use std::time::Instant;

use wb_device_t31::{Config, T31Camera};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let count: u32 = args.first().and_then(|s| s.parse().ok()).unwrap_or(10);
    let param = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("/usr/share/whitebox/yolo11n_int8.param");
    let bin = args
        .get(2)
        .map(String::as_str)
        .unwrap_or("/usr/share/whitebox/yolo11n_int8.bin");

    let mut det = detect::Detector::open(Path::new(param), Path::new(bin), detect::Config::default())
        .unwrap_or_else(|e| {
            eprintln!("detect: open failed: {e}");
            std::process::exit(1);
        });

    let mut cfg = Config::default();
    cfg.video = None;
    cfg.motion = Some(wb_device_t31::MotionSettings::default());
    cfg.ptz = false;
    cfg.mic = None;
    cfg.speaker = None;
    cfg.night_vision = false;
    let mut cam = T31Camera::open(&cfg).unwrap_or_else(|e| {
        eprintln!("camera: open failed: {e}");
        std::process::exit(1);
    });
    let motion = cam.motion().expect("motion enabled");

    let mut nv12 = Vec::new();
    for i in 0..count {
        let t0 = Instant::now();
        let (w, h) = motion.snap_nv12(&mut nv12).expect("snap_nv12");
        let snap_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        let dets = det.detect_nv12(&nv12, w, h).expect("detect_nv12");
        let inf_ms = t1.elapsed().as_secs_f64() * 1000.0;
        print!("[{:02}] {}x{} snap={:.1}ms det={:.1}ms ->", i, w, h, snap_ms, inf_ms);
        if dets.is_empty() {
            println!(" (none)");
        } else {
            for d in &dets {
                print!(
                    " {:?}({:.0}% [{:.2},{:.2},{:.2},{:.2}])",
                    d.class,
                    d.score * 100.0,
                    d.x,
                    d.y,
                    d.w,
                    d.h
                );
            }
            println!();
        }
    }
}
