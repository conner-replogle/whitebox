//! Motion: the device trait (zone samples) plus a pure, host-tested event
//! debouncer (ported from whitebox-rebirth, made deterministic: time is an
//! input, and both edges are reported).
use std::time::Duration;

use crate::error::Result;

/// One analysed frame: which grid zones moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MotionSample {
    /// Bit i set = zone i (row-major) moved.
    pub zones: u64,
    pub zone_count: u8,
    pub cols: u8,
}

impl MotionSample {
    /// Moved fraction of the frame in per-mille (zones are equal-sized).
    pub fn permille(&self) -> u32 {
        if self.zone_count == 0 {
            0
        } else {
            self.zones.count_ones() * 1000 / self.zone_count as u32
        }
    }
}

/// Where things moved in one analysed frame, finer than the zones: one
/// activity value per cell (0 = still), row-major, covering the whole frame.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MotionMap {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<u8>,
}

pub trait MotionSensor {
    /// Wait up to `timeout_ms` for the next analysed frame (0 = don't wait).
    fn poll(&mut self, timeout_ms: u32) -> Result<Option<MotionSample>>;
    /// The next fine-grained map, for sensors that have one (0 = don't wait).
    fn poll_map(&mut self, _timeout_ms: u32) -> Result<Option<MotionMap>> {
        Ok(None)
    }
}

/// A completed motion event, in the caller's time base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionEvent {
    pub start: Duration,
    pub end: Duration,
    pub peak_permille: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionTransition {
    Started { at: Duration },
    Ended(MotionEvent),
}

#[derive(Debug, Clone, Copy)]
pub struct MotionEventsConfig {
    /// Moved area that counts as motion, per-mille of the frame.
    pub trigger_permille: u32,
    /// Keep the event open this long after the last motion.
    pub post_roll: Duration,
}

impl Default for MotionEventsConfig {
    fn default() -> Self {
        // One zone of a 4x4 grid (62‰) triggers; 5 s post-roll as in rebirth.
        Self {
            trigger_permille: 60,
            post_roll: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MotionEvents {
    cfg: MotionEventsConfig,
    active: Option<(Duration, Duration, u32)>, // (start, last_move, peak)
}

impl MotionEvents {
    pub fn new(cfg: MotionEventsConfig) -> Self {
        Self { cfg, active: None }
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Feed a sample's per-mille at time `now`. Call regularly even without
    /// samples (permille 0) so events close on time.
    pub fn update(&mut self, now: Duration, permille: u32) -> Option<MotionTransition> {
        let moving = permille >= self.cfg.trigger_permille;
        match &mut self.active {
            None if moving => {
                self.active = Some((now, now, permille));
                Some(MotionTransition::Started { at: now })
            }
            None => None,
            Some((start, last, peak)) => {
                if moving {
                    *last = now;
                    *peak = (*peak).max(permille);
                }
                if now.saturating_sub(*last) >= self.cfg.post_roll {
                    let ev = MotionEvent {
                        start: *start,
                        end: now,
                        peak_permille: *peak,
                    };
                    self.active = None;
                    Some(MotionTransition::Ended(ev))
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn permille_from_zones() {
        let s = MotionSample {
            zones: 0b11,
            zone_count: 16,
            cols: 4,
        };
        assert_eq!(s.permille(), 125);
    }

    #[test]
    fn event_lifecycle_with_post_roll() {
        let mut m = MotionEvents::new(MotionEventsConfig::default());
        assert_eq!(m.update(ms(0), 0), None);
        assert_eq!(
            m.update(ms(100), 125),
            Some(MotionTransition::Started { at: ms(100) })
        );
        assert_eq!(m.update(ms(2_000), 250), None);
        assert_eq!(m.update(ms(6_000), 0), None); // 4 s quiet < 5 s post-roll
        assert_eq!(
            m.update(ms(7_000), 0),
            Some(MotionTransition::Ended(MotionEvent {
                start: ms(100),
                end: ms(7_000),
                peak_permille: 250
            }))
        );
        assert!(!m.is_active());
    }

    #[test]
    fn below_trigger_is_ignored() {
        let mut m = MotionEvents::new(MotionEventsConfig::default());
        assert_eq!(m.update(ms(0), 10), None);
        assert!(!m.is_active());
    }
}
