//! Measure how far the picture moves per motor step (for motion tracking):
//! snap, pan by a known number of steps, snap, find the shift by matching
//! the centre of the two pictures; the same for tilt. Returns to the start.
//!   ptzcal [pan-steps] [tilt-steps]
use std::time::{Duration, Instant};

use wb_core::{Ptz, VideoSource};
use wb_device_t31::{Config, T31Camera, VideoSettings};

/// Downscale factor of the matched pictures (1920x1080 → 240x135).
const DS: usize = 8;

fn main() {
    wb_core::logger::init();
    let mut args = std::env::args().skip(1);
    let pan: i32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(200);
    let tilt: i32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(120);
    if let Err(e) = run(pan, tilt) {
        log::error!("{e}");
        std::process::exit(1);
    }
}

struct Pic {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

fn run(pan: i32, tilt: i32) -> wb_core::Result<()> {
    let mut cam = T31Camera::open(&Config {
        video: Some(VideoSettings::h264_1080p(30, 2000)),
        ptz: true,
        ..Default::default()
    })?;
    idle(&mut cam, Duration::from_secs(3))?; // AE settles
    let start = cam.ptz().unwrap().position()?;
    println!("start {start:?}");
    for (dp, dt) in [(pan, 0), (-pan, 0), (0, tilt), (0, -tilt)] {
        if dp == 0 && dt == 0 {
            continue;
        }
        let a = snap(&mut cam)?;
        let t = Instant::now();
        cam.ptz().unwrap().move_by(dp, dt)?;
        idle(&mut cam, Duration::from_millis(100))?;
        while cam.ptz().unwrap().position()?.moving {
            idle(&mut cam, Duration::from_millis(20))?;
        }
        let took = t.elapsed();
        let p = cam.ptz().unwrap().position()?;
        idle(&mut cam, Duration::from_millis(800))?;
        let b = snap(&mut cam)?;
        let (sx, sy, err) = shift(&a, &b);
        let (fx, fy) = ((sx * DS as i32) as f32, (sy * DS as i32) as f32);
        println!(
            "move ({dp:+},{dt:+}) took {took:?} now ({},{}): picture moved ({fx:+.0},{fy:+.0}) px of 1920x1080 (match err {err:.1})",
            p.pan, p.tilt
        );
        if dp != 0 && sx != 0 {
            println!("  pan:  {:.0} steps per frame width ({:.3} px/step)", dp as f32 * 1920.0 / -fx, -fx / dp as f32);
        }
        if dt != 0 && sy != 0 {
            println!("  tilt: {:.0} steps per frame height ({:.3} px/step)", dt as f32 * 1080.0 / fy, fy / dt as f32);
        }
    }
    cam.ptz().unwrap().move_to(start.pan, start.tilt)?;
    idle(&mut cam, Duration::from_secs(2))?;
    println!("back at {:?}", cam.ptz().unwrap().position()?);
    Ok(())
}

/// Keep the encoder drained for `d`.
fn idle(cam: &mut T31Camera, d: Duration) -> wb_core::Result<()> {
    let t = Instant::now();
    while t.elapsed() < d {
        let v = cam.video().unwrap();
        while v.next_frame(false)?.is_some() {}
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn snap(cam: &mut T31Camera) -> wb_core::Result<Pic> {
    let mut buf = Vec::new();
    let (w, h) = cam.video().unwrap().snap_luma(&mut buf)?;
    let (w, h) = (w as usize, h as usize);
    let (dw, dh) = (w / DS, h / DS);
    let mut px = vec![0u8; dw * dh];
    for y in 0..dh {
        for x in 0..dw {
            let mut s = 0u32;
            for yy in 0..DS {
                let row = &buf[(y * DS + yy) * w + x * DS..][..DS];
                s += row.iter().map(|&v| v as u32).sum::<u32>();
            }
            px[y * dw + x] = (s / (DS * DS) as u32) as u8;
        }
    }
    Ok(Pic { w: dw, h: dh, px })
}

/// The (dx, dy) that best maps `a`'s centre onto `b` (b(x+dx, y+dy) ≈ a(x, y)).
fn shift(a: &Pic, b: &Pic) -> (i32, i32, f32) {
    let (w, h) = (a.w as i32, a.h as i32);
    // Centre half of the picture: least lens distortion.
    let (x0, x1, y0, y1) = (w / 4, 3 * w / 4, h / 4, 3 * h / 4);
    let mut best = (0, 0, f32::MAX);
    for dy in -h / 4..=h / 4 {
        for dx in -w / 4..=w / 4 {
            let (mut sum, mut n) = (0u64, 0u64);
            for y in (y0..y1).step_by(2) {
                for x in (x0..x1).step_by(2) {
                    let (bx, by) = (x + dx, y + dy);
                    let va = a.px[(y * w + x) as usize] as i32;
                    let vb = b.px[(by * w + bx) as usize] as i32;
                    sum += (va - vb).unsigned_abs() as u64;
                    n += 1;
                }
            }
            let e = sum as f32 / n as f32;
            if e < best.2 {
                best = (dx, dy, e);
            }
        }
    }
    best
}
