//! Push alerts: which paired phones to alert when motion starts, and the
//! settings they sent us (sealed) to do it: an APNs token, a push key for
//! this camera, a mode, and whether the phone is at home (its geofence).
//!
//! "Smart" alerts are decided here, on the camera, so the relay never learns
//! who is home: a phone in `away` mode isn't alerted while it is home, and in
//! `everyone_away` mode (the default) none is alerted while any paired phone
//! is home. See docs/security.md, "Push alerts".
//!
//! Kept in `/etc/whitebox/notify.json` (mode 600: it holds the push keys).
//! Runs on the signaling thread.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use wb_proto::{DetectClass, NotifyMode, NotifySettings};

/// At most one alert per phone this often (a busy scene starts many events).
pub const COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub settings: NotifySettings,
    /// Last reported presence; `None` until the phone says (treated as away).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<bool>,
    /// The phone's clock when it reported `home`: older reports (replays) are ignored.
    #[serde(default)]
    pub home_ts: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    devices: BTreeMap<String, Entry>,
}

pub struct Notify {
    path: Option<PathBuf>,
    devices: BTreeMap<String, Entry>,
    /// When each phone was last alerted (not saved: a restart may alert once more).
    last: BTreeMap<String, Instant>,
}

/// Why a settings message was refused.
pub fn check(s: &NotifySettings) -> Result<(), &'static str> {
    if !s.token.is_empty() && (s.token.len() < 32 || s.token.len() > 200 || !s.token.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("token is not hex");
    }
    if !wb_trust::push::valid_key(&s.key) {
        return Err("push key is not 32 bytes");
    }
    if s.mode == NotifyMode::Unknown {
        return Err("unknown mode");
    }
    Ok(())
}

impl Notify {
    /// Load the file (missing or unreadable: no settings yet). `None`: memory only (tests).
    pub fn load(path: Option<PathBuf>) -> Self {
        let devices = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| match serde_json::from_slice::<File>(&b) {
                Ok(f) => Some(f.devices),
                Err(e) => {
                    log::warn!("notify: {}: {e}; starting empty", path.as_ref().map_or(String::new(), |p| p.display().to_string()));
                    None
                }
            })
            .unwrap_or_default();
        Self { path, devices, last: BTreeMap::new() }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let data = serde_json::to_vec(&File { devices: self.devices.clone() }).expect("serializes");
        if let Err(e) = wb_trust::write_private(path, &data) {
            log::warn!("notify: saving: {e}");
        }
    }

    #[cfg(test)]
    pub fn entry(&self, device: &str) -> Option<&Entry> {
        self.devices.get(device)
    }

    /// A paired device's new settings (already checked with [`check`]).
    pub fn set(&mut self, device: &str, settings: NotifySettings) {
        match self.devices.get_mut(device) {
            Some(e) => {
                if e.settings != settings {
                    e.settings = settings;
                    self.save();
                }
            }
            None => {
                self.devices.insert(device.to_string(), Entry { settings, home: None, home_ts: 0 });
                self.save();
            }
        }
    }

    /// A device's presence report (`blob`, see wb-trust push.rs). Returns
    /// the new state if it changed. Refuses devices that haven't sent us a
    /// push key, blobs that don't open, and reports no newer than the last.
    pub fn presence(&mut self, device: &str, blob: &str) -> Result<Option<bool>, String> {
        let e = self.devices.get_mut(device).ok_or("no push key from this device")?;
        let p = wb_trust::push::open_presence(&e.settings.key, device, blob).map_err(|e| e.to_string())?;
        if p.ts <= e.home_ts {
            return Ok(None);
        }
        let changed = e.home != Some(p.home);
        e.home = Some(p.home);
        e.home_ts = p.ts;
        self.save();
        Ok(changed.then_some(p.home))
    }

    /// Apple says this token is dead.
    pub fn token_gone(&mut self, device: &str) {
        if let Some(e) = self.devices.get_mut(device) {
            if !e.settings.token.is_empty() {
                e.settings.token.clear();
                self.save();
            }
        }
    }

    /// Drop devices that are no longer paired.
    pub fn retain(&mut self, paired: impl Fn(&str) -> bool) {
        let before = self.devices.len();
        self.devices.retain(|id, _| paired(id));
        self.last.retain(|id, _| paired(id));
        if self.devices.len() != before {
            self.save();
        }
    }

    /// Whether any paired device is home.
    pub fn anyone_home(&self, paired: &impl Fn(&str) -> bool) -> bool {
        self.devices.iter().any(|(id, e)| paired(id) && e.home == Some(true))
    }

    /// Motion started: the paired devices that want *unfiltered* motion alerts
    /// now (empty `classes`) and mark them alerted. Devices with a non-empty
    /// `classes` filter wait for [`Self::detected`] so false motion does not
    /// burn their cooldown.
    pub fn motion(&mut self, now: Instant, paired: impl Fn(&str) -> bool) -> Vec<(String, Entry)> {
        self.select(now, None, paired)
    }

    /// Object classes confirmed during an active motion event: the paired
    /// devices whose `classes` filter overlaps `labels` and are eligible now
    /// (marking them alerted).
    pub fn detected(
        &mut self,
        now: Instant,
        labels: &[DetectClass],
        paired: impl Fn(&str) -> bool,
    ) -> Vec<(String, Entry)> {
        if labels.is_empty() {
            return Vec::new();
        }
        self.select(now, Some(labels), paired)
    }

    fn select(
        &mut self,
        now: Instant,
        labels: Option<&[DetectClass]>,
        paired: impl Fn(&str) -> bool,
    ) -> Vec<(String, Entry)> {
        let anyone_home = self.anyone_home(&paired);
        let mut out = Vec::new();
        for (id, e) in &self.devices {
            if !paired(id) || e.settings.token.is_empty() || !wb_trust::push::valid_key(&e.settings.key) {
                continue;
            }
            let class_match = match labels {
                None => e.settings.classes.is_empty(),
                Some(got) => {
                    !e.settings.classes.is_empty()
                        && e.settings
                            .classes
                            .iter()
                            .any(|c| *c != DetectClass::Unknown && got.contains(c))
                }
            };
            if !class_match {
                continue;
            }
            let wanted = match e.settings.mode {
                NotifyMode::Always => true,
                NotifyMode::Away => e.home != Some(true),
                NotifyMode::EveryoneAway => !anyone_home,
                NotifyMode::Off | NotifyMode::Unknown => false,
            };
            if !wanted {
                continue;
            }
            if self.last.get(id).is_some_and(|t| now.duration_since(*t) < COOLDOWN) {
                continue;
            }
            out.push((id.clone(), e.clone()));
        }
        for (id, _) in &out {
            self.last.insert(id.clone(), now);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wb_proto::PushEnv;

    fn settings(mode: NotifyMode) -> NotifySettings {
        NotifySettings {
            token: "ab".repeat(32),
            env: PushEnv::Sandbox,
            key: wb_trust::b64u(&[1; 32]),
            mode,
            images: true,
            classes: Vec::new(),
        }
    }

    fn ids(v: &[(String, Entry)]) -> Vec<&str> {
        v.iter().map(|(id, _)| id.as_str()).collect()
    }

    /// The phone's report, as it would send it.
    fn report(n: &mut Notify, device: &str, home: bool, ts: u64) -> Result<Option<bool>, String> {
        let key = n.entry(device).map(|e| e.settings.key.clone()).unwrap_or_else(|| wb_trust::b64u(&[1; 32]));
        let blob = wb_trust::push::seal_presence_with(&key, device, &wb_proto::PresenceNote { home, ts }, [9; 12]).unwrap();
        n.presence(device, &blob)
    }

    #[test]
    fn modes_presence_and_cooldown() {
        let paired = |id: &str| id != "gone";
        let mut n = Notify::load(None);
        n.set("me", settings(NotifyMode::Away));
        n.set("partner", settings(NotifyMode::EveryoneAway));
        n.set("always", settings(NotifyMode::Always));
        n.set("off", settings(NotifyMode::Off));
        n.set("gone", settings(NotifyMode::Always));
        let t0 = Instant::now();
        // Nobody has said where they are: treated as away.
        assert_eq!(ids(&n.motion(t0, paired)), ["always", "me", "partner"]);
        // Within the cooldown: nothing.
        assert!(n.motion(t0 + Duration::from_secs(10), paired).is_empty());

        // I'm home: no alert for me, and none for `everyone_away` phones.
        let t1 = t0 + COOLDOWN;
        assert_eq!(report(&mut n, "me", true, 100), Ok(Some(true)));
        assert_eq!(report(&mut n, "me", true, 101), Ok(None));
        assert_eq!(ids(&n.motion(t1, paired)), ["always"]);
        // A replayed "away" from before doesn't count.
        assert_eq!(report(&mut n, "me", false, 50), Ok(None));
        assert_eq!(n.entry("me").unwrap().home, Some(true));
        // Unknown devices and junk are refused.
        assert!(report(&mut n, "stranger", true, 1).is_err());
        assert!(n.presence("me", "AAAA").is_err());

        // I left, the partner is home: I'm alerted; the partner isn't.
        let t2 = t1 + COOLDOWN;
        report(&mut n, "me", false, 200).unwrap();
        report(&mut n, "partner", true, 200).unwrap();
        assert_eq!(ids(&n.motion(t2, paired)), ["always", "me"]);

        // A removed device being "home" doesn't silence anyone.
        let t3 = t2 + COOLDOWN;
        report(&mut n, "partner", false, 300).unwrap();
        report(&mut n, "gone", true, 300).unwrap();
        assert_eq!(ids(&n.motion(t3, paired)), ["always", "me", "partner"]);
    }

    #[test]
    fn dead_tokens_bad_settings_and_persistence() {
        let dir = std::env::temp_dir().join(format!("wb-notify-{}", std::process::id()));
        let path = dir.join("notify.json");
        let _ = std::fs::remove_dir_all(&dir);
        let mut n = Notify::load(Some(path.clone()));
        n.set("me", settings(NotifyMode::Always));
        // A brand-new device's settings must be persisted immediately even before any presence report.
        assert!(Notify::load(Some(path.clone())).entry("me").is_some());
        report(&mut n, "me", true, 1).unwrap();
        let again = Notify::load(Some(path.clone()));
        assert_eq!(again.entry("me").unwrap().home, Some(true));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

        n.token_gone("me");
        assert!(n.motion(Instant::now(), |_| true).is_empty());
        n.retain(|_| false);
        assert!(Notify::load(Some(path)).entry("me").is_none());
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(check(&settings(NotifyMode::Away)).is_ok());
        assert!(check(&NotifySettings { token: "zz".repeat(32), ..settings(NotifyMode::Away) }).is_err());
        assert!(check(&NotifySettings { key: "short".into(), ..settings(NotifyMode::Away) }).is_err());
        // An empty token is allowed: it turns alerts off but keeps presence.
        assert!(check(&NotifySettings { token: String::new(), ..settings(NotifyMode::Away) }).is_ok());
    }

    #[test]
    fn filtered_devices_skip_raw_motion_and_preserve_cooldown() {
        let mut n = Notify::load(None);
        let mut s_person = settings(NotifyMode::Always);
        s_person.classes = vec![DetectClass::Person];
        let mut s_pet = settings(NotifyMode::Always);
        s_pet.classes = vec![DetectClass::Pet];
        n.set("all", settings(NotifyMode::Always));
        n.set("person_only", s_person);
        n.set("pet_only", s_pet);

        let paired = |_: &str| true;
        let t0 = Instant::now();
        // Raw motion only alerts unfiltered devices; filtered devices don't burn cooldown.
        assert_eq!(ids(&n.motion(t0, paired)), vec!["all"]);
        // Vehicle confirmed: nobody filtered for Vehicle.
        assert!(n.detected(t0 + Duration::from_secs(1), &[DetectClass::Vehicle], paired).is_empty());
        // Person confirmed 5 s later: person_only alerts immediately!
        assert_eq!(
            ids(&n.detected(t0 + Duration::from_secs(5), &[DetectClass::Person], paired)),
            vec!["person_only"]
        );
        // Second person detection within 60 s respects cooldown, while pet_only still alerts.
        assert_eq!(
            ids(&n.detected(
                t0 + Duration::from_secs(10),
                &[DetectClass::Person, DetectClass::Pet],
                paired
            )),
            vec!["pet_only"]
        );
        // After cooldown expires, person_only can alert again.
        assert_eq!(
            ids(&n.detected(t0 + Duration::from_secs(66), &[DetectClass::Person], paired)),
            vec!["person_only"]
        );
    }
}
