//! whiteboxd: the whitebox camera daemon for the Wyze Cam Pan v3.
//!
//! Live 1080p H.264 + Opus to paired iPhones over P2P WebRTC (str0m),
//! signaling through the cloud hub in sealed boxes (wb-proto `whitebox.v2`,
//! docs/security.md), continuous recording with motion bookmarks, per-viewer
//! playback over a second track pair, talk-back to the speaker, and PTZ /
//! night-vision / device control on a data channel.
//! Configuration: environment (normally `/etc/whitebox/env`), see `Settings`.
//!
//! Setup: a new camera (or one whose button was held for 5 s) reads a setup
//! code shown by the iPhone app through its lens (setup.rs).
#![forbid(unsafe_code)]

/// Logs a stack trace before an absurd allocation aborts us (see wb_os::ProbeAlloc).
#[global_allocator]
static ALLOC: wb_os::ProbeAlloc = wb_os::ProbeAlloc;

mod detect;
mod devmode;
mod media;
mod motion;
mod notify;
mod ota;
mod peer;
mod playback;
mod prefs;
mod privacy;
mod setup;
mod signaling;
mod stun;
mod thumbs;

use std::path::PathBuf;
use std::time::Duration;

use media::Options;
use wb_device_t31::{AudioSettings, Config, MotionSettings, PanV3, VideoSettings};
use wb_media::{Recorder, RecorderConfig};
use wb_proto::NightMode;

struct Settings {
    server: String,
    name: String,
    identity: PathBuf,
    devices: PathBuf,
    /// Legacy relay credential; `None`: sign in with the camera's identity key.
    token: Option<String>,
    fps: u32,
    bitrate_kbps: u32,
    motion: bool,
    talkback: bool,
    /// Mic input volume (-30..=120, vendor scale) and analog gain (0..=31).
    mic_volume: i32,
    mic_gain: i32,
    /// Speaker output volume (-30..=120, 60 = unity, 0.5 dB/step) and analog gain (0..=31, 26 = 0 dB, 1.5 dB/step).
    speaker_volume: i32,
    speaker_gain: i32,
    rec: Option<RecorderConfig>,
    options: Options,
}

impl Settings {
    fn from_env() -> Result<Self, String> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let num = |k: &str, d: u64| env(k).and_then(|v| v.parse().ok()).unwrap_or(d);
        let on = |k: &str, d: bool| env(k).map_or(d, |v| !matches!(v.as_str(), "0" | "false" | "off"));
        let server = env("WB_SERVER").ok_or("WB_SERVER not set (e.g. https://whitebox-cloud.<acct>.workers.dev)")?;
        let token_file = env("WB_TOKEN_FILE").unwrap_or_else(|| "/etc/whitebox/token".into());
        // A camera paired under the relay's legacy name keeps its bearer
        // token; any other signs in with its identity key (hubauth.rs).
        let token = match env("WB_TOKEN") {
            Some(t) => Some(t),
            None => match std::fs::read_to_string(&token_file) {
                Ok(t) if !t.trim().is_empty() => Some(t.trim().to_string()),
                Ok(_) => None,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("{token_file}: {e}")),
            },
        };
        let night = match env("WB_NIGHT").as_deref() {
            Some("day") => NightMode::Day,
            Some("night") => NightMode::Night,
            _ => NightMode::Auto,
        };
        let (fps, bitrate_kbps) = (num("WB_FPS", 30) as u32, num("WB_BITRATE", 2000) as u32);
        // Recording: on when a store directory is given (an SD card mount, or tmpfs for testing).
        // Default budget: the whole filesystem minus WB_REC_FREE_MB; WB_REC_MB caps it.
        // Unless WB_REC_ON_ROOTFS=1 the store is never written on the root filesystem,
        // so a missing SD card pauses recording instead of filling the flash.
        let rec = env("WB_REC_DIR").map(|dir| {
            use std::os::unix::fs::MetadataExt;
            let mut c = RecorderConfig::new(
                PathBuf::from(dir),
                Duration::from_secs(num("WB_REC_SECS", 60)),
                env("WB_REC_MB").and_then(|v| v.parse::<u64>().ok()).map_or(u64::MAX, |mb| mb << 20),
            );
            c.min_free_bytes = num("WB_REC_FREE_MB", 512) << 20;
            c.free_bytes = Some(|p| wb_os::fs_space(p).ok().map(|s| s.avail));
            c.on_thread_start = Some(|| wb_os::set_thread_nice(5));
            if !on("WB_REC_ON_ROOTFS", false) {
                c.guard_dev = std::fs::metadata("/").ok().map(|m| m.dev());
            }
            c
        });
        // Recordings are sealed with a key kept on the flash (never on the
        // card): a card taken from the camera can't be watched.
        let mut rec = rec;
        if let Some(c) = rec.as_mut() {
            let path = env("WB_REC_KEY").unwrap_or_else(|| "/etc/whitebox/recording.key".into());
            let (key, created) =
                wb_media::RecordingKey::load_or_create(std::path::Path::new(&path)).map_err(|e| format!("{path}: {e}"))?;
            if created {
                log::info!("recorder: new recording key in {path}");
            }
            c.key = Some(key);
        }
        Ok(Self {
            server,
            name: env("WB_NAME").unwrap_or_else(|| "Pan v3".into()),
            identity: env("WB_IDENTITY").unwrap_or_else(|| "/etc/whitebox/identity.json".into()).into(),
            devices: env("WB_DEVICES").unwrap_or_else(|| "/etc/whitebox/devices.json".into()).into(),
            token,
            fps,
            bitrate_kbps,
            motion: on("WB_MOTION", true),
            talkback: on("WB_TALKBACK", true),
            // The driver's defaults are near silent (peaks about -65 dBFS);
            // these are thingino's (prudynt) for this camera.
            mic_volume: env("WB_MIC_VOLUME").and_then(|v| v.parse().ok()).unwrap_or(80),
            mic_gain: env("WB_MIC_GAIN").and_then(|v| v.parse().ok()).unwrap_or(20),
            // Driver's default AO volume/gain is very quiet for voice talk-back;
            // 90 (+15 dB digital) and 28 (+3 dB analog) give clear room-level speech.
            speaker_volume: env("WB_SPEAKER_VOLUME").and_then(|v| v.parse().ok()).unwrap_or(90),
            speaker_gain: env("WB_SPEAKER_GAIN").and_then(|v| v.parse().ok()).unwrap_or(28),
            options: Options {
                audio: on("WB_AUDIO", true),
                // Complexity 0 with Opus LowDelay: 2.5% CPU (0.5 ms/frame) on T31 MIPS32
                // vs 9.0% for VoIP cx=3, with 5 ms lower algorithmic latency; override via WB_OPUS_COMPLEXITY.
                opus_complexity: num("WB_OPUS_COMPLEXITY", 0) as u8,
                // Every connected viewer counts, live or reviewing a recording (a viewer in
                // playback gets no live stream). Two 1080p streams fit the camera's 2.4 GHz
                // uplink; three were measured saturating it (send losses, 10-39% loss).
                max_viewers: num("WB_MAX_VIEWERS", 2) as usize,
                night,
                stun_server: env("WB_STUN").unwrap_or_else(|| "stun.cloudflare.com:3478".into()),
                rec_dir: rec.as_ref().map(|r| r.dir.clone()),
                rec_key: rec.as_ref().and_then(|r| r.key.clone()),
                stall_after: Some(num("WB_STALL_SECS", 10)).filter(|&n| n > 0).map(Duration::from_secs),
                prefs: env("WB_PREFS").unwrap_or_else(|| "/etc/whitebox/prefs.json".into()).into(),
                // Recording thumbnails (scrubbing, motion events, alert pictures); WB_THUMB_SECS=0: off.
                thumbs_every: Some(num("WB_THUMB_SECS", 10)).filter(|&n| n > 0).map(Duration::from_secs),
                // On-camera object detection (YOLO11n INT8 MXU2); WB_DETECT=0: off.
                detect_dir: on("WB_DETECT", true).then(|| {
                    env("WB_DETECT_MODEL_DIR")
                        .unwrap_or_else(|| "/usr/share/whitebox".into())
                        .into()
                }),
                ota: ota::OtaConfig::from_env(rec.as_ref().map(|r| r.dir.clone())),
            },
            rec,
        })
    }

    fn capabilities(&self) -> Vec<String> {
        let mut c = vec!["webrtc", "ptz", "night"];
        if self.rec.is_some() {
            c.extend(["recording", "playback"]);
        }
        if self.motion {
            c.push("motion");
        }
        if self.talkback {
            c.push("talkback");
        }
        c.into_iter().map(String::from).collect()
    }
}

fn main() {
    wb_core::logger::init();
    wb_os::link_entropy();
    let settings = match Settings::from_env() {
        Ok(s) => s,
        Err(e) => {
            log::error!("config: {e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(settings) {
        log::error!("whiteboxd: {e}");
        std::process::exit(1);
    }
    log::info!("whiteboxd: clean exit");
}

fn run(s: Settings) -> Result<(), Box<dyn std::error::Error>> {
    // One instance at a time; wait for a previous one to finish tearing down.
    let mut lock = wb_os::InstanceLock::acquire("/run/whiteboxd.lock", Duration::from_secs(20))?;
    let mut cfg = Config {
        video: Some(VideoSettings::h264_1080p(s.fps, s.bitrate_kbps)),
        mic: s.options.audio.then(|| AudioSettings { volume: Some(s.mic_volume), gain: Some(s.mic_gain), ..AudioSettings::default() }),
        speaker: s.talkback.then(|| AudioSettings { volume: Some(s.speaker_volume), gain: Some(s.speaker_gain), ..AudioSettings::default() }),
        motion: s.motion.then(|| MotionSettings {
            thumb_quality: s.options.thumbs_every.map(|_| wb_device_t31::THUMB_QUALITY),
            ..MotionSettings::default()
        }),
        night_vision: true,
        ptz: true,
    };
    let cam = match PanV3::open(&cfg) {
        Ok(c) => c,
        Err(wb_core::Error::Busy(what)) if what.contains("motor") => {
            log::warn!("{what}; running without PTZ");
            cfg.ptz = false;
            PanV3::open(&cfg)?
        }
        Err(e) => return Err(e.into()),
    };
    lock.outlive_hardware()?;
    // After vendor init: libimp/libalog may install their own handlers.
    let stop = wb_os::stop_flag();
    let recorder = s.rec.clone().map(Recorder::spawn).transpose()?;
    // Index older segments (no .wbidx) so seeking into them is fast too. Off the
    // media loop and the recorder thread; after startup has settled.
    if let Some(dir) = s.rec.as_ref().map(|r| r.dir.clone()) {
        let _ = std::thread::Builder::new().name("indexer".into()).spawn(move || {
            wb_os::lower_thread_priority();
            std::thread::sleep(Duration::from_secs(30));
            let t = std::time::Instant::now();
            let n = wb_media::store::build_missing_indexes(&dir);
            if n > 0 {
                log::info!("indexer: indexed {n} older segments in {:.1} s", t.elapsed().as_secs_f64());
            }
        });
    }
    let (identity, created) = wb_trust::Identity::load_or_create(&s.identity)?;
    if created {
        log::info!("trust: new camera identity {} in {}", identity.id(), s.identity.display());
    }
    let trust = wb_trust::Trust::new(identity, s.name.clone(), Some(s.devices.clone()))?;
    log::info!(
        "trust: camera {} with {} paired device(s){}",
        trust.identity().id(),
        trust.hub_devices().len(),
        if trust.has_owner() { "" } else { "; no owner yet: show it a setup code from the app" }
    );
    let trust = std::sync::Arc::new(std::sync::Mutex::new(trust));
    let notify = s.devices.with_file_name("notify.json");
    let sig = signaling::spawn(&s.server, s.token.clone(), s.capabilities(), trust.clone(), notify)?;
    media::run(cam, sig, trust, recorder, s.options, stop)?;
    drop(lock);
    Ok(())
}

