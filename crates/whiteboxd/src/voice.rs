//! Spoken prompts: the camera says where setup is and what went wrong
//! through its own speaker (there is no screen).
//!
//! The clips are pre-recorded (`crates/whiteboxd/voice/`, made with
//! `cargo xtask voice`) and installed as `/usr/share/whitebox/voice/<id>.wbv`:
//! `WBV1`, then `[u16 LE length][Opus packet]` per 20 ms at 16 kHz mono. A
//! missing or broken clip falls back to a tone, so setup never goes silent.
//!
//! [`Voice`] is a cheap handle any thread can use. A `voice` thread decodes
//! (Opus decoding stays off the media loop) and hands finished PCM to the
//! media loop, which owns the speaker and plays it through [`crate::setup::Tones`].
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use crate::setup::Tone;

pub const DIR: &str = "/usr/share/whitebox/voice";
#[cfg_attr(test, allow(dead_code))]
const RATE: usize = 16_000;
#[cfg_attr(test, allow(dead_code))]
const FRAME: usize = RATE / 50;

macro_rules! phrases {
    ($($v:ident = $id:literal,)*) => {
        /// A clip in `crates/whiteboxd/voice/phrases.txt` (same ids).
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Phrase { $($v,)* }
        impl Phrase {
            pub const ALL: &[Phrase] = &[$(Phrase::$v,)*];
            pub fn id(self) -> &'static str {
                match self { $(Phrase::$v => $id,)* }
            }
        }
    };
}

phrases! {
    SetupReady = "setup_ready",
    SetupReminder = "setup_reminder",
    SetupEnded = "setup_ended",
    CodeRead = "code_read",
    JoiningWifi = "joining_wifi",
    ConnectingWifi = "connecting_wifi",
    WifiConnected = "wifi_connected",
    WifiNotFound = "wifi_not_found",
    WifiWrongPassword = "wifi_wrong_password",
    WifiRestoring = "wifi_restoring",
    NoAddress = "no_address",
    NoServer = "no_server",
    ServerConnected = "server_connected",
    SetupComplete = "setup_complete",
    SetupTimeout = "setup_timeout",
    CodeNotWhitebox = "code_not_whitebox",
    CodeBadWifi = "code_bad_wifi",
    CodeNeedsWifi = "code_needs_wifi",
    ButtonSetup = "button_setup",
    ButtonReset = "button_reset",
    Resetting = "resetting",
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Tone(Tone),
    Say(Phrase),
}

struct Request {
    sounds: Vec<Sound>,
    interrupt: bool,
}

/// Audio ready for the speaker.
pub struct Pcm {
    pub samples: Vec<i16>,
    /// Cut off whatever is still playing first.
    pub interrupt: bool,
}

/// Queue sounds for the speaker, from any thread.
#[derive(Clone)]
pub struct Voice {
    tx: Sender<Request>,
    dir: PathBuf,
}

impl Voice {
    /// After whatever is already queued.
    pub fn play(&self, sounds: &[Sound]) {
        let _ = self.tx.send(Request { sounds: sounds.to_vec(), interrupt: false });
    }

    /// Instead of whatever is playing (the button: it answers a hand on it now).
    pub fn interrupt(&self, sounds: &[Sound]) {
        let _ = self.tx.send(Request { sounds: sounds.to_vec(), interrupt: true });
    }

    pub fn say(&self, p: Phrase) {
        self.play(&[Sound::Say(p)]);
    }

    /// How long `p` takes to say (to wait for it before a restart).
    pub fn duration(&self, p: Phrase) -> Duration {
        let frames = std::fs::read(clip_path(&self.dir, p)).ok().and_then(|b| packets(&b).map(|v| v.len()));
        frames.map_or(Duration::from_secs(3), |n| Duration::from_millis(n as u64 * 20))
    }
}

fn clip_path(dir: &Path, p: Phrase) -> PathBuf {
    dir.join(format!("{}.wbv", p.id()))
}

/// The Opus packets of a `.wbv` file (`None`: not one).
fn packets(b: &[u8]) -> Option<Vec<&[u8]>> {
    let mut rest = b.strip_prefix(b"WBV1")?;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<2>()?;
        let len = u16::from_le_bytes(*len) as usize;
        if len == 0 || tail.len() < len {
            return None;
        }
        out.push(&tail[..len]);
        rest = &tail[len..];
    }
    Some(out)
}

/// The voice thread, and what it produces for the media loop.
pub fn spawn(dir: impl Into<PathBuf>) -> (Voice, Receiver<Pcm>) {
    let dir = dir.into();
    let (tx, rx) = mpsc::channel::<Request>();
    let (out_tx, out_rx) = mpsc::channel();
    let thread_dir = dir.clone();
    let spawned = std::thread::Builder::new().name("voice".into()).spawn(move || {
        let mut decoder = new_decoder();
        let missing = Phrase::ALL.iter().filter(|p| !clip_path(&thread_dir, **p).exists()).count();
        if missing > 0 {
            log::warn!("voice: {missing} of {} clips missing in {}; those prompts are tones", Phrase::ALL.len(), thread_dir.display());
        }
        for req in rx {
            let mut samples = Vec::new();
            for s in &req.sounds {
                match *s {
                    Sound::Tone(t) => samples.extend(crate::setup::tone_pcm(t)),
                    Sound::Say(p) => match decoder.as_mut().and_then(|d| decode(&thread_dir, p, d)) {
                        Some(pcm) => {
                            log::info!("voice: \"{}\"", p.id());
                            samples.extend(pcm);
                        }
                        // No clip: a neutral tick-tick so something is heard.
                        None => samples.extend(crate::setup::tone_pcm(Tone::Tick).repeat(2)),
                    },
                }
            }
            if out_tx.send(Pcm { samples, interrupt: req.interrupt }).is_err() {
                return;
            }
        }
    });
    if let Err(e) = spawned {
        log::error!("voice: can't start its thread: {e}");
    }
    (Voice { tx, dir }, out_rx)
}

// Host tests have no libopus to link: there, no decoder (so tones).
#[cfg(not(test))]
type Decoder = opus::Decoder;
#[cfg(test)]
type Decoder = ();

#[cfg(not(test))]
fn new_decoder() -> Option<Decoder> {
    opus::Decoder::new(RATE as u32, 1).map_err(|e| log::error!("voice: opus decoder: {e}")).ok()
}
#[cfg(test)]
fn new_decoder() -> Option<Decoder> {
    None
}

#[cfg(test)]
fn decode(_: &Path, _: Phrase, _: &mut Decoder) -> Option<Vec<i16>> {
    None
}

#[cfg(not(test))]
fn decode(dir: &Path, p: Phrase, d: &mut Decoder) -> Option<Vec<i16>> {
    let path = clip_path(dir, p);
    let bytes = std::fs::read(&path).ok()?;
    let Some(packets) = packets(&bytes) else {
        log::warn!("voice: {} is not a voice clip", path.display());
        return None;
    };
    let mut out = Vec::with_capacity(packets.len() * FRAME);
    let mut frame = [0i16; FRAME * 6];
    for pkt in packets {
        match d.decode(Some(pkt), &mut frame) {
            Ok(n) => out.extend_from_slice(&frame[..n]),
            Err(e) => {
                log::warn!("voice: {}: {e}", path.display());
                return None;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_phrases_txt() {
        let txt = include_str!("../voice/phrases.txt");
        let ids: Vec<&str> = txt.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).filter_map(|l| l.split('|').next()).collect();
        let ours: Vec<&str> = Phrase::ALL.iter().map(|p| p.id()).collect();
        assert_eq!(ids, ours);
    }

    #[test]
    fn wbv_parsing() {
        assert_eq!(packets(b"WBV1").unwrap().len(), 0);
        let mut f = b"WBV1".to_vec();
        f.extend([3, 0, 1, 2, 3, 1, 0, 9]);
        assert_eq!(packets(&f).unwrap(), vec![&[1u8, 2, 3][..], &[9u8][..]]);
        assert!(packets(b"WBV0").is_none());
        assert!(packets(b"WBV1\x05\x00ab").is_none()); // truncated
        assert!(packets(b"WBV1\x05").is_none()); // half a length
    }

    #[test]
    fn missing_clip_is_a_tone_and_has_a_duration() {
        let (v, rx) = spawn("/nonexistent");
        v.say(Phrase::CodeRead);
        let pcm = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!pcm.samples.is_empty());
        assert_eq!(v.duration(Phrase::CodeRead), Duration::from_secs(3));
    }
}
