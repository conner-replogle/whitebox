//! Run main video + hardware motion detection together for N seconds and
//! print zone maps and debounced motion events. Wave at the camera.
//!   motiontest [seconds]
use std::time::{Duration, Instant};

use wb_core::{EncodedFrame, MotionEvents, MotionEventsConfig, MotionSensor, VideoSource};
use wb_device_t31::{Config, MotionSettings, T31Camera, VideoSettings};

fn main() {
    wb_core::logger::init();
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    if let Err(e) = run(secs) {
        log::error!("{e}");
        std::process::exit(1);
    }
}

fn run(secs: u64) -> wb_core::Result<()> {
    let mut cam = T31Camera::open(&Config {
        video: Some(VideoSettings::h264_1080p(30, 2000)),
        motion: Some(MotionSettings::default()),
        ..Default::default()
    })?;
    let mut events = MotionEvents::new(MotionEventsConfig::default());
    let t0 = Instant::now();
    let (mut frames, mut samples) = (0u32, 0u32);
    let mut iter = 0u32;
    while t0.elapsed() < Duration::from_secs(secs) {
        iter += 1;
        let trace = iter <= 3;
        // Drain video so the encoder never stalls (we discard it here).
        let video = cam.video().expect("video");
        if trace {
            log::info!("iter {iter}: video drain");
        }
        while let Some(f) = video.next_frame(false)? {
            frames += 1;
            let _ = f.is_keyframe();
        }
        if trace {
            log::info!("iter {iter}: motion poll ({frames} frames so far)");
        }
        let polled = cam.motion().expect("motion").poll(20)?;
        if trace {
            log::info!("iter {iter}: motion poll returned {polled:?}");
        }
        if let Some(s) = polled {
            samples += 1;
            if s.zones != 0 {
                let map: String = (0..s.zone_count)
                    .map(|i| {
                        let c = if s.zones >> i & 1 == 1 { '#' } else { '.' };
                        if (i + 1) % s.cols == 0 && i + 1 < s.zone_count {
                            format!("{c}|")
                        } else {
                            c.to_string()
                        }
                    })
                    .collect();
                log::info!(
                    "t={:5.1}s motion {:3}‰ [{map}]",
                    t0.elapsed().as_secs_f32(),
                    s.permille()
                );
            }
            if let Some(tr) = events.update(t0.elapsed(), s.permille()) {
                log::info!("EVENT {tr:?}");
            }
        } else if let Some(tr) = events.update(t0.elapsed(), 0) {
            log::info!("EVENT {tr:?}");
        }
    }
    log::info!("done: {frames} video frames, {samples} motion samples in {secs}s");
    Ok(())
}
