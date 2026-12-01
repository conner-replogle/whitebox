//! Setup mode: the camera reads a setup code (QR) that a phone holds up to
//! its lens, joins the Wi-Fi the code names, and makes that phone its owner
//! (docs/security.md). On while the camera has no owner, or for 5 minutes
//! after the button is held for 5 s (thingino-button touches [`SETUP_FLAG`]).
//!
//! The media loop snaps a frame about once a second (cheap for it); a
//! low-priority thread searches it for QR codes (slow on this core) so video
//! never waits on decoding.
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant, SystemTime};

use wb_device_t31::PanV3;
use wb_trust::setup::SetupCode;

/// Touched by thingino-button when the button is held for 5 seconds.
pub const SETUP_FLAG: &str = "/run/whitebox/setup";
const FLAG_FOR: Duration = Duration::from_secs(5 * 60);
const SNAP_EVERY: Duration = Duration::from_millis(900);

pub enum Event {
    Entered,
    Left,
    Code(SetupCode),
    /// A QR code that isn't a usable setup code.
    Rejected(String),
}

struct Frame {
    luma: Vec<u8>,
    width: usize,
    height: usize,
}

pub struct Setup {
    frames: SyncSender<Frame>,
    results: Receiver<Result<SetupCode, String>>,
    snap: Vec<u8>,
    next: Instant,
    active: bool,
}

impl Setup {
    pub fn spawn() -> std::io::Result<Self> {
        let (frames, frame_rx) = mpsc::sync_channel::<Frame>(1);
        let (result_tx, results) = mpsc::channel();
        std::thread::Builder::new().name("setup-qr".into()).spawn(move || {
            wb_os::lower_thread_priority();
            let mut last_text = String::new();
            let mut searched = 0u32;
            for f in frame_rx {
                let t = Instant::now();
                let found = decode(&f);
                if searched % 60 == 0 {
                    log::info!("setup: searching for a code ({}x{} frame in {:?})", f.width, f.height, t.elapsed());
                }
                searched = searched.wrapping_add(1);
                for text in found {
                    // The same code stays in view for many frames: report it once.
                    if text == last_text {
                        continue;
                    }
                    last_text = text.clone();
                    let r = SetupCode::parse(&text).map_err(|e| e.to_string());
                    if result_tx.send(r).is_err() {
                        return;
                    }
                }
            }
        })?;
        Ok(Self { frames, results, snap: Vec::new(), next: Instant::now(), active: false })
    }

    /// Run about once a second from the media loop. `owned` says whether the
    /// camera has an owner (asked only when due).
    pub fn tick(&mut self, now: Instant, cam: &mut PanV3, owned: impl FnOnce() -> bool) -> Option<Event> {
        if let Ok(r) = self.results.try_recv() {
            return Some(match r {
                Ok(code) => Event::Code(code),
                Err(e) => Event::Rejected(e),
            });
        }
        if now < self.next {
            return None;
        }
        self.next = now + SNAP_EVERY;
        let want = !owned() || flag_is_fresh();
        if want != self.active {
            self.active = want;
            return Some(if want { Event::Entered } else { Event::Left });
        }
        if !want {
            return None;
        }
        let video = cam.video()?;
        match video.snap_luma(&mut self.snap) {
            Ok((w, h)) => {
                // Half resolution is plenty for a phone held up to the lens, and
                // four times less work for the decoder.
                let (w, h) = (w as usize, h as usize);
                let (hw, hh) = (w / 2, h / 2);
                let mut luma = Vec::with_capacity(hw * hh);
                for y in 0..hh {
                    let row = &self.snap[y * 2 * w..y * 2 * w + w];
                    luma.extend(row.iter().step_by(2));
                }
                match self.frames.try_send(Frame { luma, width: hw, height: hh }) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => log::error!("setup: decoder thread is gone"),
                }
            }
            Err(e) => log::warn!("setup: frame snapshot failed: {e}"),
        }
        None
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// Setup finished (or was abandoned): leave setup mode.
    pub fn done(&mut self) {
        let _ = std::fs::remove_file(SETUP_FLAG);
    }
}

fn flag_is_fresh() -> bool {
    std::fs::metadata(SETUP_FLAG)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < FLAG_FOR)
}

/// Every QR code's text in the frame.
fn decode(f: &Frame) -> Vec<String> {
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(f.width, f.height, |x, y| f.luma[y * f.width + x]);
    img.detect_grids().into_iter().filter_map(|g| g.decode().ok().map(|(_, text)| text)).collect()
}

/// Join the Wi-Fi network a setup code names, unless already on it. Changing
/// networks reboots the camera (thingino's own way to bring Wi-Fi up); the
/// device registry and the pending `paired` announcement are on flash.
pub fn apply_wifi(ssid: String, password: String) {
    let _ = std::thread::Builder::new().name("setup-wifi".into()).spawn(move || {
        let current = std::process::Command::new("wpa_cli")
            .args(["-i", "wlan0", "status"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let connected = current.lines().any(|l| l == "wpa_state=COMPLETED");
        if connected && current.lines().any(|l| l.strip_prefix("ssid=") == Some(ssid.as_str())) {
            log::info!("setup: already on Wi-Fi '{ssid}'");
            return;
        }
        log::info!("setup: joining Wi-Fi '{ssid}' (the camera will restart)");
        let ok = std::process::Command::new("/sbin/wlan")
            .args(["configure", &ssid, &password])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            log::error!("setup: `wlan configure` failed; staying on the current network");
            return;
        }
        // Let the tones finish and the registry reach flash.
        std::thread::sleep(Duration::from_secs(3));
        let _ = std::process::Command::new("reboot").status();
    });
}

/// Short beeps through the camera's speaker, fed from the media loop.
#[derive(Default)]
pub struct Tones {
    queue: std::collections::VecDeque<i16>,
    next: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
pub enum Tone {
    /// Setup mode is on: show the code.
    Ready,
    /// Read the code; set up.
    Success,
    /// Read a code that can't be used.
    Error,
}

const RATE: usize = 16_000;
/// 20 ms of samples.
const CHUNK: usize = RATE / 50;

impl Tones {
    pub fn play(&mut self, t: Tone) {
        let notes: &[(f32, u32)] = match t {
            Tone::Ready => &[(660.0, 120), (0.0, 60), (880.0, 160)],
            Tone::Success => &[(660.0, 110), (0.0, 40), (880.0, 110), (0.0, 40), (1175.0, 220)],
            Tone::Error => &[(330.0, 180), (0.0, 80), (262.0, 320)],
        };
        for &(hz, ms) in notes {
            let n = RATE * ms as usize / 1000;
            let fade = (RATE / 100).min(n / 2); // 10 ms
            for i in 0..n {
                let env = (i.min(n - 1 - i) as f32 / fade.max(1) as f32).min(1.0);
                let v = if hz == 0.0 { 0.0 } else { (i as f32 * hz * std::f32::consts::TAU / RATE as f32).sin() };
                self.queue.push_back((v * env * 9000.0) as i16);
            }
        }
    }

    pub fn pending(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Write the next 20 ms when due.
    pub fn feed(&mut self, now: Instant, cam: &mut PanV3) {
        if self.queue.is_empty() {
            self.next = None;
            return;
        }
        let due = self.next.get_or_insert(now);
        if now < *due {
            return;
        }
        *due = if now.duration_since(*due) > Duration::from_millis(100) { now } else { *due } + Duration::from_millis(20);
        let n = CHUNK.min(self.queue.len());
        let chunk: Vec<i16> = self.queue.drain(..n).collect();
        if let Some(spk) = cam.speaker() {
            use wb_core::AudioSink;
            let _ = spk.write(&chunk, false);
        }
    }
}
