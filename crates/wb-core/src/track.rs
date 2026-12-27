//! Where motion is, and following it: pure, host-tested logic.
//!
//! * [`Highlighter`] turns the block detector's maps ([`MotionMap`]) into a
//!   few boxes around what moved, for drawing over the video and feeding the
//!   tracker.
//! * [`Tracker`] fuses semantic object detections (YOLO11n `Person`/`Pet`/
//!   `Vehicle`) with fast 5 Hz single-frame block motion to pan/tilt smoothly
//!   onto moving subjects (with velocity lead, asymmetric pan/tilt deadbands,
//!   and forward-propagation across inference latency), and returns home once
//!   motion ends.
//!
//! Time and the motor position are inputs, so both are deterministic.
use std::collections::VecDeque;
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

    /// Preferred aim point inside this box: upper torso/head for a person
    /// (avoids aiming at knees or cutting off heads), geometric centre otherwise.
    pub fn aim(&self, kind: TrackKind) -> (f32, f32) {
        match kind {
            TrackKind::Person => (self.x + self.w * 0.5, self.y + self.h * 0.35),
            TrackKind::Pet | TrackKind::Vehicle | TrackKind::Motion => self.center(),
        }
    }

    /// Whether this box overlaps `other` when expanded by `pad` on each side.
    pub fn intersects_padded(&self, other: &Rect, pad: f32) -> bool {
        let ax0 = self.x - pad;
        let ay0 = self.y - pad;
        let ax1 = self.x + self.w + pad;
        let ay1 = self.y + self.h + pad;
        let bx0 = other.x;
        let by0 = other.y;
        let bx1 = other.x + other.w;
        let by1 = other.y + other.h;
        ax0 <= bx1 && ax1 >= bx0 && ay0 <= by1 && ay1 >= by0
    }
}

/// What kind of target the tracker is following.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Person,
    Pet,
    Vehicle,
    Motion,
}

impl TrackKind {
    fn priority(self) -> u8 {
        match self {
            TrackKind::Person => 3,
            TrackKind::Pet => 2,
            TrackKind::Vehicle => 1,
            TrackKind::Motion => 0,
        }
    }
}

/// One semantic object detection (e.g. from YOLO11n) in frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackDet {
    pub rect: Rect,
    pub kind: TrackKind,
    pub score: f32,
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
    /// (measured on reference T31 hardware with `ptzcal`: ~1100 and ~736).
    pub pan_steps_per_frame: f32,
    pub tilt_steps_per_frame: f32,
    /// Horizontal deadband before tracking starts moving, and tighter deadband
    /// once already following a target.
    pub pan_deadband: f32,
    pub pan_deadband_locked: f32,
    /// Vertical deadband (wider than pan so walking legs and floor shadows
    /// don't cause vertical bobbing).
    pub tilt_deadband: f32,
    pub tilt_deadband_locked: f32,
    /// Fraction of horizontal / vertical offset corrected per move.
    pub pan_gain: f32,
    pub tilt_gain: f32,
    /// Velocity lead time (seconds) applied to moving targets, clamped.
    pub lead_secs: f32,
    pub max_lead_x: f32,
    pub max_lead_y: f32,
    /// Minimum move in steps per axis (suppresses tiny motor twitches).
    pub min_step: i32,
    /// Maximum single-move displacement as a fraction of one frame width/height.
    pub max_step_frac: f32,
    /// After the motor stops, ignore block-diff motion this long (IVS compares
    /// against earlier frames).
    pub settle: Duration,
    /// After the motor stops, ignore slow IVS zone-motion events this long
    /// (zone detector skips frames and needs ~2-3 samples to clear pre-move
    /// reference frames so panning never opens false 1000‰ motion events).
    pub zone_settle: Duration,
    /// After the motor stops, hold off single-frame YOLO snaps this long
    /// (just enough for mechanical vibration and rolling-shutter blur to clear).
    pub detect_settle: Duration,
    /// Raw motion blob area bounds (fraction of the frame).
    pub max_target_area: f32,
    pub min_target_area: f32,
    /// Semantic (YOLO) object area bounds (allows close-up people).
    pub max_object_area: f32,
    pub min_object_area: f32,
    /// Motion-only mode: initial time a target must stay off-centre before the
    /// first move; tolerates brief gaps up to `confirm_grace`.
    pub confirm: Duration,
    pub confirm_grace: Duration,
    /// How long a target lock survives without any update.
    pub lock_ttl: Duration,
    /// How long a YOLO lock can be bridged by fast block motion before needing
    /// another YOLO confirmation.
    pub yolo_bridge_ttl: Duration,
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
            pan_deadband: 0.14,
            pan_deadband_locked: 0.11,
            tilt_deadband: 0.24,
            tilt_deadband_locked: 0.20,
            pan_gain: 0.88,
            tilt_gain: 0.65,
            lead_secs: 0.30,
            max_lead_x: 0.18,
            max_lead_y: 0.08,
            min_step: 35,
            max_step_frac: 0.55,
            settle: Duration::from_millis(380),
            zone_settle: Duration::from_millis(1200),
            detect_settle: Duration::from_millis(120),
            max_target_area: 0.45,
            min_target_area: 0.01,
            max_object_area: 0.78,
            min_object_area: 0.005,
            confirm: Duration::from_millis(250),
            confirm_grace: Duration::from_millis(450),
            lock_ttl: Duration::from_millis(3500),
            yolo_bridge_ttl: Duration::from_millis(3500),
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

/// Active target being followed in the current camera view (or projected across
/// a pan/tilt move for re-acquisition).
#[derive(Debug, Clone, Copy)]
struct TargetLock {
    kind: TrackKind,
    /// Current aim point in normalised frame coordinates (0..=1).
    ax: f32,
    ay: f32,
    /// Last known bounding box (used for vertical anchoring and overlap checks).
    rect: Rect,
    /// Smoothed velocity in frame fraction per second (same camera pose).
    vx: f32,
    vy: f32,
    /// Last time this lock's position was updated.
    updated_at: Duration,
    /// Last time YOLO confirmed this lock (`Some` = semantic lock).
    yolo_at: Option<Duration>,
    /// True once initial confirmation has passed (immediately true for YOLO).
    confirmed: bool,
    /// True right after a camera move until the first real observation in the
    /// new pose arrives (prevents calibration error from inventing velocity).
    post_move: bool,
}

/// Max recent single-frame motion snapshots retained for YOLO motion
/// correlation and forward-propagation across inference latency.
const MOTION_HISTORY_MAX: usize = 16;
const MOTION_HISTORY_AGE: Duration = Duration::from_millis(2500);

#[derive(Debug, Clone)]
pub struct Tracker {
    cfg: TrackerConfig,
    enabled: bool,
    /// When true (on-camera YOLO available), only acquire semantic targets
    /// (`Person`/`Pet`/`Vehicle`) that correlate with motion, then bridge
    /// between YOLO frames with fast 5 Hz block motion.
    semantic_mode: bool,
    /// Last time the motor was seen moving (or a move was issued).
    last_moving: Option<Duration>,
    motor_moving: bool,
    manual_until: Option<Duration>,
    /// Where the camera was before tracking first moved it.
    home: Option<(i32, i32)>,
    /// Last time there was something to follow.
    last_target: Option<Duration>,
    /// Currently tracked target (for continuity, velocity lead, and YOLO/motion fusion).
    lock: Option<TargetLock>,
    /// Motion-only initial confirmation timer (tolerates brief dropouts).
    off_since: Option<Duration>,
    last_off_seen: Option<Duration>,
    /// Recent 1-frame motion blobs in the current camera pose.
    motion_history: VecDeque<(Duration, Vec<Rect>)>,
}

impl Tracker {
    pub fn new(cfg: TrackerConfig, enabled: bool) -> Self {
        Self {
            cfg,
            enabled,
            semantic_mode: false,
            last_moving: None,
            motor_moving: false,
            manual_until: None,
            home: None,
            last_target: None,
            lock: None,
            off_since: None,
            last_off_seen: None,
            motion_history: VecDeque::with_capacity(MOTION_HISTORY_MAX),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Enable semantic (YOLO + motion bridge) mode when an on-camera object
    /// detector is loaded.
    pub fn set_semantic_mode(&mut self, on: bool) {
        self.semantic_mode = on;
    }

    /// Turning tracking off leaves the camera where it is and clears state.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.home = None;
            self.lock = None;
            self.off_since = None;
            self.last_off_seen = None;
            self.motion_history.clear();
        }
    }

    /// Where the camera was before tracking moved it (if currently displaced).
    pub fn home(&self) -> Option<(i32, i32)> {
        self.home
    }

    /// Forget the tracking home (e.g. when privacy mode takes over the lens).
    pub fn clear_home(&mut self) {
        self.home = None;
        self.lock = None;
        self.off_since = None;
        self.last_off_seen = None;
        self.motion_history.clear();
    }

    /// Whether the tracker is currently locked onto a subject.
    pub fn is_locked(&self) -> bool {
        self.lock.is_some()
    }

    /// A viewer moved the camera: hold off, and don't return afterwards (the
    /// viewer chose this view).
    pub fn manual(&mut self, now: Duration) {
        self.manual_until = Some(now + self.cfg.manual_hold);
        self.last_moving = Some(now);
        self.motor_moving = true;
        self.home = None;
        self.lock = None;
        self.off_since = None;
        self.last_off_seen = None;
        self.motion_history.clear();
    }

    /// Whether block-diff motion analysis should be ignored now: the motor is
    /// moving or has just stopped. Call every analysis pass with motor state.
    pub fn suppressed(&mut self, now: Duration, motor_moving: bool) -> bool {
        self.motor_moving = motor_moving;
        if motor_moving {
            self.last_moving = Some(now);
            self.motion_history.clear();
        }
        motor_moving || self.last_moving.is_some_and(|t| now.saturating_sub(t) < self.cfg.settle)
    }

    /// Whether slow IVS zone-motion events should be ignored now: the motor is
    /// moving or stopped recently enough that the zone detector's skipped-frame
    /// buffer still compares against pre-move frames.
    pub fn zone_suppressed(&self, now: Duration) -> bool {
        self.motor_moving || self.last_moving.is_some_and(|t| now.saturating_sub(t) < self.cfg.zone_settle)
    }

    /// Whether single-frame object detection snapshots should be held off
    /// (motor is moving or vibrating right after stopping). Much shorter than
    /// `settle` because YOLO needs no inter-frame background reference.
    pub fn detect_suppressed(&self, now: Duration) -> bool {
        self.motor_moving || self.last_moving.is_some_and(|t| now.saturating_sub(t) < self.cfg.detect_settle)
    }

    /// Fast-path update from 5 Hz single-frame motion blobs.
    ///
    /// Pass `blobs = Some(&[...])` when a fresh analysed block map arrived on
    /// this tick (`Some(&[])` if the map was quiet), or `None` on ticks with no
    /// new block map (still drives return-home and lock expiry).
    pub fn update_motion(
        &mut self,
        now: Duration,
        pos: &PtzPosition,
        blobs: Option<&[Rect]>,
        active: bool,
    ) -> Option<TrackMove> {
        if !self.enabled {
            return None;
        }
        if pos.moving || self.suppressed(now, false) {
            self.off_since = None;
            self.last_off_seen = None;
            return None;
        }
        if self.manual_until.is_some_and(|t| now < t) {
            self.off_since = None;
            self.last_off_seen = None;
            return None;
        }

        self.expire_lock(now);

        if let Some(raw_blobs) = blobs {
            let valid: Vec<Rect> = raw_blobs
                .iter()
                .copied()
                .filter(|b| b.area() >= self.cfg.min_target_area && b.area() <= self.cfg.max_target_area)
                .collect();
            self.push_motion_history(now, &valid);

            if self.semantic_mode {
                // Bridge an active YOLO lock using the matching fast 5 Hz blob.
                if let Some(lock) = self.lock {
                    if lock.yolo_at.is_some() {
                        if let Some(blob) = match_blob_for_lock(&lock, &valid, now) {
                            self.advance_lock_from_blob(now, blob);
                            self.last_target = Some(now);
                            if let Some(mv) = self.plan_move(now, pos) {
                                return Some(mv);
                            }
                        }
                    }
                }
            } else if active {
                // Motion-only fallback when no YOLO detector is available.
                let chosen = match self.lock {
                    Some(lock) => match_blob_for_lock(&lock, &valid, now).or_else(|| valid.first().copied()),
                    None => valid.first().copied(),
                };
                if let Some(blob) = chosen {
                    self.last_target = Some(now);
                    let (cx, cy) = blob.center();
                    let is_same = self.lock.is_some_and(|l| {
                        let dt = now.saturating_sub(l.updated_at).as_secs_f32();
                        dist(l.ax + l.vx * dt, l.ay + l.vy * dt, cx, cy) <= (0.18 + 0.75 * dt).min(0.42)
                    });
                    if is_same {
                        self.advance_lock_from_blob(now, blob);
                    } else {
                        self.lock = Some(TargetLock {
                            kind: TrackKind::Motion,
                            ax: cx,
                            ay: cy,
                            rect: blob,
                            vx: 0.0,
                            vy: 0.0,
                            updated_at: now,
                            yolo_at: None,
                            confirmed: self.cfg.confirm.is_zero(),
                            post_move: false,
                        });
                    }
                    if let Some(lock) = self.lock {
                        if lock.confirmed {
                            if let Some(mv) = self.plan_move(now, pos) {
                                return Some(mv);
                            }
                        } else if self.is_outside_deadband(&lock) {
                            if self.last_off_seen.is_some_and(|t| now.saturating_sub(t) > self.cfg.confirm_grace) {
                                self.off_since = None;
                            }
                            let since = *self.off_since.get_or_insert(now);
                            self.last_off_seen = Some(now);
                            if now.saturating_sub(since) >= self.cfg.confirm {
                                if let Some(l) = self.lock.as_mut() {
                                    l.confirmed = true;
                                }
                                if let Some(mv) = self.plan_move(now, pos) {
                                    return Some(mv);
                                }
                            }
                        } else {
                            self.off_since = None;
                            self.last_off_seen = None;
                        }
                    }
                } else if self.last_off_seen.is_some_and(|t| now.saturating_sub(t) > self.cfg.confirm_grace) {
                    self.off_since = None;
                    self.last_off_seen = None;
                }
            } else {
                self.lock = None;
                self.off_since = None;
                self.last_off_seen = None;
            }
        }

        self.maybe_return_home(now, pos, active)
    }

    /// Semantic update from a finished YOLO11n inference whose NV12 frame was
    /// captured at `snapped_at` in the *same* camera pose (caller must drop
    /// results whose camera `move_epoch` no longer matches).
    ///
    /// Acquires or re-anchors a semantic lock, forward-propagates it from
    /// `snapped_at` to `now` using recent 5 Hz motion blobs, and immediately
    /// moves if off-centre (no `confirm` or block-diff `settle` delay).
    pub fn update_detections(
        &mut self,
        now: Duration,
        snapped_at: Duration,
        pos: &PtzPosition,
        dets: &[TrackDet],
        active: bool,
    ) -> Option<TrackMove> {
        if !self.enabled || pos.moving || self.manual_until.is_some_and(|t| now < t) {
            return None;
        }
        self.expire_lock(now);

        let valid: Vec<TrackDet> = dets
            .iter()
            .copied()
            .filter(|d| {
                let a = d.rect.area();
                a >= self.cfg.min_object_area && a <= self.cfg.max_object_area
            })
            .collect();
        if valid.is_empty() {
            return None;
        }

        let chosen = self.pick_detection(&valid, snapped_at, now, active)?;
        let (mut ax, mut ay) = chosen.rect.aim(chosen.kind);
        let (mut vx, mut vy) = (0.0f32, 0.0f32);

        // If we already held a real observation in this same pose before
        // `snapped_at`, seed velocity from the change between them.
        if let Some(prev) = self.lock {
            if !prev.post_move && prev.updated_at < snapped_at {
                let dt = snapped_at.saturating_sub(prev.updated_at).as_secs_f32();
                if (0.15..=2.0).contains(&dt) && dist(prev.ax, prev.ay, ax, ay) <= 0.45 {
                    vx = ((ax - prev.ax) / dt).clamp(-1.5, 1.5);
                    vy = ((ay - prev.ay) / dt).clamp(-1.5, 1.5);
                }
            }
        }

        // Forward-propagate from `snapped_at` to `now` along recent 1-frame
        // motion blobs so we aim where a walking subject IS now (~700 ms later),
        // not where they were when the NV12 frame was captured.
        let mut cur_t = snapped_at;
        let mut cur_rect = chosen.rect;
        for (mt, mblobs) in &self.motion_history {
            if *mt <= cur_t {
                continue;
            }
            let dt = mt.saturating_sub(cur_t).as_secs_f32();
            if dt <= 0.02 || dt > 1.0 {
                continue;
            }
            let pred_x = (ax + vx * dt).clamp(0.0, 1.0);
            let pred_y = (ay + vy * dt).clamp(0.0, 1.0);
            let max_d = (0.14 + 0.75 * dt).min(0.40);
            if let Some(blob) = closest_blob(mblobs, pred_x, pred_y, &cur_rect, max_d) {
                let (bx, by) = blob.center();
                let inst_vx = ((bx - ax) / dt).clamp(-1.8, 1.8);
                vx = if cur_t == snapped_at && vx == 0.0 {
                    inst_vx
                } else {
                    0.5 * vx + 0.5 * inst_vx
                };
                ax = bx;
                // Keep Person vertical aim anchored to YOLO's upper torso unless
                // the motion blob leaves their vertical span completely.
                if chosen.kind != TrackKind::Person
                    || by < cur_rect.y
                    || by > cur_rect.y + cur_rect.h
                {
                    let new_ay = if chosen.kind == TrackKind::Person {
                        ay + 0.25 * (by - ay)
                    } else {
                        by
                    };
                    let inst_vy = ((new_ay - ay) / dt).clamp(-1.5, 1.5);
                    vy = if cur_t == snapped_at && vy == 0.0 {
                        inst_vy
                    } else {
                        0.5 * vy + 0.5 * inst_vy
                    };
                    ay = new_ay;
                }
                cur_rect.x = (ax - cur_rect.w * 0.5).clamp(0.0, 1.0 - cur_rect.w);
                cur_t = *mt;
            }
        }

        // If no motion was seen recently, the subject has likely paused: don't
        // apply stale velocity lead.
        if now.saturating_sub(cur_t) >= Duration::from_millis(350) {
            vx = 0.0;
            vy = 0.0;
        }

        self.lock = Some(TargetLock {
            kind: chosen.kind,
            ax,
            ay,
            rect: cur_rect,
            vx,
            vy,
            updated_at: now,
            yolo_at: Some(now),
            confirmed: true,
            post_move: false,
        });
        self.last_target = Some(now);
        self.off_since = None;
        self.last_off_seen = None;
        self.plan_move(now, pos)
    }

    fn expire_lock(&mut self, now: Duration) {
        let expired = self.lock.is_some_and(|l| {
            now.saturating_sub(l.updated_at) > self.cfg.lock_ttl
                || l.yolo_at.is_some_and(|yt| now.saturating_sub(yt) > self.cfg.yolo_bridge_ttl)
        });
        if expired {
            self.lock = None;
        }
    }

    fn push_motion_history(&mut self, now: Duration, blobs: &[Rect]) {
        while self
            .motion_history
            .front()
            .is_some_and(|(t, _)| now.saturating_sub(*t) > MOTION_HISTORY_AGE)
        {
            self.motion_history.pop_front();
        }
        if self.motion_history.len() >= MOTION_HISTORY_MAX {
            self.motion_history.pop_front();
        }
        if !blobs.is_empty() {
            self.motion_history.push_back((now, blobs.to_vec()));
        }
    }

    fn pick_detection(
        &self,
        valid: &[TrackDet],
        snapped_at: Duration,
        now: Duration,
        active: bool,
    ) -> Option<TrackDet> {
        // 1. If already locked, prefer matching the locked subject (works even
        //    if the person paused and is currently stationary!).
        if let Some(lock) = self.lock {
            let dt = snapped_at.saturating_sub(lock.updated_at).as_secs_f32();
            let pred_x = (lock.ax + lock.vx * dt).clamp(0.0, 1.0);
            let pred_y = (lock.ay + lock.vy * dt).clamp(0.0, 1.0);
            let mut best: Option<(TrackDet, f32)> = None;
            for &d in valid {
                let (dx, dy) = d.rect.aim(d.kind);
                let distance = dist(pred_x, pred_y, dx, dy);
                if distance > 0.38 && !d.rect.intersects_padded(&lock.rect, 0.08) {
                    continue;
                }
                // Lower cost wins: prefer close match, same kind, higher priority/score.
                let kind_bonus = if d.kind == lock.kind { -0.08 } else { 0.0 };
                let prio_bonus = -(d.kind.priority() as f32) * 0.04;
                let cost = distance + kind_bonus + prio_bonus - d.score * 0.05;
                if best.is_none_or(|(_, c)| cost < c) {
                    best = Some((d, cost));
                }
            }
            if let Some((d, _)) = best {
                return Some(d);
            }
        }

        // 2. Acquiring a new subject: require motion correlation when we have
        //    block-motion history so static posters/photos/parked objects are
        //    never targeted when something else moves.
        let has_history = !self.motion_history.is_empty();
        let mut best: Option<TrackDet> = None;
        for &d in valid {
            let correlated = if has_history {
                self.correlates_with_motion(&d.rect, snapped_at, now)
            } else {
                active
            };
            if !correlated {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => {
                    (d.kind.priority(), (d.score * 1000.0) as i32)
                        > (b.kind.priority(), (b.score * 1000.0) as i32)
                }
            };
            if better {
                best = Some(d);
            }
        }
        best
    }

    fn correlates_with_motion(&self, rect: &Rect, snapped_at: Duration, now: Duration) -> bool {
        let win_lo = snapped_at.saturating_sub(Duration::from_millis(800));
        let win_hi = now.max(snapped_at + Duration::from_millis(600));
        for (t, blobs) in &self.motion_history {
            if *t < win_lo || *t > win_hi {
                continue;
            }
            if blobs.iter().any(|b| rect.intersects_padded(b, 0.07)) {
                return true;
            }
        }
        false
    }

    fn advance_lock_from_blob(&mut self, now: Duration, blob: Rect) {
        let Some(lock) = self.lock.as_mut() else { return };
        let (bx, by) = blob.center();
        let dt = now.saturating_sub(lock.updated_at).as_secs_f32();
        if !lock.post_move && (0.06..=1.2).contains(&dt) {
            let inst_vx = ((bx - lock.ax) / dt).clamp(-1.8, 1.8);
            lock.vx = 0.5 * lock.vx + 0.5 * inst_vx;
        } else if lock.post_move {
            lock.vx = 0.0;
            lock.vy = 0.0;
        }
        lock.ax = bx;
        // For a YOLO-anchored Person, avoid letting swinging legs drag the
        // vertical aim downward; only gently adjust if motion leaves the span.
        let update_y = match lock.kind {
            TrackKind::Person => by < lock.rect.y || by > lock.rect.y + lock.rect.h,
            _ => true,
        };
        if update_y {
            let new_ay = if lock.kind == TrackKind::Person {
                lock.ay + 0.25 * (by - lock.ay)
            } else {
                by
            };
            if !lock.post_move && (0.06..=1.2).contains(&dt) {
                let inst_vy = ((new_ay - lock.ay) / dt).clamp(-1.5, 1.5);
                lock.vy = 0.5 * lock.vy + 0.5 * inst_vy;
            }
            lock.ay = new_ay;
        }
        if lock.kind == TrackKind::Motion {
            lock.rect = blob;
        } else {
            lock.rect.x = (lock.ax - lock.rect.w * 0.5).clamp(0.0, 1.0 - lock.rect.w);
        }
        lock.updated_at = now;
        lock.post_move = false;
    }

    fn is_outside_deadband(&self, lock: &TargetLock) -> bool {
        let locked_tight = lock.confirmed && self.home.is_some();
        let db_x = if locked_tight { self.cfg.pan_deadband_locked } else { self.cfg.pan_deadband };
        let db_y = if locked_tight { self.cfg.tilt_deadband_locked } else { self.cfg.tilt_deadband };
        (lock.ax - 0.5).abs() > db_x || (lock.ay - 0.5).abs() > db_y
    }

    fn plan_move(&mut self, now: Duration, pos: &PtzPosition) -> Option<TrackMove> {
        let lock = self.lock?;
        let locked_tight = lock.confirmed && self.home.is_some();
        let db_x = if locked_tight { self.cfg.pan_deadband_locked } else { self.cfg.pan_deadband };
        let db_y = if locked_tight { self.cfg.tilt_deadband_locked } else { self.cfg.tilt_deadband };

        let ex = lock.ax - 0.5;
        let ey = lock.ay - 0.5;
        if ex.abs() <= db_x && ey.abs() <= db_y {
            return None;
        }

        // Velocity lead: only lead when moving meaningfully in the same
        // direction as the offset (never push past a target heading back in).
        let lead_x = if lock.vx.abs() > 0.05 && lock.vx.signum() == ex.signum() {
            (lock.vx * self.cfg.lead_secs).clamp(-self.cfg.max_lead_x, self.cfg.max_lead_x)
        } else {
            0.0
        };
        let lead_y = if lock.vy.abs() > 0.05 && lock.vy.signum() == ey.signum() {
            (lock.vy * self.cfg.lead_secs).clamp(-self.cfg.max_lead_y, self.cfg.max_lead_y)
        } else {
            0.0
        };

        let max_dp = (self.cfg.pan_steps_per_frame * self.cfg.max_step_frac).round() as i32;
        let max_dt = (self.cfg.tilt_steps_per_frame * self.cfg.max_step_frac).round() as i32;

        // Only the axes outside their deadband; +pan looks right, +tilt looks up
        // (picture y grows downwards).
        let mut dp = if ex.abs() > db_x {
            ((ex + lead_x) * self.cfg.pan_steps_per_frame * self.cfg.pan_gain).round() as i32
        } else {
            0
        };
        let mut dt = if ey.abs() > db_y {
            (-(ey + lead_y) * self.cfg.tilt_steps_per_frame * self.cfg.tilt_gain).round() as i32
        } else {
            0
        };

        if dp.abs() < self.cfg.min_step {
            dp = 0;
        }
        if dt.abs() < self.cfg.min_step {
            dt = 0;
        }
        dp = dp.clamp(-max_dp, max_dp);
        dt = dt.clamp(-max_dt, max_dt);

        let (to_pan, to_tilt) = clamp(pos, pos.pan + dp, pos.tilt + dt);
        let actual_dp = to_pan - pos.pan;
        let actual_dt = to_tilt - pos.tilt;
        if actual_dp == 0 && actual_dt == 0 {
            return None; // at end of travel or below minimum step
        }

        // Project the target's expected position into the post-move view so
        // re-acquisition stays locked on the same subject.
        let exp_x = (lock.ax - actual_dp as f32 / self.cfg.pan_steps_per_frame).clamp(0.05, 0.95);
        let exp_y = (lock.ay + actual_dt as f32 / self.cfg.tilt_steps_per_frame).clamp(0.05, 0.95);
        let shift_x = exp_x - lock.ax;
        let shift_y = exp_y - lock.ay;
        if let Some(l) = self.lock.as_mut() {
            l.ax = exp_x;
            l.ay = exp_y;
            l.rect.x = (l.rect.x + shift_x).clamp(0.0, 1.0 - l.rect.w);
            l.rect.y = (l.rect.y + shift_y).clamp(0.0, 1.0 - l.rect.h);
            l.vx *= 0.5;
            l.vy *= 0.5;
            l.updated_at = now;
            l.post_move = true;
        }

        self.home.get_or_insert((pos.pan, pos.tilt));
        self.last_moving = Some(now);
        self.motor_moving = true;
        self.off_since = None;
        self.last_off_seen = None;
        self.motion_history.clear();
        Some(TrackMove::To { pan: to_pan, tilt: to_tilt })
    }

    fn maybe_return_home(&mut self, now: Duration, pos: &PtzPosition, active: bool) -> Option<TrackMove> {
        if let (Some(home), Some(after), false) = (self.home, self.cfg.return_after, active) {
            if self.last_target.is_none_or(|t| now.saturating_sub(t) >= after) {
                self.home = None;
                self.lock = None;
                self.off_since = None;
                self.last_off_seen = None;
                self.motion_history.clear();
                self.last_moving = Some(now);
                self.motor_moving = true;
                if home != (pos.pan, pos.tilt) {
                    return Some(TrackMove::To { pan: home.0, tilt: home.1 });
                }
            }
        }
        None
    }
}

fn match_blob_for_lock(lock: &TargetLock, blobs: &[Rect], now: Duration) -> Option<Rect> {
    let dt = now.saturating_sub(lock.updated_at).as_secs_f32();
    let pred_x = (lock.ax + lock.vx * dt).clamp(0.0, 1.0);
    let pred_y = (lock.ay + lock.vy * dt).clamp(0.0, 1.0);
    let max_d = (0.14 + 0.70 * dt).min(0.38);
    closest_blob(blobs, pred_x, pred_y, &lock.rect, max_d)
}

fn closest_blob(blobs: &[Rect], px: f32, py: f32, ref_rect: &Rect, max_dist: f32) -> Option<Rect> {
    let mut best: Option<(Rect, f32)> = None;
    let y_lo = ref_rect.y.min(py);
    let y_hi = (ref_rect.y + ref_rect.h).max(py);
    for &b in blobs {
        let (bx, by) = b.center();
        // Horizontal distance from predicted aim x; vertical distance from the
        // target's vertical body span so leg/arm motion on a tall Person still
        // associates with their upper-torso aim point.
        let dx = bx - px;
        let dy = if by < y_lo {
            y_lo - by
        } else if by > y_hi {
            by - y_hi
        } else {
            0.0
        };
        let d = (dx * dx + dy * dy).sqrt();
        if d > max_dist && !ref_rect.intersects_padded(&b, 0.05) {
            continue;
        }
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((b, d));
        }
    }
    best.map(|(b, _)| b)
}

fn dist(x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let dx = x1 - x0;
    let dy = y1 - y0;
    (dx * dx + dy * dy).sqrt()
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

    /// Defaults, but moving on the first look in motion-only mode.
    fn cfg() -> TrackerConfig {
        TrackerConfig { confirm: Duration::ZERO, ..TrackerConfig::default() }
    }

    fn pos(pan: i32, tilt: i32) -> PtzPosition {
        PtzPosition { pan, tilt, pan_max: 3050, tilt_max: 1550, moving: false }
    }

    fn rect_at(cx: f32, cy: f32) -> Rect {
        Rect { x: cx - 0.05, y: cy - 0.1, w: 0.1, h: 0.2 }
    }

    fn person_at(cx: f32, cy: f32) -> TrackDet {
        TrackDet { rect: Rect { x: cx - 0.08, y: cy - 0.2, w: 0.16, h: 0.4 }, kind: TrackKind::Person, score: 0.85 }
    }

    #[test]
    fn centred_target_needs_no_move() {
        let mut t = Tracker::new(cfg(), true);
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.55, 0.45)]), true), None);
    }

    #[test]
    fn follows_right_and_up_asymmetric_gain() {
        let mut t = Tracker::new(cfg(), true);
        // Right of centre by 0.30, above by 0.30 (beyond tilt_deadband 0.24).
        let m = t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.8, 0.2)]), true);
        let c = cfg();
        let want_pan = 1500 + (0.3 * c.pan_steps_per_frame * c.pan_gain).round() as i32;
        let want_tilt = 700 + (0.3 * c.tilt_steps_per_frame * c.tilt_gain).round() as i32;
        assert_eq!(m, Some(TrackMove::To { pan: want_pan, tilt: want_tilt }));
    }

    #[test]
    fn tilt_deadband_is_wider_than_pan() {
        let mut t = Tracker::new(cfg(), true);
        // 0.20 off vertically is inside tilt_deadband (0.24), while 0.25 off horizontally pans.
        let Some(TrackMove::To { pan, tilt }) =
            t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.25, 0.30)]), true)
        else {
            panic!("expected a pan move")
        };
        assert!(pan < 1500);
        assert_eq!(tilt, 700);
    }

    #[test]
    fn waits_for_the_motor_to_settle_motion_vs_detect() {
        let c = cfg();
        let mut t = Tracker::new(c, true);
        let target = [rect_at(0.9, 0.5)];
        assert!(t.update_motion(ms(0), &pos(1500, 700), Some(&target), true).is_some());
        // Still moving: both motion and detect suppressed.
        assert!(t.suppressed(ms(100), true));
        assert!(t.detect_suppressed(ms(100)));
        // Stopped at 200 ms: at 250 ms detect is still suppressed (< 120 ms), motion too.
        assert!(t.suppressed(ms(200), false));
        assert!(t.detect_suppressed(ms(210)));
        // At 100 + 120 = 220 ms (120 ms after last_moving=100), detect clears while block motion still settles.
        assert!(!t.detect_suppressed(ms(100 + c.detect_settle.as_millis() as u64)));
        assert!(t.suppressed(ms(100 + c.detect_settle.as_millis() as u64), false));
        // Once settle elapses, fast block motion resumes while slow IVS zone events
        // stay suppressed until `zone_settle` clears pre-move reference frames.
        let settled = ms(100 + c.settle.as_millis() as u64);
        assert!(!t.suppressed(settled, false));
        assert!(t.zone_suppressed(settled));
        assert!(t.update_motion(settled, &pos(1800, 700), Some(&target), true).is_some());
        // After a manual move, zone_suppressed stays true for the full zone_settle window.
        t.manual(ms(2000));
        assert!(t.suppressed(ms(2100), false));
        assert!(t.zone_suppressed(ms(2500)));
        assert!(!t.suppressed(ms(2500), false));
        assert!(!t.zone_suppressed(ms(2000 + c.zone_settle.as_millis() as u64)));
    }

    #[test]
    fn clamps_to_travel_and_stops_at_the_end() {
        let mut t = Tracker::new(cfg(), true);
        assert_eq!(
            t.update_motion(ms(0), &pos(3000, 700), Some(&[rect_at(0.95, 0.5)]), true),
            Some(TrackMove::To { pan: 3050, tilt: 700 })
        );
        let later = ms(10_000);
        assert!(!t.suppressed(later, false));
        assert_eq!(t.update_motion(later, &pos(3050, 700), Some(&[rect_at(0.95, 0.5)]), true), None);
    }

    #[test]
    fn ignores_huge_and_tiny_targets_and_inactive_motion() {
        let mut t = Tracker::new(cfg(), true);
        let huge = Rect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 };
        let tiny = Rect { x: 0.9, y: 0.5, w: 0.05, h: 0.1 };
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&[huge]), true), None);
        assert_eq!(t.update_motion(ms(100), &pos(1500, 700), Some(&[tiny]), true), None);
        assert_eq!(t.update_motion(ms(200), &pos(1500, 700), Some(&[rect_at(0.9, 0.5)]), false), None);
    }

    #[test]
    fn disabled_does_nothing() {
        let mut t = Tracker::new(cfg(), false);
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.9, 0.5)]), true), None);
    }

    #[test]
    fn returns_home_after_motion_ends() {
        let c = cfg();
        let after = c.return_after.unwrap().as_millis() as u64;
        let mut t = Tracker::new(c, true);
        assert!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.9, 0.5)]), true).is_some());
        assert!(!t.suppressed(ms(5_000), false));
        assert_eq!(t.update_motion(ms(5_000), &pos(1852, 700), None, false), None);
        assert_eq!(t.update_motion(ms(after), &pos(1852, 700), None, false), Some(TrackMove::To { pan: 1500, tilt: 700 }));
        assert!(!t.suppressed(ms(after + 5_000), false));
        assert_eq!(t.update_motion(ms(after + 5_000), &pos(1500, 700), None, false), None);
    }

    #[test]
    fn a_manual_move_holds_tracking_and_cancels_the_return() {
        let c = cfg();
        let mut t = Tracker::new(c, true);
        assert!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.9, 0.5)]), true).is_some());
        t.manual(ms(1_000));
        assert_eq!(t.home(), None);
        assert!(!t.suppressed(ms(2_000), false));
        assert_eq!(t.update_motion(ms(2_000), &pos(1000, 700), Some(&[rect_at(0.9, 0.5)]), true), None);
        let after_hold = ms(1_000) + c.manual_hold;
        assert!(t.update_motion(after_hold, &pos(1000, 700), Some(&[rect_at(0.9, 0.5)]), true).is_some());
        let back = after_hold + c.return_after.unwrap();
        assert!(!t.suppressed(back, false));
        assert_eq!(t.update_motion(back, &pos(1352, 700), None, false), Some(TrackMove::To { pan: 1000, tilt: 700 }));
    }

    #[test]
    fn confirm_tolerates_a_single_missed_tick_and_skips_on_followup() {
        let c = TrackerConfig::default();
        let mut t = Tracker::new(c, true);
        let target = [rect_at(0.85, 0.5)];
        // Start confirming at t=0.
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&target), true), None);
        // Brief empty frame at t=150 (within confirm_grace=250 ms) does not reset!
        assert_eq!(t.update_motion(ms(150), &pos(1500, 700), Some(&[]), true), None);
        // At t=260 (>= confirm=250 ms), fires immediately!
        assert!(t.update_motion(ms(260), &pos(1500, 700), Some(&target), true).is_some());
        // After motor settles, follow-up move fires with ZERO confirm wait!
        assert!(!t.suppressed(ms(1000), false));
        assert!(t.update_motion(ms(1000), &pos(1800, 700), Some(&target), true).is_some());
    }

    #[test]
    fn semantic_mode_ignores_non_object_motion_and_static_posters() {
        let mut t = Tracker::new(TrackerConfig::default(), true);
        t.set_semantic_mode(true);
        // Curtain moves on the left: raw motion alone does NOT move camera.
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.15, 0.5)]), true), None);
        assert_eq!(t.update_motion(ms(200), &pos(1500, 700), Some(&[rect_at(0.15, 0.5)]), true), None);
        // Static poster of a person on the far right (no motion overlap) is rejected!
        assert_eq!(
            t.update_detections(ms(700), ms(0), &pos(1500, 700), &[person_at(0.88, 0.5)], true),
            None
        );
    }

    #[test]
    fn semantic_mode_forward_propagates_yolo_along_fast_motion_and_bridges() {
        let mut t = Tracker::new(TrackerConfig::default(), true);
        t.set_semantic_mode(true);
        // Person walks right: at t=0 they are at x=0.20 (YOLO frame snapped here).
        // By t=700 ms (when YOLO finishes), 5 Hz motion shows them at x=0.45 (near center!).
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.20, 0.5)]), true), None);
        assert_eq!(t.update_motion(ms(200), &pos(1500, 700), Some(&[rect_at(0.27, 0.5)]), true), None);
        assert_eq!(t.update_motion(ms(400), &pos(1500, 700), Some(&[rect_at(0.35, 0.5)]), true), None);
        assert_eq!(t.update_motion(ms(600), &pos(1500, 700), Some(&[rect_at(0.45, 0.5)]), true), None);

        // YOLO finishes at t=700 for snapped_at=0 with Person at x=0.20.
        // Without forward-propagation it would pan LEFT to 0.20; WITH it, it
        // locks onto x=0.45 (already centered) so NO wrong pan!
        assert_eq!(
            t.update_detections(ms(700), ms(0), &pos(1500, 700), &[person_at(0.20, 0.5)], true),
            None
        );
        assert!(t.is_locked());

        // Now at t=900 ms they keep walking right to x=0.68 -> 5 Hz bridge pans RIGHT immediately!
        let mv = t.update_motion(ms(900), &pos(1500, 700), Some(&[rect_at(0.68, 0.5)]), true);
        let Some(TrackMove::To { pan, tilt }) = mv else {
            panic!("expected immediate bridged pan right, got {mv:?}");
        };
        // Should pan right WITH velocity lead (more than proportional-only).
        let prop_only = 1500 + (0.18_f32 * 1100.0 * 0.88).round() as i32;
        assert!(pan > prop_only, "expected velocity lead: pan={pan} > prop_only={prop_only}");
        assert_eq!(tilt, 700);
    }

    #[test]
    fn semantic_mode_centers_stationary_person_after_lock() {
        let mut t = Tracker::new(TrackerConfig::default(), true);
        t.set_semantic_mode(true);
        // Person walks to x=0.80 and stops.
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.80, 0.5)]), true), None);
        // Motion stops at t=200..700.
        assert_eq!(t.update_motion(ms(400), &pos(1500, 700), Some(&[]), true), None);
        // YOLO confirms Person at x=0.80 (overlaps motion from t=0) -> centers them immediately!
        let mv = t.update_detections(ms(700), ms(0), &pos(1500, 700), &[person_at(0.80, 0.5)], true);
        let Some(TrackMove::To { pan, .. }) = mv else {
            panic!("expected pan onto stopped person");
        };
        assert!(pan > 1700);

        // After pan stops, person is still standing still slightly right at x=0.66.
        // Because we're already locked, post-pan YOLO centers them even with zero motion!
        assert!(!t.suppressed(ms(1200), false));
        let mv2 = t.update_detections(ms(1900), ms(1300), &pos(pan, 700), &[person_at(0.66, 0.5)], true);
        assert!(mv2.is_some());
    }

    #[test]
    fn person_legs_motion_does_not_drag_tilt_down() {
        let mut t = Tracker::new(TrackerConfig::default(), true);
        t.set_semantic_mode(true);
        // Person standing centered vertically (y=0.2..0.8, upper-torso aim=0.41).
        let p = TrackDet { rect: Rect { x: 0.42, y: 0.2, w: 0.16, h: 0.6 }, kind: TrackKind::Person, score: 0.9 };
        assert_eq!(t.update_motion(ms(0), &pos(1500, 700), Some(&[rect_at(0.50, 0.72)]), true), None);
        assert_eq!(t.update_detections(ms(600), ms(0), &pos(1500, 700), &[p], true), None);
        // Next fast motion blob is only their feet moving right at (0.72, 0.76).
        // Should pan RIGHT without tilting DOWN!
        let Some(TrackMove::To { pan, tilt }) =
            t.update_motion(ms(800), &pos(1500, 700), Some(&[rect_at(0.72, 0.76)]), true)
        else {
            panic!("expected pan");
        };
        assert!(pan > 1500);
        assert_eq!(tilt, 700);
    }
}
