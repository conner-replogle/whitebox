//! Mic + speaker bring-up: capture N seconds of mic audio to a raw PCM file
//! (16-bit mono) while reporting levels, then play a short 880 Hz beep.
//!   audiotest [seconds] [out.raw] [--no-beep]
use std::fs::File;
use std::io::Write;
use std::time::{Duration, Instant};

use wb_core::{AudioSink, AudioSource, PcmFrame};
use wb_device_t31::{AudioSettings, Config, T31Camera};

fn main() {
    wb_core::logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let beep = !args.iter().any(|a| a == "--no-beep");
    let mut pos = args.iter().filter(|a| !a.starts_with("--"));
    let secs: u64 = pos.next().and_then(|s| s.parse().ok()).unwrap_or(5);
    let out = pos.next().cloned().unwrap_or_else(|| "/tmp/mic.raw".into());
    if let Err(e) = run(secs, &out, beep) {
        log::error!("{e}");
        std::process::exit(1);
    }
}

fn run(secs: u64, out: &str, beep: bool) -> wb_core::Result<()> {
    let mut cam = T31Camera::open(&Config {
        mic: Some(AudioSettings::default()),
        speaker: beep.then(AudioSettings::default),
        ..Default::default()
    })?;
    let mut file = File::create(out)?;
    let t0 = Instant::now();
    let (mut frames, mut samples, mut last_report) = (0u32, 0usize, Instant::now());
    let (mut sumsq, mut peak) = (0f64, 0i32);
    let mic = cam.mic().expect("mic");
    let fmt = mic.format();
    let poll_ms: u32 = std::env::var("WB_POLL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    log::info!("polling the mic with timeout {poll_ms} ms");
    while t0.elapsed() < Duration::from_secs(secs) {
        let tp = Instant::now();
        let got = mic.read(poll_ms)?;
        if tp.elapsed() > Duration::from_millis(poll_ms as u64 + 50) {
            log::warn!("mic.read({poll_ms}) took {:?}", tp.elapsed());
        }
        let Some(f) = got else { continue };
        let s = f.samples();
        frames += 1;
        samples += s.len();
        for &v in s {
            sumsq += (v as f64) * (v as f64);
            peak = peak.max((v as i32).abs());
        }
        let bytes: Vec<u8> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
        file.write_all(&bytes)?;
        if last_report.elapsed() >= Duration::from_secs(1) {
            let rms = (sumsq / samples.max(1) as f64).sqrt();
            log::info!(
                "mic: {frames} frames, {} samples/frame, rms {:.0}, peak {peak}",
                s.len(),
                rms
            );
            last_report = Instant::now();
        }
    }
    let rate = samples as f64 / t0.elapsed().as_secs_f64();
    log::info!(
        "mic done: {frames} frames, {samples} samples ({rate:.0} samples/s; expected {}) -> {out}",
        fmt.sample_rate
    );

    if let Some(spk) = cam.speaker() {
        let sr = spk.format().sample_rate as f32;
        let tone: Vec<i16> = (0..(sr as usize / 2))
            .map(|i| {
                let env =
                    (i as f32 / 400.0).min(1.0) * ((sr as usize / 2 - i) as f32 / 400.0).min(1.0);
                ((i as f32 * 880.0 * std::f32::consts::TAU / sr).sin() * 6000.0 * env) as i16
            })
            .collect();
        for chunk in tone.chunks(spk.format().frame_samples as usize) {
            spk.write(chunk, true)?;
        }
        std::thread::sleep(Duration::from_millis(700)); // let it drain before teardown
        log::info!("speaker: played 0.5 s 880 Hz beep");
    }
    Ok(())
}
