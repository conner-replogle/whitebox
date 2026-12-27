//! Bring-up test through the abstraction: open a T31 camera as a wb-core
//! device, pull frames zero-copy via `VideoSource`, write Annex-B H.264, and
//! (with --night) flip night vision on mid-capture and off again, logging
//! the light level, so the ISP/IR-cut/illuminator path is visible in the file.
//!
//!   h264dump [out.h264] [frames] [--night]     (stop raptor first)
use std::fs::File;
use std::io::Write;
use std::time::Instant;

use wb_core::{DayNight, EncodedFrame, NightVision, Snapshot, VideoSource};
use wb_device_t31::{Config, T31Camera, VideoSettings};

fn main() {
    wb_core::logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let night = args.iter().any(|a| a == "--night");
    let mut pos = args.iter().filter(|a| !a.starts_with("--"));
    let out = pos
        .next()
        .cloned()
        .unwrap_or_else(|| "/tmp/dump.h264".into());
    let frames: u32 = pos.next().and_then(|s| s.parse().ok()).unwrap_or(150);
    if let Err(e) = run(&out, frames, night) {
        log::error!("{e}");
        std::process::exit(1);
    }
}

fn run(out: &str, frames: u32, night: bool) -> wb_core::Result<()> {
    let mut cam = T31Camera::open(&Config {
        video: Some(VideoSettings::h264_1080p(30, 2000)),
        ptz: false,
        night_vision: night,
        ..Default::default()
    })?;
    if let Some(n) = cam.night() {
        n.set_mode(DayNight::Day)?;
        log::info!("light: {:?}", n.light_level()?);
    }

    let mut file = File::create(out)?;
    let (mut keys, mut bytes, mut contiguous, mut via_fd) = (0u32, 0usize, 0u32, 0u32);
    let mut scratch = Vec::new();
    let t0 = Instant::now();

    for i in 0..frames {
        if night && i > 0 && i % 30 == 0 {
            let n = cam.night().expect("night vision opened");
            log::info!("frame {i}: light {:?}", n.light_level()?);
        }
        if night && (i == frames / 3 || i == 2 * frames / 3) {
            let mode = if i == frames / 3 {
                DayNight::Night
            } else {
                DayNight::Day
            };
            let n = cam.night().expect("night vision opened");
            n.set_mode(mode)?;
            log::info!(
                "frame {i}: night vision -> {mode:?}, light {:?}",
                n.light_level()?
            );
        }
        let video = cam.video().expect("video opened");
        let mut readable = false;
        if let Some(fd) = video.ready_fd() {
            let mut p = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            readable = unsafe { libc::poll(&mut p, 1, 1000) } == 1;
        }
        let Some(frame) = video.next_frame(!readable)? else {
            continue;
        };
        via_fd += readable as u32;
        keys += frame.is_keyframe() as u32;
        match frame.as_contiguous() {
            Some(buf) => {
                contiguous += 1;
                bytes += buf.len();
                file.write_all(buf)?;
            }
            None => {
                scratch.clear();
                frame.copy_to(&mut scratch);
                bytes += scratch.len();
                file.write_all(&scratch)?;
            }
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    let t_snap = Instant::now();
    let jpg = cam.video().expect("video").snapshot_jpeg()?;
    std::fs::write("/tmp/snap.jpg", &jpg)?;
    log::info!(
        "snapshot: {} bytes in {:?} -> /tmp/snap.jpg",
        jpg.len(),
        t_snap.elapsed()
    );
    log::info!(
        "done: {frames} frames {secs:.2}s ({:.1} fps) {:.0} kbps keyframes={keys} contiguous={contiguous} via_fd={via_fd}",
        frames as f64 / secs,
        bytes as f64 * 8.0 / 1000.0 / secs
    );
    Ok(())
}
