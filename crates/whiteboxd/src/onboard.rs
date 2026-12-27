//! After the camera reads a setup code: follow it onto the network, chime on
//! completion, and speak out loud only when something goes wrong so whoever
//! holds the phone knows what to fix. Its own thread, checking every 2 s
//! (wpa_cli is a fork, kept off the media loop).
//!
//! A session runs while a code waits for its phone (`setup_pending`) or a
//! Wi-Fi switch is on trial ([`crate::wifi`]); both survive the restart a
//! switch takes:
//!
//! 1. Wi-Fi joined: the trial is kept (silent). Not joined within
//!    [`WIFI_WAIT`]: "can't find that network" (not in a scan) or "the
//!    password may be wrong", then back to the old network (restart) or, with
//!    none, straight back to listening for a new code.
//! 2. No address from the router within [`ADDRESS_WAIT`]: spoken, and again
//!    every [`REPEAT`].
//! 3. Hub not reached within [`SERVER_WAIT`] of having an address: "can't
//!    reach the Whitebox server", again every [`REPEAT`]. (The network is
//!    right, so the trial is kept: it's the internet, not the password.)
//! 4. The phone claims the camera: success chime. The code expires unclaimed
//!    (media.rs `CLAIM_WAIT`): "Setup didn't finish on the phone".
//!
//! Every failure ends in setup mode ([`crate::setup::request`]), since each
//! prompt says to show a new code: an owned camera isn't listening otherwise.
//! Across the restart that going back to the old Wi-Fi takes, [`RELISTEN`]
//! carries that over.
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::signaling::{SharedTrust, ONLINE};
use crate::voice::{Phrase, Sound, Voice};
use crate::wifi;

const EVERY: Duration = Duration::from_secs(2);
pub const WIFI_WAIT: Duration = Duration::from_secs(45);
/// Minimum wait before acting on `wpa_supplicant`'s `[TEMP-DISABLED]` fast-fail.
const FAST_FAIL_MIN: Duration = Duration::from_secs(6);
const ADDRESS_WAIT: Duration = Duration::from_secs(30);
const SERVER_WAIT: Duration = Duration::from_secs(45);
const REPEAT: Duration = Duration::from_secs(120);
/// Enter setup mode once after the next start (on flash: survives a reboot).
const RELISTEN: &str = "/etc/whitebox/setup-on-boot";

pub fn spawn(trust: SharedTrust, voice: Voice) {
    let spawned = std::thread::Builder::new().name("onboard".into()).spawn(move || {
        wb_os::lower_thread_priority();
        if std::fs::remove_file(RELISTEN).is_ok() {
            log::info!("onboard: back after a failed Wi-Fi switch; listening for a new code");
            crate::setup::request();
        }
        let mut w = Watch::new(trust.lock().unwrap_or_else(|p| p.into_inner()).claims());
        loop {
            let (pending, claims) = {
                let t = trust.lock().unwrap_or_else(|p| p.into_inner());
                (t.setup_pending(), t.claims())
            };
            let trial = wifi::trial();
            let target = trial.clone().or_else(wifi::configured_ssid);
            let input = Input {
                now: Instant::now(),
                pending,
                claims,
                wifi: if pending || trial.is_some() { wifi::status(target.as_deref()) } else { wifi::Status::default() },
                trial,
                online: ONLINE.load(Ordering::Relaxed),
            };
            for act in w.step(&input) {
                run(act, &trust, &voice);
            }
            std::thread::sleep(EVERY);
        }
    });
    if let Err(e) = spawned {
        log::error!("onboard: can't start its thread: {e}");
    }
}

/// What the watcher wants done.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    Say(Vec<Sound>),
    /// The trial network works.
    Commit,
    /// The trial network failed: say this, then go back.
    WifiFailed { ssid: String },
    /// Listen for a new setup code.
    Listen,
}

fn run(act: Act, trust: &SharedTrust, voice: &Voice) {
    match act {
        Act::Say(s) => voice.play(&s),
        Act::Commit => wifi::commit(),
        Act::Listen => crate::setup::request(),
        Act::WifiFailed { ssid } => {
            let found = wifi::in_range(&ssid);
            log::warn!("onboard: Wi-Fi '{ssid}' didn't connect in {} s ({})", WIFI_WAIT.as_secs(), if found { "in range: password?" } else { "not in range" });
            let why = if found { Phrase::WifiWrongPassword } else { Phrase::WifiNotFound };
            voice.play(&[Sound::Tone(crate::setup::Tone::Error), Sound::Say(why)]);
            // The code is spent: listen for a corrected one.
            trust.lock().unwrap_or_else(|p| p.into_inner()).cancel_setup();
            if !wifi::restore() {
                crate::setup::request();
            } else {
                log::warn!("onboard: going back to the previous Wi-Fi");
                if let Err(e) = std::fs::write(RELISTEN, b"") {
                    log::warn!("onboard: {RELISTEN}: {e}");
                }
                voice.say(Phrase::WifiRestoring);
                std::thread::sleep(voice.duration(why) + voice.duration(Phrase::WifiRestoring) + Duration::from_secs(3));
                let _ = std::process::Command::new("sync").status();
                let _ = std::process::Command::new("reboot").status();
            }
        }
    }
}

struct Input {
    now: Instant,
    pending: bool,
    claims: u64,
    trial: Option<String>,
    online: bool,
    wifi: wifi::Status,
}

#[derive(Default)]
struct Session {
    since: Option<Instant>,
    wifi_ok: bool,
    connected_at: Option<Instant>,
    address_at: Option<Instant>,
    next_no_address: Option<Instant>,
    next_no_server: Option<Instant>,
    /// We ended it (Wi-Fi failed): not a timeout.
    gave_up: bool,
}

struct Watch {
    claims: u64,
    session: Option<Session>,
}

impl Watch {
    fn new(claims: u64) -> Self {
        Self { claims, session: None }
    }

    fn step(&mut self, i: &Input) -> Vec<Act> {
        let mut out = Vec::new();
        let error = |p: Phrase| Act::Say(vec![Sound::Tone(crate::setup::Tone::Error), Sound::Say(p)]);

        if i.claims != self.claims {
            self.claims = i.claims;
            self.session = None;
            if i.trial.is_some() {
                out.push(Act::Commit);
            }
            out.push(Act::Say(vec![Sound::Tone(crate::setup::Tone::Success)]));
            return out;
        }

        if !i.pending && i.trial.is_none() {
            if let Some(s) = self.session.take() {
                if !s.gave_up && s.since.is_some() {
                    out.push(error(Phrase::SetupTimeout));
                    out.push(Act::Listen);
                }
            }
            return out;
        }

        let s = self.session.get_or_insert_with(Session::default);
        let since = *s.since.get_or_insert(i.now);

        // On trial, only the trial network counts: `wlan configure` just
        // rewrites the config, so until the restart the camera is still on
        // (and online through) the old network. Committing then would drop
        // the way back before the new one was ever tried.
        let joined = match &i.trial {
            Some(t) => i.wifi.connected && i.wifi.ssid.as_deref() == Some(t.as_str()),
            None => i.online || i.wifi.connected,
        };
        if joined {
            if !s.wifi_ok {
                s.wifi_ok = true;
                s.connected_at = Some(i.now);
                if i.trial.is_some() {
                    out.push(Act::Commit);
                }
            }
        } else if !s.wifi_ok
            && !s.gave_up
            && (i.now.duration_since(since) >= WIFI_WAIT || (i.wifi.temp_disabled && i.now.duration_since(since) >= FAST_FAIL_MIN))
        {
            s.gave_up = true;
            let ssid = i.trial.clone().or_else(|| i.wifi.ssid.clone()).or_else(wifi::configured_ssid).unwrap_or_default();
            out.push(Act::WifiFailed { ssid });
            return out;
        }

        if !i.pending || !s.wifi_ok {
            // A trial without a code (it was cancelled): only Wi-Fi mattered.
            // Not joined yet (or still on the old network before the
            // restart): nothing to say about the address or the server.
            return out;
        }

        if i.online || !i.wifi.connected {
            return out;
        }
        match (&i.wifi.ip, s.connected_at) {
            (None, Some(at)) if i.now.duration_since(at) >= ADDRESS_WAIT => {
                if s.next_no_address.is_none_or(|t| i.now >= t) {
                    s.next_no_address = Some(i.now + REPEAT);
                    out.push(error(Phrase::NoAddress));
                    out.push(Act::Listen);
                }
            }
            (Some(_), _) => {
                let at = *s.address_at.get_or_insert(i.now);
                if i.now.duration_since(at) >= SERVER_WAIT && s.next_no_server.is_none_or(|t| i.now >= t) {
                    s.next_no_server = Some(i.now + REPEAT);
                    out.push(error(Phrase::NoServer));
                    out.push(Act::Listen);
                }
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(acts: &[Act]) -> Vec<Phrase> {
        acts.iter()
            .flat_map(|a| match a {
                Act::Say(s) => s.iter().filter_map(|s| if let Sound::Say(p) = s { Some(*p) } else { None }).collect(),
                _ => vec![],
            })
            .collect()
    }

    struct Sim {
        w: Watch,
        t0: Instant,
        i: Input,
    }

    impl Sim {
        fn new() -> Self {
            let t0 = Instant::now();
            Sim { w: Watch::new(0), t0, i: Input { now: t0, pending: true, claims: 0, trial: Some("Home".into()), online: false, wifi: wifi::Status::default() } }
        }
        fn at(&mut self, secs: u64) -> Vec<Act> {
            self.i.now = self.t0 + Duration::from_secs(secs);
            self.w.step(&self.i)
        }
        fn connect(&mut self, ip: bool) {
            self.i.wifi = wifi::Status { connected: true, ssid: Some("Home".into()), ip: ip.then(|| "10.0.0.5".into()), temp_disabled: false };
        }
    }

    #[test]
    fn happy_path_uses_chimes_only() {
        let mut s = Sim::new();
        assert!(s.at(0).is_empty());
        assert!(s.at(2).is_empty());
        s.connect(true);
        let a = s.at(10);
        assert!(a.contains(&Act::Commit));
        assert!(said(&a).is_empty());
        assert!(s.at(12).is_empty());
        s.i.online = true;
        assert!(s.at(14).is_empty());
        s.i.claims = 1;
        s.i.pending = false;
        s.i.trial = None;
        let a = s.at(20);
        assert_eq!(a, vec![Act::Say(vec![Sound::Tone(crate::setup::Tone::Success)])]);
        assert!(said(&a).is_empty());
        assert!(s.at(22).is_empty());
    }

    #[test]
    fn wifi_that_never_connects_fails_once() {
        let mut s = Sim::new();
        s.at(0);
        assert!(s.at(44).is_empty());
        assert_eq!(s.at(45), vec![Act::WifiFailed { ssid: "Home".into() }]);
        assert!(s.at(47).is_empty());
        // run() cancels the code and ends the trial: no "timed out" on top.
        s.i.pending = false;
        s.i.trial = None;
        assert!(s.at(49).is_empty());
    }

    #[test]
    fn temp_disabled_fails_fast() {
        let mut s = Sim::new();
        s.at(0);
        s.i.wifi.temp_disabled = true;
        // Ignored before FAST_FAIL_MIN in case of stale state.
        assert!(s.at(4).is_empty());
        assert_eq!(s.at(6), vec![Act::WifiFailed { ssid: "Home".into() }]);
        assert!(s.at(8).is_empty());
    }

    #[test]
    fn old_network_before_the_restart_does_not_commit_the_trial() {
        let mut s = Sim::new();
        // Still on (and online through) the old network: `wlan configure`
        // only rewrote the config; the restart hasn't happened yet.
        s.i.online = true;
        s.i.wifi = wifi::Status { connected: true, ssid: Some("Old".into()), ip: Some("10.0.0.5".into()), temp_disabled: false };
        for t in (0..60).step_by(2) {
            let a = s.at(t);
            assert!(!a.contains(&Act::Commit), "committed at {t} s");
            assert!(said(&a).is_empty(), "spoke at {t} s: {:?}", said(&a));
        }
        // After the restart, on the trial network: now it commits.
        s.connect(true);
        let a = s.at(62);
        assert!(a.contains(&Act::Commit));
        assert!(said(&a).is_empty());
    }

    #[test]
    fn online_already_is_silent_until_claim() {
        let mut s = Sim::new();
        s.i.trial = None;
        s.i.online = true;
        s.connect(true);
        assert!(s.at(0).is_empty());
    }

    #[test]
    fn no_address_then_no_server_repeat() {
        let mut s = Sim::new();
        s.at(0);
        s.connect(false);
        assert!(said(&s.at(5)).is_empty());
        assert!(s.at(30).is_empty());
        let a = s.at(35);
        assert_eq!(said(&a), vec![Phrase::NoAddress]);
        assert!(a.contains(&Act::Listen));
        assert!(s.at(100).is_empty());
        assert_eq!(said(&s.at(155)), vec![Phrase::NoAddress]);
        s.connect(true);
        assert!(s.at(160).is_empty());
        let a = s.at(205);
        assert_eq!(said(&a), vec![Phrase::NoServer]);
        assert!(a.contains(&Act::Listen));
        assert!(s.at(300).is_empty());
        assert_eq!(said(&s.at(325)), vec![Phrase::NoServer]);
    }

    #[test]
    fn unclaimed_code_times_out() {
        let mut s = Sim::new();
        s.i.trial = None;
        s.i.online = true;
        s.at(0);
        s.i.pending = false;
        let a = s.at(900);
        assert_eq!(said(&a), vec![Phrase::SetupTimeout]);
        assert!(a.contains(&Act::Listen));
        assert!(s.at(902).is_empty());
    }

    #[test]
    fn nothing_to_watch_says_nothing() {
        let mut s = Sim::new();
        s.i.pending = false;
        s.i.trial = None;
        assert!(s.at(0).is_empty());
        assert!(s.at(1000).is_empty());
    }
}
