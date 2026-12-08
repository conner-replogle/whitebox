//! Opus CPU benchmark on the camera.
//! 1. Capture N seconds of real mic audio (16 kHz mono, 20 ms frames).
//! 2. Offline: encode that clip at complexity 0/1/3/5/10 and decode it,
//!    timing CPU per 20 ms frame (CLOCK_PROCESS_CPUTIME_ID).
//! 3. Live: mic → encode in real time for N seconds at the chosen complexity
//!    and report whole-process CPU % (what the daemon will actually pay).
//!   opusbench [seconds] [live_complexity]
use std::time::{Duration, Instant};

use wb_core::{AudioSource, PcmFrame};
use wb_device_t31::{AudioSettings, Config, T31Camera};

fn cpu_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn main() {
    wb_core::logger::init();
    let mut a = std::env::args().skip(1);
    let secs: u64 = a.next().and_then(|s| s.parse().ok()).unwrap_or(10);
    let live_cx: u8 = a.next().and_then(|s| s.parse().ok()).unwrap_or(3);
    if let Err(e) = run(secs, live_cx) {
        log::error!("{e}");
        std::process::exit(1);
    }
}

fn run(secs: u64, live_cx: u8) -> Result<(), Box<dyn std::error::Error>> {
    let mut cam = T31Camera::open(&Config {
        mic: Some(AudioSettings::default()),
        ..Default::default()
    })?;
    let mic = cam.mic().expect("mic");

    // 1. capture a clip
    let mut clip: Vec<Vec<i16>> = Vec::new();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs.min(10)) {
        if let Some(f) = mic.read(100)? {
            if f.samples().len() == 320 {
                clip.push(f.samples().to_vec());
            }
        }
    }
    log::info!(
        "captured {} frames ({:.1} s) of mic audio",
        clip.len(),
        clip.len() as f64 * 0.02
    );

    // 2. offline encode/decode cost per complexity
    let mut out = vec![0u8; 1500];
    let mut pcm = vec![0i16; 320];
    for cx in [0u8, 1, 3, 5, 10] {
        let mut enc = opus::Encoder::new(&opus::EncoderConfig::voice_16k(cx))?;
        let mut dec = opus::Decoder::new(16_000, 1)?;
        let mut packets = Vec::with_capacity(clip.len());
        let c0 = cpu_ns();
        for f in &clip {
            let n = enc.encode(f, &mut out)?;
            packets.push(out[..n].to_vec());
        }
        let enc_ns = cpu_ns() - c0;
        let c1 = cpu_ns();
        for p in &packets {
            dec.decode(Some(p), &mut pcm)?;
        }
        let dec_ns = cpu_ns() - c1;
        let n = clip.len().max(1) as u64;
        let bytes: usize = packets.iter().map(Vec::len).sum();
        log::info!(
            "complexity {cx:2}: encode {:6.0} µs/frame ({:5.1}% of a core), decode {:5.0} µs/frame ({:4.1}%), {:5.1} kbps",
            enc_ns as f64 / n as f64 / 1000.0,
            enc_ns as f64 / n as f64 / 20_000_000.0 * 100.0,
            dec_ns as f64 / n as f64 / 1000.0,
            dec_ns as f64 / n as f64 / 20_000_000.0 * 100.0,
            bytes as f64 * 8.0 / (n as f64 * 0.02) / 1000.0
        );
    }

    // 3. live: capture + encode in real time, whole-process CPU
    let mut enc = opus::Encoder::new(&opus::EncoderConfig::voice_16k(live_cx))?;
    let (w0, c0) = (Instant::now(), cpu_ns());
    let (mut frames, mut bytes, mut worst_us) = (0u64, 0usize, 0u64);
    while w0.elapsed() < Duration::from_secs(secs) {
        let Some(f) = mic.read(100)? else { continue };
        let t = Instant::now();
        bytes += enc.encode(f.samples(), &mut out)?;
        worst_us = worst_us.max(t.elapsed().as_micros() as u64);
        frames += 1;
    }
    let wall = w0.elapsed().as_secs_f64();
    let cpu = (cpu_ns() - c0) as f64 / 1e9;
    log::info!(
        "LIVE complexity {live_cx}: {frames} frames in {wall:.1}s, process CPU {:.1}% (capture + encode), worst encode {worst_us} µs, {:.1} kbps",
        cpu / wall * 100.0,
        bytes as f64 * 8.0 / wall / 1000.0
    );
    Ok(())
}
