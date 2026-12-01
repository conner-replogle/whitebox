//! whiteboxd: the whitebox camera daemon for the Wyze Cam Pan v3.
//!
//! Live 1080p H.264 + Opus to paired iPhones over P2P WebRTC (str0m),
//! signaling through the cloud hub in sealed boxes (wb-proto `whitebox.v2`,
//! docs/security.md), continuous recording with motion bookmarks, per-viewer
//! playback over a second track pair, talk-back to the speaker, and PTZ /
//! night-vision / device control on a data channel.
//! Configuration: environment (normally `/etc/whitebox/env`), see `Settings`.
//!
//! `whiteboxd pair [--reset]` opens pairing for the first iPhone and prints
//! the link the setup QR code carries (`cargo xtask pair` wraps it).
#![forbid(unsafe_code)]

/// Logs a stack trace before an absurd allocation aborts us (see wb_os::ProbeAlloc).
#[global_allocator]
static ALLOC: wb_os::ProbeAlloc = wb_os::ProbeAlloc;

mod media;
mod peer;
mod playback;
mod signaling;
mod stun;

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
    token: String,
    fps: u32,
    bitrate_kbps: u32,
    motion: bool,
    talkback: bool,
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
        let token = match env("WB_TOKEN") {
            Some(t) => t,
            None => std::fs::read_to_string(&token_file).map_err(|e| format!("{token_file}: {e}"))?.trim().to_string(),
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
            if !on("WB_REC_ON_ROOTFS", false) {
                c.guard_dev = std::fs::metadata("/").ok().map(|m| m.dev());
            }
            c
        });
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
            options: Options {
                audio: on("WB_AUDIO", true),
                opus_complexity: num("WB_OPUS_COMPLEXITY", 3) as u8,
                // Every connected viewer counts, live or reviewing a recording (a viewer in
                // playback gets no live stream). Two 1080p streams fit the camera's 2.4 GHz
                // uplink; three were measured saturating it (send losses, 10-39% loss).
                max_viewers: num("WB_MAX_VIEWERS", 2) as usize,
                night,
                stun_server: env("WB_STUN").unwrap_or_else(|| "stun.cloudflare.com:3478".into()),
                rec_dir: rec.as_ref().map(|r| r.dir.clone()),
                stall_after: Some(num("WB_STALL_SECS", 10)).filter(|&n| n > 0).map(Duration::from_secs),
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("pair") {
        match pair(args.iter().any(|a| a == "--reset")) {
            Ok(link) => println!("{link}"),
            Err(e) => {
                eprintln!("whiteboxd pair: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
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
        mic: s.options.audio.then(AudioSettings::default),
        speaker: s.talkback.then(AudioSettings::default),
        motion: s.motion.then(MotionSettings::default),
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
        if trust.has_owner() { "" } else { "; no owner yet: run `cargo xtask pair`" }
    );
    let trust = std::sync::Arc::new(std::sync::Mutex::new(trust));
    let sig = signaling::spawn(&s.server, s.token.clone(), s.capabilities(), trust.clone())?;
    media::run(cam, sig, trust, recorder, s.options, stop)?;
    drop(lock);
    Ok(())
}

/// Open pairing: a fresh one-time secret in [`signaling::PAIR_FILE`] (read by
/// the running daemon), and the `whitebox://pair` link for the setup QR code.
fn pair(reset: bool) -> Result<String, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let hub: signaling::HubFile = std::fs::read(signaling::HUB_FILE)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or("whiteboxd is not running or not connected to the hub yet (no /run/whitebox/hub.json)")?;
    let identity_path = env("WB_IDENTITY").unwrap_or_else(|| "/etc/whitebox/identity.json".into());
    let (identity, _) = wb_trust::Identity::load_or_create(std::path::Path::new(&identity_path)).map_err(|e| e.to_string())?;
    let name = env("WB_NAME").unwrap_or_else(|| "Pan v3".into());
    let secret = wb_trust::b64u(&wb_trust::random::<16>());
    let file = signaling::PairFile { secret: secret.clone(), reset };
    let tmp = format!("{}.tmp", signaling::PAIR_FILE);
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(&serde_json::to_vec(&file).expect("serializes")))
        .and_then(|_| std::fs::rename(&tmp, signaling::PAIR_FILE))
        .map_err(|e| format!("{}: {e}", signaling::PAIR_FILE))?;
    let q = |s: &str| percent_encode(s);
    Ok(format!(
        "whitebox://pair?v=2&hub={}&cam={}&name={}&sig={}&kem={}&s={secret}",
        q(&hub.server),
        q(&hub.hub_id),
        q(&name),
        wb_trust::b64u(identity.sig_pub()),
        wb_trust::b64u(identity.kem_pub()),
    ))
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}
