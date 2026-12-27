//! Day/night: the device trait plus a pure, host-tested switching policy.
//!
//! Policy follows Wyze's "SoftCut" software photosensor (reverse-engineered
//! from stock Wyze Pan v3 firmware):
//! - Day → Night uses ISP exposure value (`ev`) with a stability check so
//!   passing shadows don't trigger a switch, plus an anti-flap `Interfere`
//!   guard if the camera oscillates.
//! - Night → Day uses `ev` together with AWB R/B statistics (`rgain`/`bgain`):
//!   under pure 850 nm IR the sensor settles near a fixed `(ir_rgain, ir_bgain)`
//!   anchor, while real visible light pulls them away—letting the camera return
//!   to day without blinking the IR LEDs off to probe. A slow-drift sunrise
//!   fallback handles gradual brightening even if WB barely shifts.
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
    /// Auto-exposure value (`IMPISPEVAttr.ev`; rises in the dark).
    pub ev: u32,
    /// Global AWB R-gain (`IMP_ISP_Tuning_GetWB_Statis`).
    pub rgain: u16,
    /// Global AWB B-gain (`IMP_ISP_Tuning_GetWB_Statis`).
    pub bgain: u16,
    /// Mean scene luma, 0..255 (diagnostic).
    pub luma: i32,
    /// Total sensor+ISP gain (diagnostic).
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
    /// Day → Night: switch when `ev` stays above this and is steady.
    pub day_to_night_ev: u32,
    /// Day → Night: continuous time `ev` must stay above `day_to_night_ev`.
    pub day_hold: Duration,
    /// Day → Night: latest `ev` must be within `1 ± day_stability` of the
    /// first sample in the hold window (rejects passing shadows / AE ramp).
    pub day_stability: f32,

    /// Anti-flap: if Day → Night triggers `flap_limit` times within
    /// `flap_window`, enter `Interfere` to stop oscillation.
    pub flap_window: Duration,
    pub flap_limit: usize,

    /// After switching to Night, ignore readings for this long while IR LEDs
    /// and AE/AWB settle.
    pub night_settle: Duration,

    /// AWB `(rgain, bgain)` anchor under pure 850 nm IR illumination.
    pub ir_rgain: u16,
    pub ir_bgain: u16,

    /// Night → Day (Scene 1, moderate visible light): `ev` below threshold
    /// AND clear WB shift away from the pure-IR anchor.
    pub scene1_ev_below: u32,
    pub scene1_ev_hold: Duration,
    pub scene1_rg_delta: u16,
    pub scene1_bg_delta: u16,
    pub scene1_wb_hold: Duration,

    /// Night → Day (Scene 2, brighter visible light, smaller WB shift).
    pub scene2_ev_below: u32,
    pub scene2_ev_hold: Duration,
    pub scene2_rg_delta: u16,
    pub scene2_bg_delta: u16,
    pub scene2_wb_hold: Duration,

    /// Night → Day (Scene 4, gradual sunrise fallback): across consecutive
    /// `drift_window` intervals, if `ev` falls by more than `drift_min_drop`
    /// for `drift_windows_required` windows in a row and `ev <= drift_ev_max`,
    /// return to Day even without a WB shift.
    pub drift_ev_max: u32,
    pub drift_window: Duration,
    pub drift_min_drop: u32,
    pub drift_windows_required: u32,

    /// Interfere (loop guard): build a baseline from this many consecutive
    /// samples within `1 ± interfere_baseline_stability`, then wait for `ev`
    /// to move outside `1 ± interfere_shift` for `interfere_confirm_hold`, or
    /// return to Day after `interfere_timeout`.
    pub interfere_baseline_samples: usize,
    pub interfere_baseline_stability: f32,
    pub interfere_shift: f32,
    pub interfere_confirm_hold: Duration,
    pub interfere_timeout: Duration,
}

impl Default for AutoDayNightConfig {
    fn default() -> Self {
        // GC2053 defaults from stock Wyze Pan v3 "SoftCut" (360 ms tick base).
        Self {
            day_to_night_ev: 188_000,
            day_hold: Duration::from_millis(3_600),
            day_stability: 0.13,

            flap_window: Duration::from_secs(54),
            flap_limit: 3,

            night_settle: Duration::from_millis(2_500),

            ir_rgain: 250,
            ir_bgain: 187,

            scene1_ev_below: 3_000,
            scene1_ev_hold: Duration::from_millis(8_300),
            scene1_rg_delta: 15,
            scene1_bg_delta: 10,
            scene1_wb_hold: Duration::from_millis(1_100),

            scene2_ev_below: 1_200,
            scene2_ev_hold: Duration::from_millis(8_300),
            scene2_rg_delta: 9,
            scene2_bg_delta: 7,
            scene2_wb_hold: Duration::from_millis(2_500),

            drift_ev_max: 10_000,
            drift_window: Duration::from_secs(72),
            drift_min_drop: 200,
            drift_windows_required: 10,

            interfere_baseline_samples: 8,
            interfere_baseline_stability: 0.08,
            interfere_shift: 0.12,
            interfere_confirm_hold: Duration::from_millis(1_100),
            interfere_timeout: Duration::from_secs(54 * 60),
        }
    }
}

#[derive(Debug, Clone)]
struct DayState {
    /// First sample & timestamp of a contiguous `ev > day_to_night_ev` run.
    pending: Option<(Duration, u32)>,
}

#[derive(Debug, Clone)]
struct NightState {
    /// Timestamp when Night was entered (`None` if already settled).
    entered_at: Option<Duration>,
    s1_ev_since: Option<Duration>,
    s1_wb_since: Option<Duration>,
    s2_ev_since: Option<Duration>,
    s2_wb_since: Option<Duration>,
    drift_last: Option<(Duration, u32)>,
    drift_streak: u32,
}

impl NightState {
    fn new(entered_at: Option<Duration>) -> Self {
        Self {
            entered_at,
            s1_ev_since: None,
            s1_wb_since: None,
            s2_ev_since: None,
            s2_wb_since: None,
            drift_last: None,
            drift_streak: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct InterfereState {
    entered_at: Duration,
    /// Stable baseline accumulation: `(first_ev, sum_ev, count)`.
    batch: Option<(u32, u64, usize)>,
    baseline: Option<u32>,
    darker_since: Option<Duration>,
    brighter_since: Option<Duration>,
}

impl InterfereState {
    fn new(entered_at: Duration) -> Self {
        Self {
            entered_at,
            batch: None,
            baseline: None,
            darker_since: None,
            brighter_since: None,
        }
    }
}

#[derive(Debug, Clone)]
enum State {
    Day(DayState),
    Night(NightState),
    Interfere(InterfereState),
}

/// SoftCut automatic day/night state machine. Feed it samples with a monotonic
/// timestamp; it returns `Some(new_mode)` when a hardware switch is due.
/// No I/O, fully deterministic.
#[derive(Debug, Clone)]
pub struct AutoDayNight {
    cfg: AutoDayNightConfig,
    state: State,
    /// Timestamps of recent Day → Night transitions for the anti-flap guard.
    flap_times: Vec<Duration>,
}

impl AutoDayNight {
    pub fn new(cfg: AutoDayNightConfig, initial: DayNight) -> Self {
        let state = match initial {
            DayNight::Day => State::Day(DayState { pending: None }),
            DayNight::Night => State::Night(NightState::new(None)),
        };
        Self {
            cfg,
            state,
            flap_times: Vec::new(),
        }
    }

    pub fn mode(&self) -> DayNight {
        match self.state {
            State::Day(_) => DayNight::Day,
            State::Night(_) | State::Interfere(_) => DayNight::Night,
        }
    }

    pub fn state_name(&self) -> &'static str {
        match self.state {
            State::Day(_) => "day",
            State::Night(_) => "night",
            State::Interfere(_) => "interfere",
        }
    }

    /// `now` is any monotonic time. Returns `Some(new_mode)` when a switch is due.
    pub fn update(&mut self, now: Duration, level: LightLevel) -> Option<DayNight> {
        match &mut self.state {
            State::Day(d) => {
                if level.ev <= self.cfg.day_to_night_ev {
                    d.pending = None;
                    return None;
                }
                let (since, first_ev) = match d.pending {
                    Some(p) => p,
                    None => {
                        d.pending = Some((now, level.ev));
                        return None;
                    }
                };
                if now.saturating_sub(since) < self.cfg.day_hold {
                    return None;
                }
                if !within_fraction(level.ev, first_ev, self.cfg.day_stability) {
                    // Darkness isn't steady yet (passing shadow or AE still ramping);
                    // restart the stability window from the current level.
                    d.pending = Some((now, level.ev));
                    return None;
                }
                self.flap_times
                    .retain(|&t| now.saturating_sub(t) <= self.cfg.flap_window);
                self.flap_times.push(now);
                if self.flap_times.len() >= self.cfg.flap_limit {
                    self.flap_times.clear();
                    self.state = State::Interfere(InterfereState::new(now));
                } else {
                    self.state = State::Night(NightState::new(Some(now)));
                }
                Some(DayNight::Night)
            }

            State::Night(n) => {
                if let Some(t) = n.entered_at {
                    if now.saturating_sub(t) < self.cfg.night_settle {
                        return None;
                    }
                }
                let rg_diff = level.rgain.abs_diff(self.cfg.ir_rgain);
                let bg_diff = level.bgain.abs_diff(self.cfg.ir_bgain);

                // Scene 1: moderate visible light + clear WB shift.
                let s1_ev = hold_met(
                    &mut n.s1_ev_since,
                    level.ev < self.cfg.scene1_ev_below,
                    now,
                    self.cfg.scene1_ev_hold,
                );
                let s1_wb = hold_met(
                    &mut n.s1_wb_since,
                    rg_diff >= self.cfg.scene1_rg_delta || bg_diff >= self.cfg.scene1_bg_delta,
                    now,
                    self.cfg.scene1_wb_hold,
                );
                if s1_ev && s1_wb {
                    self.state = State::Day(DayState { pending: None });
                    return Some(DayNight::Day);
                }

                // Scene 2: brighter visible light + smaller WB shift.
                let s2_ev = hold_met(
                    &mut n.s2_ev_since,
                    level.ev < self.cfg.scene2_ev_below,
                    now,
                    self.cfg.scene2_ev_hold,
                );
                let s2_wb = hold_met(
                    &mut n.s2_wb_since,
                    rg_diff >= self.cfg.scene2_rg_delta || bg_diff >= self.cfg.scene2_bg_delta,
                    now,
                    self.cfg.scene2_wb_hold,
                );
                if s2_ev && s2_wb {
                    self.state = State::Day(DayState { pending: None });
                    return Some(DayNight::Day);
                }

                // Scene 4: slow-drift sunrise fallback.
                match n.drift_last {
                    None => {
                        n.drift_last = Some((now, level.ev));
                    }
                    Some((last_at, last_ev))
                        if now.saturating_sub(last_at) >= self.cfg.drift_window =>
                    {
                        if last_ev.saturating_sub(level.ev) > self.cfg.drift_min_drop {
                            n.drift_streak += 1;
                        } else {
                            n.drift_streak = 0;
                        }
                        n.drift_last = Some((now, level.ev));
                        if n.drift_streak >= self.cfg.drift_windows_required
                            && level.ev <= self.cfg.drift_ev_max
                        {
                            self.state = State::Day(DayState { pending: None });
                            return Some(DayNight::Day);
                        }
                    }
                    _ => {}
                }

                None
            }

            State::Interfere(i) => {
                if now.saturating_sub(i.entered_at) >= self.cfg.interfere_timeout {
                    self.state = State::Day(DayState { pending: None });
                    return Some(DayNight::Day);
                }
                if now.saturating_sub(i.entered_at) < self.cfg.night_settle {
                    return None;
                }
                let Some(base) = i.baseline else {
                    let (first, sum, count) = match i.batch {
                        Some((f, s, c))
                            if within_fraction(level.ev, f, self.cfg.interfere_baseline_stability) =>
                        {
                            (f, s + level.ev as u64, c + 1)
                        }
                        _ => (level.ev, level.ev as u64, 1),
                    };
                    if count >= self.cfg.interfere_baseline_samples {
                        i.baseline = Some((sum / count as u64) as u32);
                        i.batch = None;
                    } else {
                        i.batch = Some((first, sum, count));
                    }
                    return None;
                };

                let hi = (base as f32) * (1.0 + self.cfg.interfere_shift);
                let lo = (base as f32) * (1.0 - self.cfg.interfere_shift);
                if hold_met(
                    &mut i.darker_since,
                    (level.ev as f32) > hi,
                    now,
                    self.cfg.interfere_confirm_hold,
                ) {
                    // Got noticeably darker: return to normal Night monitoring (already in Night).
                    self.state = State::Night(NightState::new(None));
                    return None;
                }
                if hold_met(
                    &mut i.brighter_since,
                    (level.ev as f32) < lo,
                    now,
                    self.cfg.interfere_confirm_hold,
                ) {
                    self.state = State::Day(DayState { pending: None });
                    return Some(DayNight::Day);
                }
                None
            }
        }
    }
}

fn hold_met(since: &mut Option<Duration>, active: bool, now: Duration, dur: Duration) -> bool {
    if !active {
        *since = None;
        return false;
    }
    let t = *since.get_or_insert(now);
    now.saturating_sub(t) >= dur
}

fn within_fraction(val: u32, reference: u32, tol: f32) -> bool {
    if reference == 0 {
        return val == 0;
    }
    let r = reference as f32;
    let v = val as f32;
    v >= r * (1.0 - tol) && v <= r * (1.0 + tol)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(m: u64) -> Duration {
        Duration::from_millis(m)
    }
    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }
    fn lvl(ev: u32, rgain: u16, bgain: u16) -> LightLevel {
        LightLevel {
            ev,
            rgain,
            bgain,
            luma: 0,
            gain: 0,
        }
    }

    #[test]
    fn stays_day_in_bright_and_dim_light() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        for t in 0..100 {
            assert_eq!(a.update(ms(t * 360), lvl(80_000, 350, 650)), None);
        }
    }

    #[test]
    fn switches_to_night_only_after_steady_hold() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        for i in 0..10 {
            assert_eq!(a.update(ms(i * 360), lvl(200_000, 300, 400)), None);
        }
        // At 10 * 360 ms = 3600 ms, steady within ±13% -> Night.
        assert_eq!(
            a.update(ms(10 * 360), lvl(210_000, 300, 400)),
            Some(DayNight::Night)
        );
    }

    #[test]
    fn unstable_dark_ramp_restarts_stability_window() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        assert_eq!(a.update(ms(0), lvl(190_000, 300, 400)), None);
        // At 3.6 s EV jumped +50% (outside ±13%), so it restarts instead of switching.
        assert_eq!(a.update(ms(3_600), lvl(290_000, 300, 400)), None);
        // 3.6 s later at steady ~295k -> now switches.
        assert_eq!(a.update(ms(7_200), lvl(295_000, 300, 400)), Some(DayNight::Night));
    }

    #[test]
    fn brief_dark_blip_does_not_switch() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        assert_eq!(a.update(ms(0), lvl(220_000, 300, 400)), None);
        assert_eq!(a.update(ms(2_000), lvl(5_000, 350, 600)), None); // light back
        assert_eq!(a.update(ms(4_000), lvl(220_000, 300, 400)), None);
    }

    #[test]
    fn stays_night_when_ir_reflection_lowers_ev_without_wb_shift() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Night);
        // Close object reflects IR: EV drops well below 1200, but WB stays near (250, 187).
        for t in 0..60 {
            assert_eq!(a.update(s(t), lvl(500, 252, 185)), None);
        }
    }

    #[test]
    fn night_to_day_scene1_moderate_light_and_wb_shift() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Night);
        // EV < 3000 (but >= 1200) + rgain shifted by +20 (>= 15).
        assert_eq!(a.update(ms(0), lvl(2_000, 270, 187)), None);
        assert_eq!(a.update(ms(8_000), lvl(2_000, 270, 187)), None);
        assert_eq!(
            a.update(ms(8_300), lvl(2_000, 270, 187)),
            Some(DayNight::Day)
        );
    }

    #[test]
    fn night_to_day_scene2_bright_light_and_small_wb_shift() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Night);
        // EV < 1200 + bgain shifted by +8 (>= 7, < 10 so Scene 1 won't trigger).
        assert_eq!(a.update(ms(0), lvl(800, 250, 195)), None);
        assert_eq!(a.update(ms(8_200), lvl(800, 250, 195)), None);
        assert_eq!(
            a.update(ms(8_300), lvl(800, 250, 195)),
            Some(DayNight::Day)
        );
    }

    #[test]
    fn night_to_day_scene4_gradual_sunrise_without_wb_shift() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Night);
        // WB stays dead-on pure IR, but EV falls by 500 every 72 s down to <= 10_000.
        let mut ev = 14_000u32;
        assert_eq!(a.update(s(0), lvl(ev, 250, 187)), None);
        for w in 1..=9 {
            ev -= 500;
            assert_eq!(a.update(s(w * 72), lvl(ev, 250, 187)), None);
        }
        // 10th consecutive drop, EV = 9_000 <= 10_000 -> Day.
        ev -= 500;
        assert_eq!(a.update(s(10 * 72), lvl(ev, 250, 187)), Some(DayNight::Day));
    }

    #[test]
    fn flapping_enters_interfere_and_exits_on_brightness_shift() {
        let mut a = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
        let mut t = 0u64;

        // 3 rapid Day -> Night cycles inside 54 s.
        for cycle in 0..3 {
            assert_eq!(a.update(ms(t), lvl(200_000, 300, 400)), None);
            t += 3_600;
            assert_eq!(
                a.update(ms(t), lvl(200_000, 300, 400)),
                Some(DayNight::Night)
            );
            if cycle < 2 {
                assert_eq!(a.state_name(), "night");
                t += 2_500; // settle
                assert_eq!(a.update(ms(t), lvl(800, 350, 500)), None);
                t += 8_300;
                assert_eq!(
                    a.update(ms(t), lvl(800, 350, 500)),
                    Some(DayNight::Day)
                );
                t += 500;
            }
        }
        assert_eq!(a.state_name(), "interfere");

        // Settle, then build 8-sample stable baseline around EV=5000.
        t += 2_500;
        for _ in 0..8 {
            assert_eq!(a.update(ms(t), lvl(5_000, 350, 500)), None);
            t += 360;
        }
        // Even with bright WB shift, EV at baseline does not exit Interfere.
        assert_eq!(a.update(ms(t), lvl(5_000, 350, 500)), None);

        // EV drops >12% below 5000 (< 4400) for >= 1.1 s -> Day.
        t += 360;
        assert_eq!(a.update(ms(t), lvl(4_000, 350, 500)), None);
        t += 1_100;
        assert_eq!(a.update(ms(t), lvl(4_000, 350, 500)), Some(DayNight::Day));
        assert_eq!(a.state_name(), "day");
    }

    #[test]
    fn interfere_times_out_to_day() {
        let mut cfg = AutoDayNightConfig::default();
        cfg.flap_limit = 1;
        let mut a = AutoDayNight::new(cfg, DayNight::Day);
        assert_eq!(a.update(ms(0), lvl(200_000, 300, 400)), None);
        assert_eq!(a.update(ms(3_600), lvl(200_000, 300, 400)), Some(DayNight::Night));
        assert_eq!(a.state_name(), "interfere");
        assert_eq!(
            a.update(ms(3_600) + s(54 * 60), lvl(5_000, 250, 187)),
            Some(DayNight::Day)
        );
    }
}
