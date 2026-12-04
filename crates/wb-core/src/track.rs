//! Where motion is, and following it: pure, host-tested logic.
//!
//! * [`Highlighter`] turns the block detector's maps ([`MotionMap`]) into a
//!   few boxes around what moved, for drawing over the video.
//! * [`Tracker`] decides pan/tilt moves that bring the moving thing to the
//!   middle of the picture, and when to return to where it started.
//!
//! Time and the motor position are inputs, so both are deterministic.
use std::time::Duration;

use crate::motion::MotionMap;
use crate::ptz::PtzPosition;

/// A box in frame coordinates: 0.0..=1.0 from the left / top edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn area(&self) -> f32 {
        self.w * self.h
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HighlightConfig {
    /// A cell moved if its value is at least this (block SAD, 0..=255).
    pub min_value: u8,
    /// Maps combined (OR) per result: steadies boxes between analysed frames.
    pub window: usize,
    /// Moved cells closer than this many cells belong to one box.
    pub join: usize,
    /// Boxes with fewer moved cells are noise.
    pub min_cells: usize,
    /// Above this moved fraction of the frame the whole picture changed
    /// (lights, IR switch, the camera itself moving): no boxes.
    pub max_coverage: f32,
    pub max_boxes: usize,
}

impl Default for HighlightConfig {
    fn default() -> Self {
        Self {
            min_value: 32,
            window: 3,
            join: 2,
            min_cells: 4,
            max_coverage: 0.5,
            max_boxes: 2,
        }
    }
}

/// Block maps in, boxes out. Reuses scratch buffers across updates to avoid
/// per-frame heap allocations on the media loop.
#[derive(Debug, Clone)]
pub struct Highlighter {
    cfg: HighlightConfig,
    /// Fixed-window ring of recent masks (flat: `window * cols * rows`), plus
    /// how many valid slots are filled and the next slot index to overwrite.
    recent: Vec<u8>,
    filled: usize,
    cursor: usize,
    cols: usize,
    rows: usize,
    // Reusable flood-fill scratch buffers.
    any: Vec<u8>,
    label: Vec<u16>,
    groups: Vec<(u16, u16, u16, u16, u32)>,
    stack: Vec<usize>,
}

impl Highlighter {
    pub fn new(cfg: HighlightConfig) -> Self {
        Self {
            cfg,
            recent: Vec::new(),
            filled: 0,
            cursor: 0,
            cols: 0,
            rows: 0,
            any: Vec::new(),
            label: Vec::new(),
            groups: Vec::new(),
            stack: Vec::new(),
        }
    }

    /// Forget earlier maps (after the camera moved, they describe another view).
    pub fn reset(&mut self) {
        self.filled = 0;
        self.cursor = 0;
    }

    /// Add one analysed map; returns the boxes around what moved recently,
    /// largest first.
    pub fn update(&mut self, map: &MotionMap) -> Vec<Rect> {
        let (cols, rows) = (map.cols as usize, map.rows as usize);
        let n = cols * rows;
        if cols == 0 || rows == 0 || map.cells.len() < n {
            return Vec::new();
        }
        let win = self.cfg.window.max(1);
        if (cols, rows) != (self.cols, self.rows) {
            self.filled = 0;
            self.cursor = 0;
            (self.cols, self.rows) = (cols, rows);
            self.recent.resize(win * n, 0);
            self.any.resize(n, 0);
            self.label.resize(n, u16::MAX);
        }
        let slot_off = self.cursor * n;
        let slot = &mut self.recent[slot_off..slot_off + n];
        let min_v = self.cfg.min_value;
        let mut moved = 0usize;
        for (dst, &v) in slot.iter_mut().zip(&map.cells[..n]) {
            let m = u8::from(v >= min_v);
            *dst = m;
            moved += m as usize;
        }
        if moved as f32 > self.cfg.max_coverage * n as f32 {
            // The whole picture changed: what came before is no reference either.
            self.filled = 0;
            self.cursor = 0;
            return Vec::new();
        }
        self.cursor = (self.cursor + 1) % win;
        if self.filled < win {
            self.filled += 1;
        }
        // OR all filled slots into `self.any`.
        let first = &self.recent[..n];
        self.any.copy_from_slice(first);
        for s in 1..self.filled {
            let src = &self.recent[s * n..(s + 1) * n];
            for (a, &b) in self.any.iter_mut().zip(src) {
                *a |= b;
            }
        }
        boxes_into(&self.any, cols, rows, &self.cfg, &mut self.label, &mut self.groups, &mut self.stack)
    }
}

/// Group moved cells that lie within `join` cells of each other; one box per
/// group of at least `min_cells`.
fn boxes_into(
    mask: &[u8],
    cols: usize,
    rows: usize,
    cfg: &HighlightConfig,
    label: &mut [u16],
    groups: &mut Vec<(u16, u16, u16, u16, u32)>,
    stack: &mut Vec<usize>,
) -> Vec<Rect> {
    label.fill(u16::MAX);
    groups.clear();
    stack.clear();
    let j = cfg.join as isize;
    for start in 0..cols * rows {
        if mask[start] == 0 || label[start] != u16::MAX {
            continue;
        }
        let g = groups.len();
        if g >= u16::MAX as usize {
            break;
        }
        let g_id = g as u16;
        let (sx, sy) = ((start % cols) as u16, (start / cols) as u16);
        groups.push((sx, sy, sx, sy, 0));
        label[start] = g_id;
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % cols, i / cols);
            let b = &mut groups[g];
            b.0 = b.0.min(x as u16);
            b.1 = b.1.min(y as u16);
            b.2 = b.2.max(x as u16);
            b.3 = b.3.max(y as u16);
            b.4 += 1;
            let y_lo = (y as isize - j).max(0) as usize;
            let y_hi = (y as isize + j).min(rows as isize - 1) as usize;
            let x_lo = (x as isize - j).max(0) as usize;
            let x_hi = (x as isize + j).min(cols as isize - 1) as usize;
            for ny in y_lo..=y_hi {
                let row_off = ny * cols;
                for nx in x_lo..=x_hi {
                    let n = row_off + nx;
                    if mask[n] != 0 && label[n] == u16::MAX {
                        label[n] = g_id;
                        stack.push(n);
                    }
                }
            }
        }
    }
    let (fc, fr) = (cols as f32, rows as f32);
    let mut out: Vec<Rect> = groups
        .iter()
        .filter(|g| g.4 as usize >= cfg.min_cells)
        .map(|&(x0, y0, x1, y1, _)| Rect {
            x: x0 as f32 / fc,
            y: y0 as f32 / fr,
            w: (x1 - x0 + 1) as f32 / fc,
            h: (y1 - y0 + 1) as f32 / fr,
        })
        .collect();
    out.sort_by(|a, b| b.area().total_cmp(&a.area()));
    out.truncate(cfg.max_boxes);
    out
}

#[derive(Debug, Clone, Copy)]
pub struct TrackerConfig {
    /// Motor steps that move the picture by one frame width / height
    /// (measured on a Pan v3 with `ptzcal`: ~1100 and ~736).
    pub pan_steps_per_frame: f32,
    pub tilt_steps_per_frame: f32,
    /// No move while the target's centre is within this fraction of the
    /// frame from the middle (per axis).
    pub deadband: f32,
    /// Fraction of the offset corrected per move (< 1: no overshoot; the
    /// lens is wider at the edges than the centre calibration says).
    pub gain: f32,
    /// After the motor stops, ignore motion this long (the detectors compare
    /// with frames from before the move).
    pub settle: Duration,
    /// A target larger than this fraction of the frame isn't followed.
    pub max_target_area: f32,
    /// Nor one smaller than this (leaves, a pet's tail, noise).
    pub min_target_area: f32,
    /// The target must stay off-centre this long before the camera moves
    /// (a passing flicker doesn't turn it).
    pub confirm: Duration,
    /// After a viewer moves the camera, don't track for this long.
    pub manual_hold: Duration,
    /// Go back to where tracking started this long after motion ends
    /// (`None`: stay).
    pub return_after: Option<Duration>,
}

impl Default for TrackerConfig {
    fn default() -> Self {
        Self {
            pan_steps_per_frame: 1100.0,
            tilt_steps_per_frame: 736.0,
            deadband: 0.2,
            gain: 0.8,
            settle: Duration::from_millis(500),
            max_target_area: 0.45,
            min_target_area: 0.01,
            confirm: Duration::from_millis(700),
            manual_hold: Duration::from_secs(15),
            return_after: Some(Duration::from_secs(20)),
        }
    }
}

/// What the tracker wants the motors to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackMove {
    /// Absolute target, already clamped to travel.
    To { pan: i32, tilt: i32 },
}

#[derive(Debug, Clone)]
pub struct Tracker {
    cfg: TrackerConfig,
    enabled: bool,
    /// Last time the motor was seen moving (or a move was issued).
    last_moving: Option<Duration>,
    manual_until: Option<Duration>,
    /// Where the camera was before tracking first moved it.
    home: Option<(i32, i32)>,
    /// Last time there was something to follow.
    last_target: Option<Duration>,
    /// Since when a target has been off-centre without a break.
    off_since: Option<Duration>,
}

impl Tracker {
    pub fn new(cfg: TrackerConfig, enabled: bool) -> Self {
        Self { cfg, enabled, last_moving: None, manual_until: None, home: None, last_target: None, off_since: None }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Turning tracking off leaves the camera where it is.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.home = None;
        }
    }

    /// A viewer moved the camera: hold off, and don't return afterwards (the
    /// viewer chose this view).
    pub fn manual(&mut self, now: Duration) {
        self.manual_until = Some(now + self.cfg.manual_hold);
        self.last_moving = Some(now);
        self.home = None;
    }

    /// Whether motion analysis should be ignored now: the motor is moving or
    /// has just stopped. Call every analysis pass with the motor's state.
    pub fn suppressed(&mut self, now: Duration, motor_moving: bool) -> bool {
        if motor_moving {
            self.last_moving = Some(now);
        }
        self.last_moving.is_some_and(|t| now.saturating_sub(t) < self.cfg.settle)
    }

    /// One decision. `target` is the box to follow (largest moving thing),
    /// `active` whether a motion event is open. Call after [`Self::suppressed`].
    pub fn update(&mut self, now: Duration, pos: &PtzPosition, target: Option<Rect>, active: bool) -> Option<TrackMove> {
        if !self.enabled || pos.moving || self.suppressed(now, false) {
            self.off_since = None;
            return None;
        }
        if self.manual_until.is_some_and(|t| now < t) {
            self.off_since = None;
            return None;
        }
        let target = target.filter(|t| active && t.area() <= self.cfg.max_target_area && t.area() >= self.cfg.min_target_area);
        if let Some(t) = target {
            self.last_target = Some(now);
            let (cx, cy) = t.center();
            let (ex, ey) = (cx - 0.5, cy - 0.5);
            let db = self.cfg.deadband;
            if ex.abs() <= db && ey.abs() <= db {
                self.off_since = None;
                return None;
            }
            let since = *self.off_since.get_or_insert(now);
            if now.saturating_sub(since) < self.cfg.confirm {
                return None;
            }
            // Only the axes that are off; +pan looks right, +tilt looks up
            // (the picture's y grows downwards).
            let dp = if ex.abs() > db { (ex * self.cfg.pan_steps_per_frame * self.cfg.gain).round() as i32 } else { 0 };
            let dt = if ey.abs() > db { (-ey * self.cfg.tilt_steps_per_frame * self.cfg.gain).round() as i32 } else { 0 };
            let to = clamp(pos, pos.pan + dp, pos.tilt + dt);
            if to == (pos.pan, pos.tilt) {
                return None; // at the end of travel
            }
            self.home.get_or_insert((pos.pan, pos.tilt));
            self.last_moving = Some(now);
            self.off_since = None;
            return Some(TrackMove::To { pan: to.0, tilt: to.1 });
        }
        self.off_since = None;
        // Nothing to follow: go home once motion has been over long enough.
        if let (Some(home), Some(after), false) = (self.home, self.cfg.return_after, active) {
            if self.last_target.is_none_or(|t| now.saturating_sub(t) >= after) {
                self.home = None;
                self.last_moving = Some(now);
                if home != (pos.pan, pos.tilt) {
                    return Some(TrackMove::To { pan: home.0, tilt: home.1 });
                }
            }
        }
        None
    }
}

fn clamp(pos: &PtzPosition, pan: i32, tilt: i32) -> (i32, i32) {
    (pan.clamp(0, pos.pan_max as i32), tilt.clamp(0, pos.tilt_max as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    /// An 80x45 map with the given cell rectangles moved.
    fn map(moved: &[(usize, usize, usize, usize)]) -> MotionMap {
        let (cols, rows) = (80usize, 45usize);
        let mut cells = vec![0u8; cols * rows];
        for &(x0, y0, x1, y1) in moved {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    cells[y * cols + x] = 200;
                }
            }
        }
        MotionMap { cols: cols as u16, rows: rows as u16, cells }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn one_box_around_a_blob() {
        let mut h = Highlighter::new(HighlightConfig::default());
        let b = h.update(&map(&[(10, 5, 19, 14)]));
        assert_eq!(b.len(), 1);
        assert!(near(b[0].x, 10.0 / 80.0) && near(b[0].y, 5.0 / 45.0));
        assert!(near(b[0].w, 10.0 / 80.0) && near(b[0].h, 10.0 / 45.0));
    }

    #[test]
    fn nearby_fragments_join_far_ones_dont() {
        let mut h = Highlighter::new(HighlightConfig::default());
        // Two fragments one cell apart (a person's head and body), and one far away.
        let b = h.update(&map(&[(10, 5, 13, 8), (10, 10, 13, 20), (60, 30, 64, 34)]));
        assert_eq!(b.len(), 2);
        assert!(near(b[0].y, 5.0 / 45.0) && near(b[0].h, 16.0 / 45.0), "{b:?}");
        assert!(near(b[1].x, 60.0 / 80.0));
    }

    #[test]
    fn speckles_and_weak_cells_are_noise() {
        let mut h = Highlighter::new(HighlightConfig::default());
        let mut m = map(&[(5, 5, 5, 6), (40, 20, 40, 20)]); // 3 cells in all
        m.cells[30 * 80 + 30] = 31; // just under the threshold
        assert!(h.update(&m).is_empty());
    }

    #[test]
    fn whole_frame_change_gives_no_boxes_and_clears_history() {
        let mut h = Highlighter::new(HighlightConfig::default());
        assert_eq!(h.update(&map(&[(10, 5, 19, 14)])).len(), 1);
        assert!(h.update(&map(&[(0, 0, 79, 44)])).is_empty());
        // The earlier blob is gone with the history.
        assert!(h.update(&map(&[])).is_empty());
    }

    #[test]
    fn boxes_hold_over_the_window_then_drop() {
        let mut h = Highlighter::new(HighlightConfig { window: 2, ..Default::default() });
        assert_eq!(h.update(&map(&[(10, 5, 19, 14)])).len(), 1);
        assert_eq!(h.update(&map(&[])).len(), 1);
        assert!(h.update(&map(&[])).is_empty());
    }

    /// Defaults, but moving on the first look (the confirm delay has its own tests).
    fn cfg() -> TrackerConfig {
        TrackerConfig { confirm: Duration::ZERO, ..TrackerConfig::default() }
    }

    fn pos(pan: i32, tilt: i32) -> PtzPosition {
        PtzPosition { pan, tilt, pan_max: 3150, tilt_max: 1580, moving: false }
    }

    fn rect_at(cx: f32, cy: f32) -> Rect {
        Rect { x: cx - 0.05, y: cy - 0.1, w: 0.1, h: 0.2 }
    }

    #[test]
    fn centred_target_needs_no_move() {
        let mut t = Tracker::new(cfg(), true);
        assert_eq!(t.update(ms(0), &pos(1500, 700), Some(rect_at(0.55, 0.45)), true), None);
    }

    #[test]
    fn follows_right_and_up() {
        let mut t = Tracker::new(cfg(), true);
        // Right of centre by 0.3 frame, above by 0.25: pan right, tilt up.
        let m = t.update(ms(0), &pos(1500, 700), Some(rect_at(0.8, 0.25)), true);
        let c = cfg();
        let want_pan = 1500 + (0.3 * c.pan_steps_per_frame * c.gain).round() as i32;
        let want_tilt = 700 + (0.25 * c.tilt_steps_per_frame * c.gain).round() as i32;
        assert_eq!(m, Some(TrackMove::To { pan: want_pan, tilt: want_tilt }));
    }

    #[test]
    fn only_the_axis_outside_the_deadband_moves() {
        let mut t = Tracker::new(cfg(), true);
        let Some(TrackMove::To { pan, tilt }) = t.update(ms(0), &pos(1500, 700), Some(rect_at(0.2, 0.55)), true) else {
            panic!("expected a move")
        };
        assert!(pan < 1500);
        assert_eq!(tilt, 700);
    }

    #[test]
    fn waits_for_the_motor_to_settle() {
        let cfg = cfg();
        let mut t = Tracker::new(cfg, true);
        let target = Some(rect_at(0.9, 0.5));
        assert!(t.update(ms(0), &pos(1500, 700), target, true).is_some());
        // Still moving, then just stopped: nothing.
        assert!(t.suppressed(ms(100), true));
        assert_eq!(t.update(ms(100), &PtzPosition { moving: true, ..pos(1700, 700) }, target, true), None);
        assert!(t.suppressed(ms(300), false));
        assert_eq!(t.update(ms(300), &pos(1800, 700), target, true), None);
        // Settled.
        assert!(!t.suppressed(ms(100 + cfg.settle.as_millis() as u64), false));
        assert!(t.update(ms(100 + cfg.settle.as_millis() as u64), &pos(1800, 700), target, true).is_some());
    }

    #[test]
    fn clamps_to_travel_and_stops_at_the_end() {
        let mut t = Tracker::new(cfg(), true);
        assert_eq!(t.update(ms(0), &pos(3100, 700), Some(rect_at(0.95, 0.5)), true), Some(TrackMove::To { pan: 3150, tilt: 700 }));
        let later = ms(10_000);
        assert_eq!(t.update(later, &pos(3150, 700), Some(rect_at(0.95, 0.5)), true), None);
    }

    #[test]
    fn ignores_huge_targets_and_inactive_motion() {
        let mut t = Tracker::new(cfg(), true);
        let huge = Rect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 };
        assert_eq!(t.update(ms(0), &pos(1500, 700), Some(huge), true), None);
        assert_eq!(t.update(ms(0), &pos(1500, 700), Some(rect_at(0.9, 0.5)), false), None);
    }

    #[test]
    fn disabled_does_nothing() {
        let mut t = Tracker::new(cfg(), false);
        assert_eq!(t.update(ms(0), &pos(1500, 700), Some(rect_at(0.9, 0.5)), true), None);
    }

    #[test]
    fn returns_home_after_motion_ends() {
        let cfg = cfg();
        let after = cfg.return_after.unwrap().as_millis() as u64;
        let mut t = Tracker::new(cfg, true);
        assert!(t.update(ms(0), &pos(1500, 700), Some(rect_at(0.9, 0.5)), true).is_some());
        // Motion over, but not long enough yet.
        assert_eq!(t.update(ms(5_000), &pos(1852, 700), None, false), None);
        assert_eq!(t.update(ms(after), &pos(1852, 700), None, false), Some(TrackMove::To { pan: 1500, tilt: 700 }));
        // Only once.
        assert_eq!(t.update(ms(after + 5_000), &pos(1500, 700), None, false), None);
    }

    #[test]
    fn a_manual_move_holds_tracking_and_cancels_the_return() {
        let cfg = cfg();
        let mut t = Tracker::new(cfg, true);
        assert!(t.update(ms(0), &pos(1500, 700), Some(rect_at(0.9, 0.5)), true).is_some());
        t.manual(ms(1_000));
        let target = Some(rect_at(0.9, 0.5));
        assert_eq!(t.update(ms(2_000), &pos(1000, 700), target, true), None);
        let after_hold = ms(1_000) + cfg.manual_hold;
        assert!(t.update(after_hold, &pos(1000, 700), target, true).is_some());
        // That started a new tracking run from 1000, so home is 1000 now.
        let back = after_hold + cfg.return_after.unwrap();
        assert_eq!(t.update(back, &pos(1352, 700), None, false), Some(TrackMove::To { pan: 1000, tilt: 700 }));
    }

    #[test]
    fn turning_off_forgets_home() {
        let cfg = cfg();
        let mut t = Tracker::new(cfg, true);
        assert!(t.update(ms(0), &pos(1500, 700), Some(rect_at(0.9, 0.5)), true).is_some());
        t.set_enabled(false);
        t.set_enabled(true);
        assert_eq!(t.update(ms(60_000), &pos(1852, 700), None, false), None);
    }

    #[test]
    fn moves_only_after_the_target_stays_off_centre() {
        let c = TrackerConfig::default();
        let confirm = c.confirm.as_millis() as u64;
        let mut t = Tracker::new(c, true);
        let target = Some(rect_at(0.9, 0.5));
        assert_eq!(t.update(ms(0), &pos(1500, 700), target, true), None);
        assert_eq!(t.update(ms(confirm / 2), &pos(1500, 700), target, true), None);
        assert!(t.update(ms(confirm), &pos(1500, 700), target, true).is_some());
    }

    #[test]
    fn a_break_restarts_the_confirm_delay() {
        let c = TrackerConfig::default();
        let confirm = c.confirm.as_millis() as u64;
        let mut t = Tracker::new(c, true);
        let target = Some(rect_at(0.9, 0.5));
        assert_eq!(t.update(ms(0), &pos(1500, 700), target, true), None);
        assert_eq!(t.update(ms(100), &pos(1500, 700), None, true), None); // gone for a moment
        assert_eq!(t.update(ms(confirm), &pos(1500, 700), target, true), None);
        assert!(t.update(ms(100 + 2 * confirm), &pos(1500, 700), target, true).is_some());
    }

    #[test]
    fn tiny_targets_are_ignored() {
        let mut t = Tracker::new(cfg(), true);
        let tiny = Rect { x: 0.9, y: 0.5, w: 0.05, h: 0.1 }; // 0.5% of the frame
        assert_eq!(t.update(ms(0), &pos(1500, 700), Some(tiny), true), None);
    }
}
