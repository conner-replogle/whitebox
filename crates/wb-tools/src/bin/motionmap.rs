//! Probe the block motion detector: for N seconds, print what libimp
//! returns (ret, datalen, value histogram) and an ASCII map once a second,
//! with the zone detector's verdict alongside. Wave at the camera.
//!   motionmap [seconds] [pan-steps]
//! With pan-steps, the camera pans that far and back halfway through (to
//! see what a move looks like to the detectors).
use std::time::{Duration, Instant};

use wb_core::{MotionSensor, Ptz, VideoSource};
use wb_device_t31::{Config, MotionSettings, T31Camera, VideoSettings};

fn main() {
    wb_core::logger::init();
    let mut args = std::env::args().skip(1);
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(15);
    let pan: i32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    if let Err(e) = run(secs, pan) {
        log::error!("{e}");
        std::process::exit(1);
    }
}

fn run(secs: u64, pan: i32) -> wb_core::Result<()> {
    let mut cam = T31Camera::open(&Config {
        video: Some(VideoSettings::h264_1080p(30, 2000)),
        motion: Some(MotionSettings::default()),
        ptz: pan != 0,
        ..Default::default()
    })?;
    let t0 = Instant::now();
    let mut next_print = t0;
    let mut maps = 0u32;
    let mut moved = false;
    let mut back = false;
    let mut hist = [0u32; 256];
    while t0.elapsed() < Duration::from_secs(secs) {
        let video = cam.video().expect("video");
        while video.next_frame(false)?.is_some() {}
        let el = t0.elapsed();
        if pan != 0 && !moved && el >= Duration::from_secs(secs / 2) {
            moved = true;
            println!("t={:5.2}s --- pan by {pan}", el.as_secs_f32());
            cam.ptz().unwrap().move_by(pan, 0)?;
        }
        if pan != 0 && moved && !back && el >= Duration::from_secs(secs / 2 + 4) {
            back = true;
            println!("t={:5.2}s --- pan back by {}", el.as_secs_f32(), -pan);
            cam.ptz().unwrap().move_by(-pan, 0)?;
        }
        let m = cam.motion().expect("motion");
        let zones = m.poll(0)?;
        let Some(map) = m.poll_blocks(30)? else { continue };
        maps += 1;
        let mut max = 0u8;
        let mut nonzero = 0u32;
        for &v in &map.data {
            hist[v as usize] += 1;
            max = max.max(v);
            nonzero += (v != 0) as u32;
        }
        let moving = pan != 0 && cam.ptz().and_then(|p| p.position().ok()).is_some_and(|p| p.moving);
        println!(
            "t={:5.2}s ret={} len={} {}x{} nonzero={nonzero} max={max}{} zones={:?}",
            el.as_secs_f32(),
            map.ret,
            map.reported_len,
            map.cols,
            map.rows,
            if moving { " [motor moving]" } else { "" },
            zones.map(|z| format!("{:016b}", z.zones))
        );
        if Instant::now() >= next_print {
            next_print += Duration::from_secs(1);
            // Two map rows per text line, values bucketed.
            for r in (0..map.rows as usize).step_by(2) {
                let line: String = (0..map.cols as usize)
                    .map(|c| {
                        let v = map.data[r * map.cols as usize + c].max(
                            map.data.get((r + 1) * map.cols as usize + c).copied().unwrap_or(0),
                        );
                        match v {
                            0 => '.',
                            1..=15 => ':',
                            16..=63 => '+',
                            64..=127 => '*',
                            _ => '#',
                        }
                    })
                    .collect();
                println!("  {line}");
            }
        }
    }
    let distinct: Vec<String> = hist
        .iter()
        .enumerate()
        .filter(|(_, &n)| n > 0)
        .map(|(v, n)| format!("{v}:{n}"))
        .collect();
    println!("done: {maps} maps in {secs}s; value histogram {}", distinct.join(" "));
    Ok(())
}
