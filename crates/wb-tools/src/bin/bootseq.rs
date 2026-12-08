//! One-off "robot waking up" show: the camera runs each motor end to end
//! (down, up, left, right) like a self-test, blipping at every move, returns
//! to where it started and says "complete" (Piper TTS, lessac
//! voice, embedded as 16 kHz mono s16le in assets/complete.s16le). Needs /dev/motor and
//! the speaker, so stop whiteboxd first:
//!   /etc/init.d/S95whitebox stop; /tmp/bootseq; /etc/init.d/S95whitebox start
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use wb_core::{AudioSink, Ptz};
use wb_device_t31::{AudioSettings, Config, T31Camera};

const SR: f32 = 16_000.0;

fn main() {
    wb_core::logger::init();
    if let Err(e) = run() {
        log::error!("{e}");
        std::process::exit(1);
    }
}

/// What a cue does when it fires.
#[derive(Clone, Copy)]
enum Sfx {
    Chirps,
    Blip,
}

/// A motor cue: no earlier than `t` seconds, and only once the previous move
/// has finished, move to a pose given as fractions of travel (`None` = the
/// start pose) at `speed` steps/s, and queue a sound.
struct Cue {
    t: f32,
    pose: Option<(f32, f32)>,
    speed: u32,
    sfx: Sfx,
}

fn run() -> wb_core::Result<()> {
    let mut cam = T31Camera::open(&Config {
        ptz: true,
        speaker: Some(AudioSettings { volume: Some(100), ..AudioSettings::default() }),
        ..Default::default()
    })?;
    let start = cam.ptz().unwrap().position()?;
    log::info!("start pose {start:?}");
    let (pmax, tmax) = (start.pan_max as f32, start.tilt_max as f32);

    let cues = [
        Cue { t: 0.0, pose: Some((0.5, 0.5)), speed: 900, sfx: Sfx::Blip },
        // Tilt test: all the way down, all the way up, back to level.
        Cue { t: 0.0, pose: Some((0.5, 0.0)), speed: 900, sfx: Sfx::Chirps },
        Cue { t: 0.0, pose: Some((0.5, 1.0)), speed: 900, sfx: Sfx::Blip },
        Cue { t: 0.0, pose: Some((0.5, 0.5)), speed: 900, sfx: Sfx::Blip },
        // Pan test: all the way left, all the way right, back to centre.
        Cue { t: 0.0, pose: Some((0.0, 0.5)), speed: 900, sfx: Sfx::Blip },
        Cue { t: 0.0, pose: Some((1.0, 0.5)), speed: 900, sfx: Sfx::Blip },
        Cue { t: 0.0, pose: Some((0.5, 0.5)), speed: 900, sfx: Sfx::Blip },
        // Back to where it was.
        Cue { t: 0.0, pose: None, speed: 900, sfx: Sfx::Blip },
    ];

    let frame = cam.speaker().unwrap().format().frame_samples as usize;
    let mut audio: Vec<i16> = Vec::new();
    let mut played = 0;
    let t0 = Instant::now();
    let mut next = 0;
    let mut idle_since: Option<Instant> = None;
    loop {
        let now = t0.elapsed().as_secs_f32();
        if next < cues.len() && now >= cues[next].t {
            let ptz = cam.ptz().unwrap();
            if ptz.position()?.moving {
                idle_since = None;
            } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(250) {
                if next > 0 {
                    let at = ptz.position()?;
                    log::info!("  reached ({},{})", at.pan, at.tilt);
                }
                let c = &cues[next];
                let (p, t) = match c.pose {
                    Some((p, t)) => ((p * pmax) as i32, (t * tmax) as i32),
                    None => (start.pan, start.tilt),
                };
                ptz.set_speed(c.speed)?;
                ptz.move_to(p, t)?;
                log::info!("{now:.2}s cue {next} -> ({p},{t})");
                // Start the cue's sound now, dropping whatever is still queued.
                let sfx = match c.sfx {
                    Sfx::Chirps => Some(chirps()),
                    Sfx::Blip => Some(blip()),
                };
                if let Some(s) = sfx {
                    audio = pcm(s);
                    played = 0;
                }
                next += 1;
                idle_since = None;
            }
        }
        if played < audio.len() {
            let end = (played + frame).min(audio.len());
            cam.speaker().unwrap().write(&audio[played..end], true)?; // paces the loop
            played = end;
        } else if next >= cues.len() {
            break;
        } else {
            // Keep the speaker fed with silence so timing stays steady.
            cam.speaker().unwrap().write(&vec![0; frame], true)?;
        }
    }
    let ptz = cam.ptz().unwrap();
    while ptz.position()?.moving {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let speech: Vec<i16> = include_bytes!("../../assets/complete.s16le")
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let spk = cam.speaker().unwrap();
    for c in speech.chunks(frame) {
        spk.write(c, true)?;
    }
    std::thread::sleep(Duration::from_millis(800)); // let the audio drain
    let ptz = cam.ptz().unwrap();
    log::info!("done, back at {:?}", ptz.position()?);
    Ok(())
}

// ---- sound ----------------------------------------------------------------

fn secs(s: f32) -> usize {
    (s * SR) as usize
}

/// Float samples (roughly -1..1) to speaker PCM.
fn pcm(v: Vec<f32>) -> Vec<i16> {
    v.iter().map(|x| (x * 25_000.0).clamp(-32_000.0, 32_000.0) as i16).collect()
}

/// A short, soft two-note "servo check" blip.
fn blip() -> Vec<f32> {
    let mut out = Vec::new();
    for f in [880.0, 1175.0] {
        out.extend(tone(f, 0.08, 0.12));
    }
    out
}

/// ~1.3 s of soft computer bleeps.
fn chirps() -> Vec<f32> {
    let notes = [660.0, 494.0, 880.0, 587.0, 784.0, 440.0, 1047.0, 698.0, 880.0, 1319.0];
    let mut out = Vec::new();
    for (k, &f) in notes.iter().enumerate() {
        out.extend(tone(f, if k % 3 == 2 { 0.13 } else { 0.08 }, 0.10));
        out.extend(vec![0.0; secs(0.035)]);
    }
    out
}

/// A sine tone with a 10 ms fade-in and a smooth fade-out (no clicks).
fn tone(f: f32, dur: f32, amp: f32) -> Vec<f32> {
    let len = secs(dur);
    (0..len)
        .map(|i| {
            let x = i as f32 / len as f32;
            let attack = (i as f32 / secs(0.01) as f32).min(1.0);
            let release = (1.0 - x) * (1.0 - x);
            (TAU * f * i as f32 / SR).sin() * attack * release * amp
        })
        .collect()
}
