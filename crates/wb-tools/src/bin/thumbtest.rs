//! Probe recording thumbnails: the JPEG channel chained after the motion
//! detectors (FrameSource 1 → IVS → encoder group 1). Takes N thumbnails a
//! second apart while the main stream runs, prints size and latency, keeps
//! the last in /tmp/thumb.jpg.
//!   thumbtest [count] [quality]
use std::time::{Duration, Instant};

use wb_core::{MotionSensor, VideoSource};
use wb_device_t31::{Config, MotionSettings, T31Camera, VideoSettings};

fn main() {
    wb_core::logger::init();
    let mut args = std::env::args().skip(1);
    let count: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(5);
    let quality: u8 = args.next().and_then(|s| s.parse().ok()).unwrap_or(wb_device_t31::THUMB_QUALITY);
    if let Err(e) = run(count, quality) {
        log::error!("{e}");
        std::process::exit(1);
    }
}

fn run(count: u32, quality: u8) -> wb_core::Result<()> {
    let mut cam = T31Camera::open(&Config {
        video: Some(VideoSettings::h264_1080p(30, 2000)),
        motion: Some(MotionSettings { thumb_quality: Some(quality), ..MotionSettings::default() }),
        ..Default::default()
    })?;
    let cpu0 = wb_os::process_cpu_time();
    let t0 = Instant::now();
    let mut taken = 0;
    let mut next = t0 + Duration::from_secs(2);
    let mut asked: Option<Instant> = None;
    while taken < count {
        // Keep the main stream and the detectors drained, as whiteboxd does.
        while cam.video().expect("video").next_frame(false)?.is_some() {}
        let m = cam.motion().expect("motion");
        let _ = m.poll(0)?;
        while m.poll_map(0)?.is_some() {}
        if asked.is_none() && Instant::now() >= next {
            m.request_thumbnail()?;
            asked = Some(Instant::now());
        }
        if let Some(a) = asked {
            if let Some(jpeg) = m.poll_thumbnail()? {
                println!("thumb {taken}: {} bytes in {:?} (q{quality})", jpeg.len(), a.elapsed());
                std::fs::write("/tmp/thumb.jpg", &jpeg)?;
                taken += 1;
                asked = None;
                next = Instant::now() + Duration::from_secs(1);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let secs = t0.elapsed().as_secs_f64();
    println!("cpu {:.1}% over {secs:.1} s", (wb_os::process_cpu_time() - cpu0).as_secs_f64() / secs * 100.0);
    Ok(())
}
