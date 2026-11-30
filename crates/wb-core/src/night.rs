//! Day/night: the device trait plus a pure, host-tested switching policy.
use std::time::Duration;

use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayNight {
    Day,
    Night,
}

/// What the image pipeline sees, for deciding day vs night.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LightLevel {
    /// Mean scene luma, 0..255.
    pub luma: i32,
    /// Total sensor+ISP gain (device units; rises sharply in the dark).
    pub gain: u32,
}

/// Coordinated night vision: IR-cut filter + IR illuminator + ISP mode.
pub trait NightVision {
    fn set_mode(&mut self, mode: DayNight) -> Result<()>;
    /// Last mode applied (None before the first `set_mode`).
    fn mode(&self) -> Option<DayNight>;
    fn light_level(&self) -> Result<LightLevel>;
}

#[derive(Debug, Clone, Copy)]
pub struct AutoDayNightConfig {
    /// Go to night if luma drops below this...
    pub night_luma_below: i32,
    /// ...or gain rises above this.
    pub night_gain_above: u32,
    /// Return to day when gain falls below this fraction of the gain measured
    /// once settled at night (the IR illuminator itself lowers gain, so an
    /// absolute day threshold would flap).
    pub day_gain_fraction: f32,
    /// A condition must hold this long before switching.
    pub hold: Duration,
    /// After switching to night, wait this long before sampling the baseline.
    pub settle: Duration,
}

impl Default for AutoDayNightConfig {
    fn default() -> Self {
        // Defaults from thingino's raptor `ric` luma trigger, which is tuned
        // on Wyze hardware.
        Self {
            night_luma_below: 20,
            night_gain_above: 80_000,
            day_gain_fraction: 0.25,
            hold: Duration::from_secs(5),
            settle: Duration::from_secs(3),
        }
    }
}

/// Hysteresis state machine for automatic day/night. Feed it samples with a
/// timestamp; it says when to switch. No I/O, fully deterministic.
#[derive(Debug, Clone)]
pub struct AutoDayNight {
    cfg: AutoDayNightConfig,
    mode: DayNight,
    pending_since: Option<Duration>,
    night_since: Option<Duration>,
    night_baseline_gain: Option<u32>,
}

impl AutoDayNight {
    pub fn new(cfg: AutoDayNightConfig, initial: DayNight) -> Self {
        Self {
            cfg,
            mode: initial,
            pending_since: None,
            night_since: None,
            night_baseline_gain: None,
        }
    }

    pub fn mode(&self) -> DayNight {
        self.mode
    }

    /// `now` is any monotonic time. Returns `Some(new_mode)` when a switch is due.
    pub fn update(&mut self, now: Duration, level: LightLevel) -> Option<DayNight> {
        let wants_switch = match self.mode {
            DayNight::Day => {
                level.luma < self.cfg.night_luma_below || level.gain > self.cfg.night_gain_above
            }
            DayNight::Night => {
                let settled = self
                    .night_since
                    .is_none_or(|t| now.saturating_sub(t) >= self.cfg.settle);
                if settled && self.night_baseline_gain.is_none() {
                    self.night_baseline_gain = Some(level.gain.max(1));
                }
                match self.night_baseline_gain {
                    Some(base) => (level.gain as f32) < base as f32 * self.cfg.day_gain_fraction,
                    None => false,
                }
            }
        };
        if !wants_switch {
            self.pending_since = None;
            return None;
        }
        let since = *self.pending_since.get_or_insert(now);
        if now.saturating_sub(since) < self.cfg.hold {
            return None;
        }
        self.pending_since = None;
        self.mode = match self.mode {
            DayNight::Day => {
                self.night_since = Some(now);
                self.night_baseline_gain = None;
                DayNight::Night
            }
            DayNight::Night => {
                self.night_since = None;
                self.night_baseline_gain = None;
                DayNight::Day
            }
        };
        Some(self.mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }
    fn lvl(luma: i32, gain: u32) -> LightLevel {
        LightLevel { luma, gain }
    }

    #[test]
    fn stays_day_in_bright_light() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        for t in 0..60 {
            assert_eq!(a.update(s(t), lvl(120, 2_000)), None);
        }
    }

    #[test]
    fn switches_to_night_only_after_hold() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        assert_eq!(a.update(s(0), lvl(5, 200_000)), None);
        assert_eq!(a.update(s(4), lvl(5, 200_000)), None);
        assert_eq!(a.update(s(5), lvl(5, 200_000)), Some(DayNight::Night));
    }

    #[test]
    fn brief_dark_blip_does_not_switch() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        a.update(s(0), lvl(5, 200_000));
        a.update(s(3), lvl(120, 2_000)); // light came back
        assert_eq!(a.update(s(6), lvl(5, 200_000)), None);
    }

    #[test]
    fn returns_to_day_relative_to_night_baseline() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Night);
        // Settled at night with IR on: baseline gain 40k.
        assert_eq!(a.update(s(0), lvl(60, 40_000)), None);
        // Gain at 50% of baseline: not bright enough.
        assert_eq!(a.update(s(10), lvl(80, 20_000)), None);
        // Gain under 25% of baseline, held 5s -> day.
        assert_eq!(a.update(s(20), lvl(120, 5_000)), None);
        assert_eq!(a.update(s(25), lvl(120, 5_000)), Some(DayNight::Day));
    }
}
