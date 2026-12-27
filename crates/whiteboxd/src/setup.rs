//! Setup mode: the camera reads a setup code (QR) that a phone holds up to
//! its lens, joins the Wi-Fi the code names, and makes that phone its owner
//! (docs/security.md). On while the camera has no owner, or for 5 minutes
//! after the button is held for 5 s ([`crate::button`] calls [`request`]).
//!
//! The media loop snaps a frame about three times a second (a copy, cheap
//! for it); a low-priority thread searches a half-resolution copy for QR codes
//! (rxing, a ZXing port) so video never waits on decoding. The code is
//! small (QR version 3–5) so a blurry close-up still reads.
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use wb_device_t31::T31Camera;
use wb_trust::setup::SetupCode;

use crate::voice::{Phrase, Sound, Voice};

/// Touched when the button is held for 5 seconds (or by `onboard` / SSH);
/// consumed on the next tick to arm a monotonic [`FLAG_FOR`] setup window so
/// NTP wall-clock jumps can never end setup mode early.
pub const SETUP_FLAG: &str = "/run/whitebox/setup";
const FLAG_FOR: Duration = Duration::from_secs(5 * 60);
const SNAP_EVERY: Duration = Duration::from_millis(350);
/// How long a QR code must leave view before the same text is reported again.
const QR_REPEAT_COOLDOWN: Duration = Duration::from_secs(4);

pub enum Event {
    Entered,
    Left,
    Code(SetupCode),
    /// A QR code that isn't a usable setup code.
    Rejected(Reject),
}

/// Why a QR code was turned down (the camera says which).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// Some other QR code, or a damaged one.
    NotWhitebox(String),
    /// A setup code whose Wi-Fi name or password can't be used.
    BadWifi,
}

struct Frame {
    luma: Vec<u8>,
    width: usize,
    height: usize,
    /// Clear the last-seen QR dedup cache (setup mode freshly entered).
    reset_dedup: bool,
}

pub struct Setup {
    frames: SyncSender<Frame>,
    results: Receiver<Result<SetupCode, Reject>>,
    snap: Vec<u8>,
    next: Instant,
    active: bool,
    /// Monotonic deadline for a button/request-triggered setup window.
    flag_until: Option<Instant>,
    /// Next frame should clear the decoder's duplicate-code cache.
    reset_dedup: bool,
    /// Exposure: the camera's own AE target, restored when setup ends.
    ae_default: Option<u8>,
    /// Snaps taken in setup mode (cycles the exposure target).
    snaps: u32,
}

/// AE targets to cycle through, relative to darkest: a phone screen in a dark
/// room is far brighter than the room, and the normal target blows it out.
const AE_CYCLE: [Option<u8>; 3] = [None, Some(48), Some(16)];

impl Setup {
    pub fn spawn() -> std::io::Result<Self> {
        let (frames, frame_rx) = mpsc::sync_channel::<Frame>(1);
        let (result_tx, results) = mpsc::channel();
        std::thread::Builder::new().name("setup-qr".into()).spawn(move || {
            wb_os::lower_thread_priority();
            let mut last_seen: Option<(String, Instant)> = None;
            let mut searched = 0u32;
            for f in frame_rx {
                if f.reset_dedup {
                    last_seen = None;
                }
                let t = Instant::now();
                let found = decode(&f);
                // Diagnostics: `touch /run/whitebox/setup-dump` keeps the last
                // frames searched as /run/whitebox/setup-N.pgm (what the camera
                // sees). They can show the code, Wi-Fi password included: root only.
                if std::path::Path::new("/run/whitebox/setup-dump").exists() {
                    let mut pgm = format!("P5\n{} {}\n255\n", f.width, f.height).into_bytes();
                    pgm.extend_from_slice(&f.luma);
                    let _ = crate::setup::write_root_only(&format!("/run/whitebox/setup-{}.pgm", searched % 4), &pgm);
                }
                if searched % 100 == 0 {
                    log::info!("setup: searching for a code ({}x{} frame in {:?})", f.width, f.height, t.elapsed());
                }
                searched = searched.wrapping_add(1);
                let now = Instant::now();
                if let Some((_, at)) = &last_seen {
                    if now.duration_since(*at) >= QR_REPEAT_COOLDOWN {
                        last_seen = None;
                    }
                }
                for text in found {
                    // The same code stays in view for many frames: report it once
                    // while continuously visible, then allow re-scanning after a brief break.
                    if let Some((prev, at)) = &mut last_seen {
                        if *prev == text {
                            *at = now;
                            continue;
                        }
                    }
                    last_seen = Some((text.clone(), now));
                    let r = SetupCode::parse(&text).map_err(|e| match e {
                        wb_trust::Error::Encoding("Wi-Fi name or password") => Reject::BadWifi,
                        e => Reject::NotWhitebox(e.to_string()),
                    });
                    if result_tx.send(r).is_err() {
                        return;
                    }
                }
            }
        })?;
        Ok(Self { frames, results, snap: Vec::new(), next: Instant::now(), active: false, flag_until: None, reset_dedup: false, ae_default: None, snaps: 0 })
    }

    /// Run from the media loop. `waiting` says whether the camera wants a
    /// setup code on its own (no owner, and none read yet); asked only when due.
    pub fn tick(&mut self, now: Instant, cam: &mut T31Camera, waiting: impl FnOnce() -> bool) -> Option<Event> {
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
        if consume_flag() {
            self.flag_until = Some(now + FLAG_FOR);
        }
        let flag_active = self.flag_until.is_some_and(|until| now < until);
        if !flag_active {
            self.flag_until = None;
        }
        let want = waiting() || flag_active;
        if want != self.active {
            self.active = want;
            if want {
                self.reset_dedup = true;
            } else {
                self.restore_exposure(cam);
            }
            return Some(if want { Event::Entered } else { Event::Left });
        }
        if !want {
            return None;
        }
        // Change the exposure target every other snap (AE needs a moment to
        // settle), so some frames suit a bright screen and some the room.
        self.snaps = self.snaps.wrapping_add(1);
        if self.snaps % 2 == 0 {
            if let Some(isp) = cam.isp() {
                let default = *self.ae_default.get_or_insert_with(|| isp.ae_comp().unwrap_or(128));
                let target = AE_CYCLE[(self.snaps as usize / 2) % AE_CYCLE.len()].unwrap_or(default);
                let _ = isp.set_ae_comp(target);
            }
        }
        let video = cam.video()?;
        match video.snap_luma(&mut self.snap) {
            Ok((w, h)) => {
                // Half resolution (2×2 average): a quarter of the decoding work, and
                // the code's modules are still several pixels wide.
                let (w, h) = (w as usize, h as usize);
                let (hw, hh) = (w / 2, h / 2);
                let mut luma = Vec::with_capacity(hw * hh);
                for y in 0..hh {
                    let (r0, r1) = (&self.snap[2 * y * w..2 * y * w + w], &self.snap[(2 * y + 1) * w..(2 * y + 1) * w + w]);
                    luma.extend((0..hw).map(|x| ((r0[2 * x] as u16 + r0[2 * x + 1] as u16 + r1[2 * x] as u16 + r1[2 * x + 1] as u16) / 4) as u8));
                }
                let frame = Frame { luma, width: hw, height: hh, reset_dedup: std::mem::take(&mut self.reset_dedup) };
                match self.frames.try_send(frame) {
                    Ok(()) => {}
                    Err(TrySendError::Full(f)) => {
                        self.reset_dedup |= f.reset_dedup;
                    }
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
    pub fn done(&mut self, cam: &mut T31Camera) {
        self.flag_until = None;
        let _ = std::fs::remove_file(SETUP_FLAG);
        self.restore_exposure(cam);
    }

    fn restore_exposure(&mut self, cam: &mut T31Camera) {
        if let (Some(d), Some(isp)) = (self.ae_default.take(), cam.isp()) {
            let _ = isp.set_ae_comp(d);
        }
    }
}

/// Enter setup mode for [`FLAG_FOR`] (the button was held for 5 s). The media
/// loop consumes the flag within [`SNAP_EVERY`] and arms a monotonic timer.
pub fn request() {
    let _ = std::fs::create_dir_all("/run/whitebox");
    if let Err(e) = std::fs::File::create(SETUP_FLAG) {
        log::error!("setup: {SETUP_FLAG}: {e}");
    }
}

fn consume_flag() -> bool {
    std::fs::remove_file(SETUP_FLAG).is_ok()
}

/// The QR code's text in the frame, if one reads.
fn decode(f: &Frame) -> Vec<String> {
    let mut hints = rxing::DecodeHints::default().with(rxing::DecodeHintValue::TryHarder(true));
    match rxing::helpers::detect_in_luma_with_hints(f.luma.clone(), f.width as u32, f.height as u32, Some(rxing::BarcodeFormat::QR_CODE), &mut hints) {
        Ok(r) => vec![r.getText().to_string()],
        Err(_) => vec![],
    }
}

/// Tilt that looks about level (Pan v3: +tilt looks up, 0 is inside the base,
/// travel 0..1580, ~11 steps per degree; estimated from the motion-tracking
/// calibration, not measured level).
const LEVEL_TILT: i32 = 950;
/// Tilts close enough to level to see a phone held in front of the camera.
const NEAR_LEVEL: std::ops::RangeInclusive<i32> = 650..=1250;

/// Setup mode: the code is shown from in front, so a lens left facing the
/// ceiling (where a new camera's motors stop) or the floor tilts level.
pub fn face_forward(cam: &mut T31Camera) {
    use wb_core::Ptz;
    let Some(p) = cam.ptz() else { return };
    match p.position() {
        Ok(pos) if !NEAR_LEVEL.contains(&pos.tilt) => {
            let tilt = LEVEL_TILT.min(i32::try_from(pos.tilt_max).unwrap_or(i32::MAX));
            log::info!("setup: tilting the lens level ({} -> {tilt}) to see the code", pos.tilt);
            if let Err(e) = p.move_to(pos.pan, tilt) {
                log::warn!("setup: tilting the lens: {e}");
            }
        }
        Ok(_) => {}
        Err(e) => log::warn!("setup: lens position: {e}"),
    }
}

/// A Wi-Fi network is configured (thingino's wpa_supplicant.conf names one;
/// the setup hotspot's own config lives in /run).
pub fn has_wifi() -> bool {
    std::fs::read_to_string("/etc/wpa_supplicant.conf").is_ok_and(|c| c.lines().any(|l| l.trim_start().starts_with("ssid=")))
}

/// Join the Wi-Fi network a setup code names, unless already on it. Changing
/// networks reboots the camera (thingino's own way to bring Wi-Fi up); the
/// device registry and the pending `paired` announcement are on flash. The
/// switch is a trial ([`crate::wifi`]): if the new network doesn't connect,
/// [`crate::onboard`] says why and goes back to the old one.
pub fn apply_wifi(ssid: String, password: String, voice: Voice) {
    let _ = std::thread::Builder::new().name("setup-wifi".into()).spawn(move || {
        let now = crate::wifi::status(None);
        if now.connected && now.ssid.as_deref() == Some(ssid.as_str()) {
            log::info!("setup: already on Wi-Fi '{ssid}'");
            crate::wifi::commit();
            return;
        }
        if let Err(e) = crate::wifi::begin_trial(&ssid) {
            log::error!("setup: saving the current Wi-Fi to go back to: {e}");
        }
        log::info!("setup: joining Wi-Fi '{ssid}' (the camera will restart)");
        let ok = std::process::Command::new("/sbin/wlan")
            .args(["configure", &ssid, &password])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            log::error!("setup: `wlan configure` failed; staying on the current network");
            crate::wifi::restore();
            voice.play(&[Sound::Tone(Tone::Error), Sound::Say(Phrase::CodeBadWifi)]);
            return;
        }
        // Let the code-read chime finish and the registry reach flash.
        std::thread::sleep(Duration::from_secs(1));
        let _ = std::process::Command::new("sync").status();
        let _ = std::process::Command::new("reboot").status();
    });
}

/// Short beeps through the camera's speaker, fed from the media loop.
#[derive(Default)]
pub struct Tones {
    queue: std::collections::VecDeque<i16>,
    next: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Setup mode is on: show the code.
    Ready,
    /// Still looking (every few seconds in setup mode).
    Tick,
    /// Read the code; set up.
    Success,
    /// Read a code that can't be used.
    Error,
    /// The button went down.
    ButtonPressed,
    /// The button has been held 5 s: let go for setup mode.
    SetupArmed,
    /// The button has been held 20 s: let go to factory-reset.
    ResetArmed,
    /// Factory-resetting.
    Resetting,
}

const RATE: usize = 16_000;

/// The samples (16 kHz mono) of a tone.
pub fn tone_pcm(t: Tone) -> Vec<i16> {
    let notes: &[(f32, u32)] = match t {
        Tone::Ready => &[(660.0, 120), (0.0, 60), (880.0, 160)],
        Tone::Tick => &[(1320.0, 40)],
        Tone::Success => &[(660.0, 110), (0.0, 40), (880.0, 110), (0.0, 40), (1175.0, 220)],
        Tone::Error => &[(330.0, 180), (0.0, 80), (262.0, 320)],
        Tone::ButtonPressed => &[(990.0, 50)],
        Tone::SetupArmed => &[(880.0, 90), (0.0, 50), (880.0, 90)],
        Tone::ResetArmed => &[(392.0, 220), (0.0, 90), (392.0, 220), (0.0, 90), (392.0, 220)],
        Tone::Resetting => &[(523.0, 160), (392.0, 160), (262.0, 480)],
    };
    let mut out = Vec::new();
    for &(hz, ms) in notes {
        let n = RATE * ms as usize / 1000;
        let fade = (RATE / 100).min(n / 2); // 10 ms
        for i in 0..n {
            let env = (i.min(n - 1 - i) as f32 / fade.max(1) as f32).min(1.0);
            let v = if hz == 0.0 { 0.0 } else { (i as f32 * hz * std::f32::consts::TAU / RATE as f32).sin() };
            out.push((v * env * 12000.0) as i16);
        }
    }
    out
}
/// 20 ms of samples.
const CHUNK: usize = RATE / 50;

impl Tones {
    pub fn play(&mut self, t: Tone) {
        self.queue.extend(tone_pcm(t));
    }

    /// Queue ready-made audio (16 kHz mono), e.g. speech from [`crate::voice`].
    pub fn push(&mut self, pcm: &[i16]) {
        self.queue.extend(pcm.iter().copied());
    }

    /// Drop what hasn't played yet (a button sound goes out at once).
    pub fn clear(&mut self) {
        self.queue.clear();
    }

    pub fn pending(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Write the next 20 ms when due.
    pub fn feed(&mut self, now: Instant, cam: &mut T31Camera) {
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

/// Replace `path` with `data`, readable by root only.
fn write_root_only(path: &str, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(data)
}
