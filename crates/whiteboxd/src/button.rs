//! The camera's button. whiteboxd handles it itself, with sounds from its own
//! speaker: thingino-button is not in the image (its chimes called a `play`
//! that whitebox firmware doesn't have, so a hold made no sound at all).
//!
//! * Press: a short blip, so you know the press registered.
//! * Held 5 s: a double beep and "Let go for setup mode" ([`crate::setup`],
//!   which then says it's ready and ticks while it looks).
//! * Held 20 s: three low beeps and "Let go now to erase this camera". Let
//!   go to factory-reset (`firstboot -f`:
//!   erases the overlay, so the camera's identity, owner, Wi-Fi and recording
//!   keys, then reboots).
//!
//! Nothing happens until the button is released.
//!
//! Its own thread blocks on the input device, so the button works whatever
//! the media loop is doing; only the sounds go through the media loop, which
//! owns the speaker ([`crate::voice`]). A factory reset waits for its prompt
//! to be said, not for the media loop.
use std::time::{Duration, Instant};

use wb_device_t31::{Button, ButtonEvent, T31Board};

use crate::setup::Tone;
use crate::voice::{Phrase, Sound, Voice};

pub const SETUP_HOLD: Duration = Duration::from_secs(5);
pub const RESET_HOLD: Duration = Duration::from_secs(20);

/// A sound for the media loop to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    Pressed,
    /// Held long enough for setup mode.
    SetupArmed,
    /// Held long enough to factory-reset on release.
    ResetArmed,
    /// Released after [`RESET_HOLD`]: erasing now.
    Resetting,
}

/// What a release asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Setup,
    FactoryReset,
}

pub fn outcome(held: Duration) -> Outcome {
    if held >= RESET_HOLD {
        Outcome::FactoryReset
    } else if held >= SETUP_HOLD {
        Outcome::Setup
    } else {
        Outcome::Nothing
    }
}

/// One press, timed with the monotonic clock (the kernel's event times are
/// wall-clock, which NTP may step during a hold).
#[derive(Default)]
struct Hold {
    since: Option<Instant>,
    /// Thresholds already announced: 0 none, 1 setup, 2 reset.
    armed: u8,
}

impl Hold {
    fn press(&mut self, now: Instant) {
        self.since.get_or_insert(now);
        self.armed = 0;
    }

    /// The sound due at `now` while held, once per threshold.
    fn tick(&mut self, now: Instant) -> Option<Cue> {
        let held = now.duration_since(self.since?);
        if self.armed < 2 && held >= RESET_HOLD {
            self.armed = 2;
            Some(Cue::ResetArmed)
        } else if self.armed < 1 && held >= SETUP_HOLD {
            self.armed = 1;
            Some(Cue::SetupArmed)
        } else {
            None
        }
    }

    /// `kernel_held`: the hold by the event times, used when the press was
    /// never seen (whiteboxd started with the button down).
    fn release(&mut self, now: Instant, kernel_held: Duration) -> Outcome {
        let held = self.since.take().map_or(kernel_held, |s| now.duration_since(s));
        self.armed = 0;
        outcome(held)
    }

    fn next_deadline(&self) -> Option<Instant> {
        let since = self.since?;
        match self.armed {
            0 => Some(since + SETUP_HOLD),
            1 => Some(since + RESET_HOLD),
            _ => None,
        }
    }
}

/// Start watching the button (if it can't be opened, that is logged).
pub fn spawn(voice: Voice) {
    if let Err(e) = std::thread::Builder::new().name("button".into()).spawn(move || run(voice)) {
        log::error!("button: can't start its thread: {e}");
    }
}

fn sounds(c: Cue) -> Vec<Sound> {
    match c {
        Cue::Pressed => vec![Sound::Tone(Tone::ButtonPressed)],
        Cue::SetupArmed => vec![Sound::Tone(Tone::SetupArmed), Sound::Say(Phrase::ButtonSetup)],
        Cue::ResetArmed => vec![Sound::Tone(Tone::ResetArmed), Sound::Say(Phrase::ButtonReset)],
        Cue::Resetting => vec![Sound::Tone(Tone::Resetting), Sound::Say(Phrase::Resetting)],
    }
}

fn run(voice: Voice) {
    let mut button = match Button::open(T31Board::BUTTON_KEY) {
        Ok(b) => b,
        Err(e) => {
            log::error!("button: {e}; the button does nothing");
            return;
        }
    };
    log::info!("button: hold 5 s for setup mode, 20 s to factory-reset");
    let mut hold = Hold::default();
    let cue = |c: Cue| voice.interrupt(&sounds(c));
    loop {
        let timeout = hold.next_deadline().map_or(-1, |d| {
            // Round up so the deadline has passed when poll returns.
            d.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128 - 1) as i32 + 1
        });
        let mut fds = [wb_os::PollFd::new(button.fd())];
        if let Err(e) = wb_os::poll_readable(&mut fds, timeout) {
            log::error!("button: poll: {e}");
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let now = Instant::now();
        if fds[0].readable {
            match button.read() {
                Ok(Some(ButtonEvent::Pressed)) => {
                    hold.press(now);
                    cue(Cue::Pressed);
                }
                Ok(Some(ButtonEvent::Released(kernel_held))) => match hold.release(now, kernel_held) {
                    Outcome::Nothing => {}
                    Outcome::Setup => {
                        log::info!("button: held 5 s; setup mode");
                        crate::setup::request();
                    }
                    Outcome::FactoryReset => {
                        cue(Cue::Resetting);
                        factory_reset(voice.duration(Phrase::Resetting) + Duration::from_secs(1));
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    log::error!("button: read: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
        if let Some(c) = hold.tick(now) {
            cue(c);
        }
    }
}

/// Erase the camera's own data and reboot, like new. thingino's `firstboot -f`
/// erases the overlay and config backup partitions, clears the Wi-Fi from the
/// U-Boot env and reboots; the firmware itself (squashfs) stays.
fn factory_reset(after: Duration) {
    log::warn!("button: held 20 s; factory reset (erasing identity, owner, Wi-Fi and settings)");
    // Let the prompt be said; capped, in case the clip's length is nonsense.
    std::thread::sleep(after.min(Duration::from_secs(8)));
    match std::process::Command::new("/usr/sbin/firstboot").arg("-f").status() {
        Ok(s) => log::error!("button: firstboot exited ({s}) without rebooting"),
        Err(e) => log::error!("button: can't run firstboot: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn thresholds() {
        assert_eq!(outcome(Duration::from_millis(4999)), Outcome::Nothing);
        assert_eq!(outcome(5 * S), Outcome::Setup);
        assert_eq!(outcome(19 * S), Outcome::Setup);
        assert_eq!(outcome(20 * S), Outcome::FactoryReset);
        assert_eq!(outcome(90 * S), Outcome::FactoryReset);
    }

    #[test]
    fn cues_once_per_threshold() {
        let t0 = Instant::now();
        let mut h = Hold::default();
        h.press(t0);
        assert_eq!(h.next_deadline(), Some(t0 + SETUP_HOLD));
        assert_eq!(h.tick(t0 + 4 * S), None);
        assert_eq!(h.tick(t0 + 5 * S), Some(Cue::SetupArmed));
        assert_eq!(h.tick(t0 + 6 * S), None);
        assert_eq!(h.next_deadline(), Some(t0 + RESET_HOLD));
        assert_eq!(h.tick(t0 + 20 * S), Some(Cue::ResetArmed));
        assert_eq!(h.tick(t0 + 30 * S), None);
        assert_eq!(h.next_deadline(), None);
        assert_eq!(h.release(t0 + 31 * S, Duration::ZERO), Outcome::FactoryReset);
        assert_eq!(h.next_deadline(), None);
    }

    #[test]
    fn a_late_poll_skips_straight_to_the_reset_warning() {
        let t0 = Instant::now();
        let mut h = Hold::default();
        h.press(t0);
        assert_eq!(h.tick(t0 + 25 * S), Some(Cue::ResetArmed));
        assert_eq!(h.tick(t0 + 26 * S), None);
    }

    #[test]
    fn release_uses_the_monotonic_hold() {
        let t0 = Instant::now();
        let mut h = Hold::default();
        h.press(t0);
        // The kernel's (wall-clock) duration is ignored once the press was seen.
        assert_eq!(h.release(t0 + 7 * S, 60 * S), Outcome::Setup);
        // Next press starts fresh.
        h.press(t0 + 10 * S);
        assert_eq!(h.release(t0 + 11 * S, Duration::ZERO), Outcome::Nothing);
    }

    #[test]
    fn release_without_a_seen_press_uses_the_kernel_hold() {
        let mut h = Hold::default();
        assert_eq!(h.release(Instant::now(), 6 * S), Outcome::Setup);
        assert_eq!(h.release(Instant::now(), S), Outcome::Nothing);
    }
}
