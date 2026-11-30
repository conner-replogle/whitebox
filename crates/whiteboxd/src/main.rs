//! whiteboxd: the whitebox camera daemon for the Wyze Cam Pan v3.
//!
//! Live 1080p H.264 + Opus to browsers over P2P WebRTC (str0m), with
//! signaling through the cloud hub and PTZ / night-vision control on a data
//! channel. Configuration via environment (see `Config::from_env`).
#![forbid(unsafe_code)]

mod media;
mod peer;
mod signaling;
mod stun;

use std::time::Duration;

use media::{NightMode, Options};
use wb_device_t31::{AudioSettings, Config, PanV3, VideoSettings};

struct Settings {
    server: String,
    token: String,
    fps: u32,
    bitrate_kbps: u32,
    options: Options,
}

impl Settings {
    fn from_env() -> Result<Self, String> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let num = |k: &str, d: u32| env(k).and_then(|v| v.parse().ok()).unwrap_or(d);
        let server = env("WB_SERVER")
            .ok_or("WB_SERVER not set (e.g. https://whitebox-cloud.<acct>.workers.dev)")?;
        let token_file = env("WB_TOKEN_FILE").unwrap_or_else(|| "/etc/whitebox/token".into());
        let token = match env("WB_TOKEN") {
            Some(t) => t,
            None => std::fs::read_to_string(&token_file)
                .map_err(|e| format!("{token_file}: {e}"))?
                .trim()
                .to_string(),
        };
        let night = match env("WB_NIGHT").as_deref() {
            Some("day") => NightMode::Day,
            Some("night") => NightMode::Night,
            _ => NightMode::Auto,
        };
        Ok(Self {
            server,
            token,
            fps: num("WB_FPS", 30),
            bitrate_kbps: num("WB_BITRATE", 2000),
            options: Options {
                audio: env("WB_AUDIO").as_deref() != Some("0"),
                opus_complexity: num("WB_OPUS_COMPLEXITY", 3) as u8,
                max_viewers: num("WB_MAX_VIEWERS", 3) as usize,
                night,
                stun_server: env("WB_STUN").unwrap_or_else(|| "stun.cloudflare.com:3478".into()),
            },
        })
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
        mic: s.options.audio.then(AudioSettings::default),
        night_vision: true,
        ptz: true,
        ..Default::default()
    };
    let cam = match PanV3::open(&cfg) {
        Ok(c) => c,
        Err(wb_core::Error::Busy(what)) => {
            // Most likely thingino's motors-daemon still owns /dev/motor.
            log::warn!("{what} busy; running without PTZ");
            cfg.ptz = false;
            std::thread::sleep(Duration::from_millis(100));
            PanV3::open(&cfg)?
        }
        Err(e) => return Err(e.into()),
    };
    lock.outlive_hardware()?;
    // After vendor init: libimp/libalog may install their own handlers.
    let stop = wb_os::stop_flag();
    let sig = signaling::spawn(&s.server, s.token)?;
    let result = media::run(cam, sig, s.options, stop);
    let t = std::time::Instant::now();
    // `cam` was moved into media::run and is dropped (torn down) on return.
    log::info!("whiteboxd: teardown finished in {:?}", t.elapsed());
    drop(lock);
    result.map_err(Into::into)
}
