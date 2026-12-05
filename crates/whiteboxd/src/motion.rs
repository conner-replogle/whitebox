//! Motion in the media loop: events (zone detector), boxes around what moves
//! (block detector), and tracking (turning the camera to follow). Sampled
//! every 100 ms: IVS has no fd.
//!
//! While the motor turns, and briefly after, the whole picture "moves": both
//! detectors are ignored then, whether tracking or a viewer moved it (before,
//! panning by hand opened false motion events).
use std::time::{Duration, Instant};

use wb_core::{
    HighlightConfig, Highlighter, MotionEvents, MotionEventsConfig, MotionSensor, MotionTransition, Ptz, Rect, Result,
    TrackMove, Tracker, TrackerConfig,
};
use wb_device_t31::PanV3;
use wb_proto::MotionBox;

const PERIOD: Duration = Duration::from_millis(100);
/// Boxes go out at most this often (they change with every analysed frame).
const BOX_INTERVAL: Duration = Duration::from_millis(200);
/// Unchanged boxes are sent again this often (the app drops stale ones after 3 s).
const BOX_REPEAT: Duration = Duration::from_secs(1);
/// No motion for this long after start (AE and the detectors settle).
const WARMUP: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Tick {
    pub transition: Option<MotionTransition>,
    /// New boxes for live viewers (empty: clear them).
    pub boxes: Option<Vec<MotionBox>>,
}

pub struct MotionCtl {
    started: Instant,
    next: Instant,
    events: MotionEvents,
    highlighter: Highlighter,
    tracker: Tracker,
    /// Last applied active state of the IVS block detector channel.
    blocks_active: Option<bool>,
    boxes: Vec<Rect>,
    sent: Vec<MotionBox>,
    last_sent: Instant,
    /// This event so far: box updates sent, largest box (for the log).
    box_updates: u32,
    largest: Option<Rect>,
}

impl MotionCtl {
    pub fn new(started: Instant, tracking: bool) -> Self {
        log::info!("motion: tracking {}", if tracking { "on" } else { "off" });
        Self {
            started,
            next: started,
            events: MotionEvents::new(MotionEventsConfig::default()),
            highlighter: Highlighter::new(HighlightConfig::default()),
            tracker: Tracker::new(TrackerConfig::default(), tracking),
            blocks_active: None,
            boxes: Vec::new(),
            sent: Vec::new(),
            last_sent: started,
            box_updates: 0,
            largest: None,
        }
    }

    fn rel(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started)
    }

    pub fn tracking(&self) -> bool {
        self.tracker.enabled()
    }

    pub fn is_active(&self) -> bool {
        self.events.is_active()
    }

    /// Turn tracking on or off (the caller remembers it).
    pub fn set_tracking(&mut self, on: bool) {
        self.tracker.set_enabled(on);
        log::info!("motion: tracking {}", if on { "on" } else { "off" });
    }

    /// A viewer moved the camera.
    pub fn manual(&mut self, now: Instant) {
        self.tracker.manual(self.rel(now));
    }

    /// `hold_still`: don't move the camera now (setup mode: a phone is held up
    /// to the lens). `blind`: see nothing (privacy mode; a motion event in
    /// progress ends as if everything stopped moving). `need_boxes`: at least
    /// one live viewer is watching and wants motion highlight boxes.
    pub fn tick(&mut self, now: Instant, cam: &mut PanV3, hold_still: bool, blind: bool, need_boxes: bool) -> Result<Tick> {
        if now < self.next {
            return Ok(Tick::default());
        }
        self.next = now + PERIOD;
        let rel = self.rel(now);
        let want_blocks = !blind && (self.tracker.enabled() || need_boxes);
        let Some(m) = cam.motion() else { return Ok(Tick::default()) };
        if self.blocks_active != Some(want_blocks) {
            if let Err(e) = m.set_blocks_active(want_blocks) {
                log::warn!("motion: set_blocks_active({want_blocks}): {e}");
            } else {
                self.blocks_active = Some(want_blocks);
                self.highlighter.reset();
                self.boxes.clear();
            }
        }
        let t = Instant::now();
        // Non-blocking drain (timeout 0): IVS zone results arrive every ~400 ms,
        // so passing timeout 1 slept ~10 ms on the 3 out of 4 ticks with no result.
        let mut max_permille = 0u32;
        for _ in 0..4 {
            match m.poll(0)? {
                Some(s) => max_permille = max_permille.max(s.permille()),
                None => break,
            }
        }
        // Every analysed block map since the last tick, only when block detector is active.
        let mut maps = Vec::new();
        if want_blocks {
            while maps.len() < 8 {
                match m.poll_map(0)? {
                    Some(map) => maps.push(map),
                    None => break,
                }
            }
        }
        if t.elapsed() > Duration::from_millis(20) {
            log::warn!("motion: polling blocked for {:?}", t.elapsed());
        }

        let pos = cam.ptz().and_then(|p| p.position().ok());
        let moving = pos.is_some_and(|p| p.moving);
        let suppressed = self.tracker.suppressed(rel, moving) || rel < WARMUP || blind;
        if suppressed || !want_blocks {
            self.highlighter.reset();
            self.boxes.clear();
        } else {
            for map in &maps {
                self.boxes = self.highlighter.update(map);
            }
        }
        let permille = if suppressed { 0 } else { max_permille };
        let transition = self.events.update(rel, permille);
        let active = self.events.is_active();

        if let (Some(pos), false) = (pos, hold_still || blind) {
            if let Some(TrackMove::To { pan, tilt }) = self.tracker.update(rel, &pos, self.boxes.first().copied(), active) {
                log::info!("motion: tracking → pan {pan} tilt {tilt} (from {} {})", pos.pan, pos.tilt);
                if let Some(p) = cam.ptz() {
                    if let Err(e) = p.move_to(pan, tilt) {
                        log::warn!("motion: tracking move failed: {e}");
                    }
                }
                // The boxes describe the old view.
                self.highlighter.reset();
                self.boxes.clear();
            }
        }

        if active {
            if let Some(b) = self.boxes.first().filter(|b| self.largest.is_none_or(|l| b.area() > l.area())) {
                self.largest = Some(*b);
            }
        }
        if let Some(MotionTransition::Ended(_)) = transition {
            match self.largest.take() {
                Some(b) => log::info!(
                    "motion: {} box updates; largest {:.0}% x {:.0}% at ({:.2}, {:.2})",
                    self.box_updates,
                    b.w * 100.0,
                    b.h * 100.0,
                    b.x,
                    b.y
                ),
                None => log::info!("motion: no boxes (nothing the block detector placed)"),
            }
            self.box_updates = 0;
        }
        let show: Vec<MotionBox> = if active { self.boxes.iter().map(to_wire).collect() } else { Vec::new() };
        let since = now.duration_since(self.last_sent);
        let changed = show != self.sent && (show.is_empty() || since >= BOX_INTERVAL);
        // Unchanged boxes are repeated: the app fades boxes it hasn't heard about.
        let keepalive = !show.is_empty() && since >= BOX_REPEAT;
        let boxes = if changed || keepalive {
            self.sent = show.clone();
            self.last_sent = now;
            self.box_updates += !show.is_empty() as u32;
            Some(show)
        } else {
            None
        };
        Ok(Tick { transition, boxes })
    }
}

fn to_wire(r: &Rect) -> MotionBox {
    // Four decimals is far finer than the detector's 8-pixel blocks.
    let q = |v: f32| (v.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0;
    MotionBox { x: q(r.x), y: q(r.y), w: q(r.w), h: q(r.h), label: None, score: None }
}
