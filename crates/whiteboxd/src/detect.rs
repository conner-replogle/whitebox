//! Motion-gated on-camera object detection (person / pet / vehicle).
//!
//! Runs `detect::Detector` (`YOLO11n INT8` over MXU2-accelerated ncnn) on a
//! dedicated low-priority thread (`wb_os::lower_thread_priority`) so live
//! 30 fps H.264/Opus streaming is never disturbed.
//!
//! Idle (0% CPU) until IVS motion starts. While motion is active, the media
//! loop snaps a 640×360 NV12 frame from FrameSource 1 every [`SNAP_EVERY`]
//! (only if the worker is idle) via a 1-slot bounded channel.
//!
//! Temporal confirmation: a class is confirmed for the current motion event
//! once it is seen with high confidence (`>= HIGH_CONF`) on any frame OR on
//! at least two frames at normal confidence. This eliminates occasional
//! single-frame false positives while still reacting on the very first frame
//! for clear subjects.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::time::{Duration, Instant};

use wb_device_t31::T31Camera;
use wb_proto::{DetectClass, MotionBox};

/// How often to snap a frame while motion is active (never overlaps in-flight work).
/// Paced at 1 s so ~700 ms YOLO11n INT8 inference always leaves CPU headroom for live video.
const SNAP_EVERY: Duration = Duration::from_millis(1000);
/// Minimum idle gap after a YOLO inference completes so back-to-back runs
/// never saturate the single MIPS core while streaming live video.
const IDLE_COOLDOWN: Duration = Duration::from_millis(300);
/// Longer post-inference cooldown while a live viewer is watching and tracking
/// is off, keeping CPU headroom for smooth 30 fps WebRTC and PTZ response.
const LIVE_VIEWER_COOLDOWN: Duration = Duration::from_millis(1500);
/// Post-inference cooldown while both live viewing and motion tracking are active.
const LIVE_TRACKING_COOLDOWN: Duration = Duration::from_millis(450);
/// Keep showing the last detected boxes for this long before falling back to motion boxes.
const BOX_TTL: Duration = Duration::from_millis(2200);
/// Single-frame confidence high enough to confirm immediately (no 2nd frame needed).
const HIGH_CONF: f32 = 0.68;

struct Job {
    event_at_ms: u64,
    snapped_at: Instant,
    move_epoch: u64,
    width: u32,
    height: u32,
    nv12: Vec<u8>,
}

struct Output {
    event_at_ms: u64,
    snapped_at: Instant,
    move_epoch: u64,
    dets: Vec<detect::Detection>,
    elapsed: Duration,
    /// Return the NV12 buffer to avoid reallocating 345 KB every frame.
    nv12: Vec<u8>,
}

/// What happened on one [`DetectorCtl::tick`].
#[derive(Default)]
pub struct DetectTick {
    /// Classes newly confirmed on this tick for the active motion event.
    pub newly_confirmed: Vec<DetectClass>,
    /// All classes confirmed so far for the active motion event.
    pub confirmed: Vec<DetectClass>,
    /// Active motion event timestamp (`at_ms`), when `newly_confirmed` is non-empty.
    pub event_at_ms: Option<u64>,
    /// Fresh labeled boxes to show live viewers (or `None` if unchanged / expired).
    pub boxes: Option<Vec<MotionBox>>,
    /// Fresh same-pose detections `(snapped_at, dets)` for motion tracking.
    pub track_dets: Option<(Instant, Vec<wb_core::TrackDet>)>,
    /// A pending alert check requested via [`DetectorCtl::request_alert_check`]
    /// has finished (either confirmed a class or completed its alert frame(s)).
    pub alert_check_done: bool,
}

/// Pure per-event class confirmation + alert-readiness state (host unit-tested).
#[derive(Default)]
struct EventTracker {
    event_at_ms: Option<u64>,
    frames_done: u32,
    seen_frames: BTreeMap<DetectClass, u32>,
    confirmed: BTreeSet<DetectClass>,
    /// When set, an alert JPEG for `event_at_ms` is waiting until either a
    /// class confirms or `frames_done` reaches this target frame count.
    alert_target: Option<u32>,
}

/// Max frames an alert check will wait if a medium-confidence candidate just
/// appeared on the alert frame and needs one confirmation frame.
const MAX_ALERT_FRAMES: u32 = 3;

impl EventTracker {
    fn start(&mut self, at_ms: u64) {
        self.event_at_ms = Some(at_ms);
        self.frames_done = 0;
        self.seen_frames.clear();
        self.confirmed.clear();
        self.alert_target = None;
    }

    fn end(&mut self) -> Vec<DetectClass> {
        self.event_at_ms = None;
        self.frames_done = 0;
        self.seen_frames.clear();
        self.alert_target = None;
        std::mem::take(&mut self.confirmed).into_iter().collect()
    }

    /// Ask whether an alert picture for `at_ms` can go out now. Returns `true`
    /// if a class is already confirmed (or `at_ms` is no longer the active
    /// event); otherwise arms the alert check to wait for the next inference
    /// frame (returning `false`).
    fn request_alert_check(&mut self, at_ms: u64) -> bool {
        if self.event_at_ms != Some(at_ms) || !self.confirmed.is_empty() {
            return true;
        }
        self.alert_target = Some(self.frames_done.saturating_add(1));
        false
    }

    fn waiting_for_alert(&self) -> bool {
        self.alert_target.is_some()
    }

    fn cancel_alert_check(&mut self) -> bool {
        self.alert_target.take().is_some()
    }

    /// Incorporate one frame's detections for `event_at_ms`. Returns
    /// `(newly_confirmed, alert_check_done, need_immediate_followup)`.
    fn ingest(
        &mut self,
        event_at_ms: u64,
        dets: &[detect::Detection],
    ) -> (Vec<DetectClass>, bool, bool) {
        if self.event_at_ms != Some(event_at_ms) {
            return (Vec::new(), false, false);
        }
        self.frames_done = self.frames_done.saturating_add(1);
        // Best score per class in this frame.
        let mut best: BTreeMap<DetectClass, f32> = BTreeMap::new();
        for d in dets {
            let c = map_class(d.class);
            let e = best.entry(c).or_insert(0.0);
            if d.score > *e {
                *e = d.score;
            }
        }
        let mut newly = Vec::new();
        for (c, score) in best {
            let n = self.seen_frames.entry(c).or_insert(0);
            *n = n.saturating_add(1);
            if (*n >= 2 || score >= HIGH_CONF) && self.confirmed.insert(c) {
                newly.push(c);
            }
        }
        let mut alert_done = false;
        let mut followup = false;
        if let Some(target) = self.alert_target {
            if !self.confirmed.is_empty() {
                self.alert_target = None;
                alert_done = true;
            } else if self.frames_done >= target {
                // If an unconfirmed candidate just appeared in this frame, grab
                // one immediate confirmation frame (up to MAX_ALERT_FRAMES).
                if !dets.is_empty() && self.frames_done < MAX_ALERT_FRAMES {
                    self.alert_target = Some(self.frames_done.saturating_add(1));
                    followup = true;
                } else {
                    self.alert_target = None;
                    alert_done = true;
                }
            }
        }
        (newly, alert_done, followup)
    }

    fn confirmed(&self) -> Vec<DetectClass> {
        self.confirmed.iter().copied().collect()
    }
}

fn map_class(c: detect::Class) -> DetectClass {
    match c {
        detect::Class::Person => DetectClass::Person,
        detect::Class::Pet => DetectClass::Pet,
        detect::Class::Vehicle => DetectClass::Vehicle,
    }
}

fn to_motion_boxes(dets: &[detect::Detection]) -> Vec<MotionBox> {
    dets.iter()
        .map(|d| MotionBox {
            x: d.x,
            y: d.y,
            w: d.w,
            h: d.h,
            label: Some(map_class(d.class)),
            score: Some(d.score),
        })
        .collect()
}

fn to_track_dets(dets: &[detect::Detection]) -> Vec<wb_core::TrackDet> {
    dets.iter()
        .map(|d| wb_core::TrackDet {
            rect: wb_core::Rect { x: d.x, y: d.y, w: d.w, h: d.h },
            kind: match d.class {
                detect::Class::Person => wb_core::TrackKind::Person,
                detect::Class::Pet => wb_core::TrackKind::Pet,
                detect::Class::Vehicle => wb_core::TrackKind::Vehicle,
            },
            score: d.score,
        })
        .collect()
}

pub struct DetectorCtl {
    jobs: SyncSender<Job>,
    results: Receiver<Output>,
    /// Reusable NV12 scratch buffer (swapped with worker).
    buf: Vec<u8>,
    in_flight: bool,
    next_snap: Instant,
    move_epoch: u64,
    tracker: EventTracker,
    last_boxes: Vec<MotionBox>,
    last_boxes_at: Option<Instant>,
}

impl DetectorCtl {
    /// Load the model from `dir` (`yolo11n_int8.param` + `yolo11n_int8.bin`) and
    /// spawn the low-priority worker thread. Returns `None` if disabled or
    /// unavailable (camera runs motion-only).
    pub fn spawn(dir: &Path) -> Option<Self> {
        let param = dir.join("yolo11n_int8.param");
        let bin = dir.join("yolo11n_int8.bin");
        if !param.exists() || !bin.exists() {
            log::info!(
                "detect: model files not found in {} (running motion-only)",
                dir.display()
            );
            return None;
        }
        let mut det = match detect::Detector::open(&param, &bin, detect::Config::default()) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("detect: unavailable ({e}); running motion-only");
                return None;
            }
        };
        let (jobs, job_rx) = mpsc::sync_channel::<Job>(1);
        let (res_tx, results) = mpsc::channel::<Output>();
        if let Err(e) = std::thread::Builder::new().name("detect".into()).spawn(move || {
            wb_os::lower_thread_priority();
            for job in job_rx {
                let t0 = Instant::now();
                let dets = match det.detect_nv12(&job.nv12, job.width, job.height) {
                    Ok(d) => d,
                    Err(e) => {
                        log::warn!("detect: inference failed: {e}");
                        Vec::new()
                    }
                };
                let elapsed = t0.elapsed();
                if res_tx
                    .send(Output {
                        event_at_ms: job.event_at_ms,
                        snapped_at: job.snapped_at,
                        move_epoch: job.move_epoch,
                        dets,
                        elapsed,
                        nv12: job.nv12,
                    })
                    .is_err()
                {
                    break;
                }
            }
        }) {
            log::warn!("detect: spawn worker failed: {e}");
            return None;
        }
        Some(Self {
            jobs,
            results,
            buf: Vec::new(),
            in_flight: false,
            next_snap: Instant::now(),
            move_epoch: 0,
            tracker: EventTracker::default(),
            last_boxes: Vec::new(),
            last_boxes_at: None,
        })
    }

    /// Sync with the camera's move epoch; when it advances, invalidate stale
    /// pre-move boxes and schedule an immediate fresh snapshot once settled.
    pub fn sync_move_epoch(&mut self, now: Instant, move_epoch: u64) {
        if move_epoch != self.move_epoch {
            self.move_epoch = move_epoch;
            self.last_boxes.clear();
            self.last_boxes_at = None;
            self.next_snap = now;
        }
    }

    pub fn on_motion_started(&mut self, now: Instant, at_ms: u64) {
        self.tracker.start(at_ms);
        self.next_snap = now;
        self.last_boxes.clear();
        self.last_boxes_at = None;
    }

    pub fn on_motion_ended(&mut self) -> Vec<DetectClass> {
        self.last_boxes.clear();
        self.last_boxes_at = None;
        self.tracker.end()
    }

    /// Classes confirmed so far for the active motion event.
    pub fn confirmed(&self) -> Vec<DetectClass> {
        self.tracker.confirmed()
    }

    /// Ask whether the alert picture for `at_ms` can be sent now. If a class is
    /// already confirmed (or `at_ms` is not the active event), returns `true`.
    /// Otherwise schedules an immediate inference of the alert frame and
    /// returns `false`; a subsequent [`Self::tick`] will set
    /// `DetectTick::alert_check_done = true` once classification completes.
    pub fn request_alert_check(&mut self, now: Instant, at_ms: u64) -> bool {
        if self.tracker.request_alert_check(at_ms) {
            return true;
        }
        if !self.in_flight {
            self.next_snap = now;
        }
        false
    }

    /// Whether we currently have fresh labeled object boxes (so callers can
    /// prefer them over generic motion highlight boxes).
    pub fn has_fresh_boxes(&self, now: Instant) -> bool {
        !self.last_boxes.is_empty()
            && self
                .last_boxes_at
                .is_some_and(|t| now.saturating_duration_since(t) < BOX_TTL)
    }

    /// Drain worker results and, if motion is active and not blocked (setup /
    /// privacy / motor moving), kick off the next NV12 snap when due. Never blocks.
    pub fn tick(
        &mut self,
        now: Instant,
        cam: &mut T31Camera,
        active: bool,
        blocked: bool,
        motor_busy: bool,
        live_viewer: bool,
        tracking: bool,
    ) -> DetectTick {
        let mut out = DetectTick::default();

        // 1. Collect any finished inference.
        loop {
            match self.results.try_recv() {
                Ok(res) => {
                    self.in_flight = false;
                    self.buf = res.nv12;
                    if !res.dets.is_empty() {
                        log::debug!(
                            "detect: {} obj(s) in {:.0} ms: {:?}",
                            res.dets.len(),
                            res.elapsed.as_secs_f64() * 1000.0,
                            res.dets
                                .iter()
                                .map(|d| (d.class, (d.score * 100.0) as u32))
                                .collect::<Vec<_>>()
                        );
                    }
                    let (newly, alert_done, followup) = self.tracker.ingest(res.event_at_ms, &res.dets);
                    if !newly.is_empty() {
                        log::info!(
                            "detect: confirmed {:?} (in {:.0} ms)",
                            newly,
                            res.elapsed.as_secs_f64() * 1000.0
                        );
                        out.newly_confirmed.extend(newly);
                        out.event_at_ms = Some(res.event_at_ms);
                    }
                    if alert_done {
                        out.alert_check_done = true;
                    }
                    if followup {
                        self.next_snap = now;
                    } else {
                        let cooldown = if live_viewer {
                            if tracking { LIVE_TRACKING_COOLDOWN } else { LIVE_VIEWER_COOLDOWN }
                        } else {
                            IDLE_COOLDOWN
                        };
                        self.next_snap = self.next_snap.max(now + cooldown);
                    }
                    // Only emit spatial boxes / tracking updates when the camera
                    // is still at the same pose the NV12 frame was snapped in.
                    if active
                        && !blocked
                        && res.move_epoch == self.move_epoch
                        && self.tracker.event_at_ms == Some(res.event_at_ms)
                    {
                        if !res.dets.is_empty() {
                            out.track_dets = Some((res.snapped_at, to_track_dets(&res.dets)));
                        }
                        let boxes = to_motion_boxes(&res.dets);
                        if !boxes.is_empty() {
                            self.last_boxes = boxes.clone();
                            self.last_boxes_at = Some(now);
                            out.boxes = Some(boxes);
                        }
                    }
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        out.confirmed = self.tracker.confirmed();

        // Expire stale object boxes if nothing was detected recently.
        if !self.last_boxes.is_empty()
            && self
                .last_boxes_at
                .is_some_and(|t| now.saturating_duration_since(t) >= BOX_TTL)
        {
            self.last_boxes.clear();
            self.last_boxes_at = None;
        }

        // 2. Schedule next snap if motion is active, motor is settled, and worker is free.
        let Some(event_at_ms) = self.tracker.event_at_ms else {
            if self.tracker.cancel_alert_check() {
                out.alert_check_done = true;
            }
            return out;
        };
        if !active || blocked {
            if self.tracker.cancel_alert_check() {
                out.alert_check_done = true;
            }
            return out;
        }
        if motor_busy || self.in_flight || now < self.next_snap {
            return out;
        }
        if let Some(m) = cam.motion() {
            let mut nv12 = std::mem::take(&mut self.buf);
            match m.snap_nv12(&mut nv12) {
                Ok((w, h)) => {
                    match self.jobs.try_send(Job {
                        event_at_ms,
                        snapped_at: now,
                        move_epoch: self.move_epoch,
                        width: w,
                        height: h,
                        nv12,
                    }) {
                        Ok(()) => {
                            self.in_flight = true;
                            self.next_snap = now + SNAP_EVERY;
                        }
                        Err(TrySendError::Full(j)) | Err(TrySendError::Disconnected(j)) => {
                            self.buf = j.nv12;
                            if self.tracker.cancel_alert_check() {
                                out.alert_check_done = true;
                            }
                        }
                    }
                }
                Err(e) => {
                    self.buf = nv12;
                    log::warn!("detect: snap_nv12 failed: {e}");
                    self.next_snap = now + SNAP_EVERY;
                    if self.tracker.cancel_alert_check() {
                        out.alert_check_done = true;
                    }
                }
            }
        } else if self.tracker.waiting_for_alert() && self.tracker.cancel_alert_check() {
            out.alert_check_done = true;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det(class: detect::Class, score: f32) -> detect::Detection {
        detect::Detection { class, score, x: 0.1, y: 0.1, w: 0.2, h: 0.3 }
    }

    #[test]
    fn high_conf_confirms_on_first_frame_low_conf_needs_two() {
        let mut tr = EventTracker::default();
        tr.start(1000);
        // Low-conf pet (0.55) does not confirm on frame 1; high-conf person (0.82) does.
        let (n1, _, _) = tr.ingest(1000, &[det(detect::Class::Person, 0.82), det(detect::Class::Pet, 0.55)]);
        assert_eq!(n1, vec![DetectClass::Person]);
        assert_eq!(tr.confirmed(), vec![DetectClass::Person]);

        // Second frame with pet confirms pet, does not re-emit person.
        let (n2, _, _) = tr.ingest(1000, &[det(detect::Class::Person, 0.80), det(detect::Class::Pet, 0.58)]);
        assert_eq!(n2, vec![DetectClass::Pet]);
        assert_eq!(tr.confirmed(), vec![DetectClass::Person, DetectClass::Pet]);

        // Stale result from an older event is ignored.
        let (stale, _, _) = tr.ingest(999, &[det(detect::Class::Vehicle, 0.95)]);
        assert!(stale.is_empty());

        // End returns confirmed set and resets.
        assert_eq!(tr.end(), vec![DetectClass::Person, DetectClass::Pet]);
        assert!(tr.confirmed().is_empty());
    }

    #[test]
    fn alert_check_waits_for_classification_and_followup_candidate() {
        let mut tr = EventTracker::default();
        tr.start(2000);
        // Frame 1 saw nothing (subject not yet in view).
        let (n1, done1, _) = tr.ingest(2000, &[]);
        assert!(n1.is_empty() && !done1);

        // Alert JPEG arrives: not yet confirmed -> holds alert for frame 2.
        assert!(!tr.request_alert_check(2000));
        // Frame 2 sees medium-confidence Pet (0.60) -> asks for 1 immediate followup frame.
        let (n2, done2, followup2) = tr.ingest(2000, &[det(detect::Class::Pet, 0.60)]);
        assert!(n2.is_empty() && !done2 && followup2);
        // Frame 3 confirms Pet -> alert check completes immediately!
        let (n3, done3, followup3) = tr.ingest(2000, &[det(detect::Class::Pet, 0.62)]);
        assert_eq!(n3, vec![DetectClass::Pet]);
        assert!(done3 && !followup3);

        // Once confirmed, any later alert check returns ready immediately.
        assert!(tr.request_alert_check(2000));

        // Plain non-object motion: frame 1 empty, alert check waits for frame 2,
        // frame 2 empty -> completes immediately without waiting for frame 3.
        tr.start(3000);
        tr.ingest(3000, &[]);
        assert!(!tr.request_alert_check(3000));
        let (n, done, followup) = tr.ingest(3000, &[]);
        assert!(n.is_empty() && done && !followup);
    }
}
