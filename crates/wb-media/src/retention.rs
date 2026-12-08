//! Smart importance-based storage retention policy.
//!
//! Pure and deterministic (time is an input), shared by both the local SD card
//! recorder and the Cloudflare R2 cloud archive manager:
//!
//! 1. **Soft Continuous Ring**: protects the newest segments (within
//!    `hot_window_hours` or `hot_reserve_pct`% of budget) so recent 24/7
//!    timeline scrubbing stays continuous even on busy scenes.
//! 2. **Time-Decayed Utility-per-Byte**: outside the hot ring, each segment's
//!    value decays with a class-specific half-life (`person` > `pet`/`vehicle`
//!    > strong motion > weak motion > idle), with boundary pre/post-roll
//!    context boost and a mild square-root size penalty so bloated noisy idle
//!    segments go first.
//! 3. **Cloud Feedback Loop**: segments queued for cloud upload get a temporary
//!    eviction shield locally; once confirmed uploaded to R2, their local
//!    weight drops so the SD card prioritizes fresh 24/7 continuous footage.
use serde::{Deserialize, Serialize};

use crate::store::{MotionBookmark, Segment};

const HOUR_MS: f64 = 3_600_000.0;

/// Semantic importance tier of a recorded segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SegmentClass {
    #[default]
    Idle,
    WeakMotion,
    StrongMotion,
    PetVehicle,
    Person,
    Pinned,
}

impl SegmentClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::WeakMotion => "weak_motion",
            Self::StrongMotion => "strong_motion",
            Self::PetVehicle => "pet_vehicle",
            Self::Person => "person",
            Self::Pinned => "pinned",
        }
    }
}

/// Sync state of a local segment relative to cloud storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloudState {
    #[default]
    LocalOnly,
    Queued,
    Uploaded,
}

/// Per-class base weight and half-life (in hours) for exponential age decay.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClassCurve {
    pub weight: f64,
    pub half_life_hours: f64,
}

/// Tunable parameters for smart retention (serializable for prefs/config).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Enable smart importance-based eviction; `false` falls back to pure FIFO.
    #[serde(default = "default_true")]
    pub smart: bool,
    /// Protect the newest `hot_window_hours` from smart eviction when space
    /// exists in older segments.
    #[serde(default = "default_hot_window_hours")]
    pub hot_window_hours: u32,
    /// Minimum percentage of the byte budget reserved for the newest continuous
    /// segments (guards against busy cameras starving recent 24/7 footage).
    #[serde(default = "default_hot_reserve_pct")]
    pub hot_reserve_pct: u8,
    /// If a motion event starts within this many seconds of a segment start (or
    /// ends within this many seconds of a segment end), boost the adjacent
    /// segment so arrivals/departures aren't clipped off.
    #[serde(default = "default_context_pad_secs")]
    pub context_pad_secs: u32,
    /// Apply a mild `sqrt(bytes / avg_bytes)` penalty so bloated noisy idle
    /// segments are evicted ahead of clean ones.
    #[serde(default = "default_true")]
    pub size_penalty: bool,
    /// Peak motion permille at or above which unlabeled motion is "strong".
    #[serde(default = "default_strong_peak")]
    pub strong_motion_peak: u32,
    /// Duration (ms) at or above which unlabeled motion is "strong".
    #[serde(default = "default_strong_duration_ms")]
    pub strong_motion_duration_ms: u64,
    /// Multiplier for segments queued for cloud upload (shields them locally
    /// during transient Wi-Fi outages).
    #[serde(default = "default_upload_shield_boost")]
    pub upload_shield_boost: f64,
    /// Multiplier for local segments already confirmed uploaded to R2 when
    /// cloud backup is active (lets SD act as a hot cache).
    #[serde(default = "default_uploaded_local_factor")]
    pub uploaded_local_factor: f64,
    /// Maximum percentage of budget that pinned segments may occupy before the
    /// oldest pinned segments become eligible for eviction.
    #[serde(default = "default_pin_cap_pct")]
    pub pin_cap_pct: u8,
    /// Optional maximum age (days); segments older than this are evicted first
    /// even when within the byte budget (`0` = no age limit).
    #[serde(default)]
    pub max_age_days: u32,
    #[serde(default = "default_idle_curve")]
    pub idle: ClassCurve,
    #[serde(default = "default_weak_curve")]
    pub weak_motion: ClassCurve,
    #[serde(default = "default_strong_curve")]
    pub strong_motion: ClassCurve,
    #[serde(default = "default_pet_vehicle_curve")]
    pub pet_vehicle: ClassCurve,
    #[serde(default = "default_person_curve")]
    pub person: ClassCurve,
}

fn default_true() -> bool {
    true
}
fn default_hot_window_hours() -> u32 {
    12
}
fn default_hot_reserve_pct() -> u8 {
    15
}
fn default_context_pad_secs() -> u32 {
    15
}
fn default_strong_peak() -> u32 {
    150
}
fn default_strong_duration_ms() -> u64 {
    10_000
}
fn default_upload_shield_boost() -> f64 {
    4.0
}
fn default_uploaded_local_factor() -> f64 {
    0.25
}
fn default_pin_cap_pct() -> u8 {
    25
}
fn default_idle_curve() -> ClassCurve {
    ClassCurve { weight: 1.0, half_life_hours: 6.0 }
}
fn default_weak_curve() -> ClassCurve {
    ClassCurve { weight: 4.0, half_life_hours: 48.0 }
}
fn default_strong_curve() -> ClassCurve {
    ClassCurve { weight: 8.0, half_life_hours: 96.0 }
}
fn default_pet_vehicle_curve() -> ClassCurve {
    ClassCurve { weight: 16.0, half_life_hours: 240.0 }
}
fn default_person_curve() -> ClassCurve {
    ClassCurve { weight: 32.0, half_life_hours: 504.0 }
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            smart: true,
            hot_window_hours: default_hot_window_hours(),
            hot_reserve_pct: default_hot_reserve_pct(),
            context_pad_secs: default_context_pad_secs(),
            size_penalty: true,
            strong_motion_peak: default_strong_peak(),
            strong_motion_duration_ms: default_strong_duration_ms(),
            upload_shield_boost: default_upload_shield_boost(),
            uploaded_local_factor: default_uploaded_local_factor(),
            pin_cap_pct: default_pin_cap_pct(),
            max_age_days: 0,
            idle: default_idle_curve(),
            weak_motion: default_weak_curve(),
            strong_motion: default_strong_curve(),
            pet_vehicle: default_pet_vehicle_curve(),
            person: default_person_curve(),
        }
    }
}

impl RetentionPolicy {
    pub fn curve(&self, class: SegmentClass) -> ClassCurve {
        match class {
            SegmentClass::Idle => self.idle,
            SegmentClass::WeakMotion => self.weak_motion,
            SegmentClass::StrongMotion => self.strong_motion,
            SegmentClass::PetVehicle => self.pet_vehicle,
            SegmentClass::Person => self.person,
            SegmentClass::Pinned => ClassCurve { weight: self.person.weight * 4.0, half_life_hours: self.person.half_life_hours * 4.0 },
        }
    }
}

/// A segment annotated with its importance class and cloud backup status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedSegment {
    pub seg: Segment,
    pub class: SegmentClass,
    /// True when `class` was inherited solely from a neighboring event boundary
    /// (pre/post-roll context pad) rather than direct event overlap.
    pub context_only: bool,
    pub cloud: CloudState,
    pub pinned: bool,
}

impl TrackedSegment {
    pub fn new(seg: Segment) -> Self {
        Self { seg, class: SegmentClass::Idle, context_only: false, cloud: CloudState::LocalOnly, pinned: false }
    }

    /// Promote this segment's direct class (from an overlapping event).
    pub fn promote_direct(&mut self, class: SegmentClass) {
        if class > self.class || (class == self.class && self.context_only) {
            self.class = class;
            self.context_only = false;
        }
    }

    /// Promote this segment via boundary context padding from an adjacent event.
    pub fn promote_context(&mut self, class: SegmentClass) {
        if class > self.class {
            self.class = class;
            self.context_only = true;
        }
    }
}

/// Storage usage summary across a set of tracked segments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageBreakdown {
    pub total_bytes: u64,
    pub segments: u32,
    pub oldest_ms: Option<u64>,
    pub newest_ms: Option<u64>,
    pub idle_bytes: u64,
    pub motion_bytes: u64,
    pub object_bytes: u64,
    pub pinned_bytes: u64,
}

impl StorageBreakdown {
    pub fn from_items(items: &[TrackedSegment]) -> Self {
        let mut out = Self::default();
        for it in items {
            out.total_bytes = out.total_bytes.saturating_add(it.seg.bytes);
            out.segments = out.segments.saturating_add(1);
            out.oldest_ms = Some(out.oldest_ms.map_or(it.seg.start_ms, |o| o.min(it.seg.start_ms)));
            out.newest_ms = Some(out.newest_ms.map_or(it.seg.end_ms, |n| n.max(it.seg.end_ms)));
            if it.pinned || it.class == SegmentClass::Pinned {
                out.pinned_bytes = out.pinned_bytes.saturating_add(it.seg.bytes);
            } else {
                match it.class {
                    SegmentClass::Idle => out.idle_bytes = out.idle_bytes.saturating_add(it.seg.bytes),
                    SegmentClass::WeakMotion | SegmentClass::StrongMotion => {
                        out.motion_bytes = out.motion_bytes.saturating_add(it.seg.bytes);
                    }
                    SegmentClass::PetVehicle | SegmentClass::Person => {
                        out.object_bytes = out.object_bytes.saturating_add(it.seg.bytes);
                    }
                    SegmentClass::Pinned => out.pinned_bytes = out.pinned_bytes.saturating_add(it.seg.bytes),
                }
            }
        }
        out
    }
}

/// Classify a single motion bookmark into its semantic tier.
pub fn classify_event(ev: &MotionBookmark, policy: &RetentionPolicy) -> SegmentClass {
    let mut has_person = false;
    let mut has_pet_or_vehicle = false;
    for label in &ev.labels {
        match label.as_str() {
            "person" => has_person = true,
            "pet" | "vehicle" => has_pet_or_vehicle = true,
            _ => {}
        }
    }
    if has_person {
        return SegmentClass::Person;
    }
    if has_pet_or_vehicle {
        return SegmentClass::PetVehicle;
    }
    let dur = ev.end.saturating_sub(ev.start);
    if ev.peak >= policy.strong_motion_peak || dur >= policy.strong_motion_duration_ms {
        SegmentClass::StrongMotion
    } else {
        SegmentClass::WeakMotion
    }
}

/// Classify a sorted slice of segments against a slice of motion bookmarks in
/// linear time, propagating boundary pre/post-roll context pads.
pub fn classify_segments(segs: &[Segment], events: &[MotionBookmark], policy: &RetentionPolicy) -> Vec<TrackedSegment> {
    let mut items: Vec<TrackedSegment> = segs.iter().cloned().map(TrackedSegment::new).collect();
    if items.is_empty() || events.is_empty() {
        return items;
    }
    let pad_ms = (policy.context_pad_secs as u64).saturating_mul(1000);
    // Events are normally time-ordered, but sort a temporary reference slice if needed.
    let mut ev_sorted: Vec<&MotionBookmark> = events.iter().collect();
    ev_sorted.sort_by_key(|e| e.start);

    let mut s_idx = 0usize;
    for ev in ev_sorted {
        let class = classify_event(ev, policy);
        let pad_start = ev.start.saturating_sub(pad_ms);
        let pad_end = ev.end.saturating_add(pad_ms);
        while s_idx < items.len() && items[s_idx].seg.end_ms < pad_start {
            s_idx += 1;
        }
        let mut j = s_idx;
        while j < items.len() && items[j].seg.start_ms <= pad_end {
            let seg = &items[j].seg;
            if seg.end_ms >= ev.start && seg.start_ms <= ev.end {
                items[j].promote_direct(class);
            } else if seg.end_ms >= pad_start && seg.start_ms <= pad_end {
                items[j].promote_context(class);
            }
            j += 1;
        }
    }
    items
}

/// Apply one newly completed motion bookmark onto an existing time-ordered list
/// of tracked segments.
pub fn apply_event(items: &mut [TrackedSegment], ev: &MotionBookmark, policy: &RetentionPolicy) {
    if items.is_empty() {
        return;
    }
    let class = classify_event(ev, policy);
    let pad_ms = (policy.context_pad_secs as u64).saturating_mul(1000);
    let pad_start = ev.start.saturating_sub(pad_ms);
    let pad_end = ev.end.saturating_add(pad_ms);

    // Binary search for the first segment whose end_ms >= pad_start.
    // Segments are ordered by start_ms (and nearly monotonic in end_ms).
    let start_pos = items.partition_point(|it| it.seg.end_ms < pad_start);
    for it in &mut items[start_pos..] {
        if it.seg.start_ms > pad_end {
            break;
        }
        if it.seg.end_ms >= ev.start && it.seg.start_ms <= ev.end {
            it.promote_direct(class);
        } else if it.seg.end_ms >= pad_start && it.seg.start_ms <= pad_end {
            it.promote_context(class);
        }
    }
}

/// Compute the current retention utility score of a segment. Higher = more
/// valuable (kept longer); lower = evicted first.
pub fn score_segment(
    item: &TrackedSegment,
    now_ms: u64,
    avg_bytes: f64,
    cloud_active: bool,
    policy: &RetentionPolicy,
) -> f64 {
    let eff_class = if item.pinned { SegmentClass::Pinned } else { item.class };
    let curve = policy.curve(eff_class);
    let mut weight = curve.weight.max(0.01);
    if item.context_only && !item.pinned {
        weight *= 0.5;
    }
    if cloud_active {
        match item.cloud {
            CloudState::Queued => weight *= policy.upload_shield_boost.max(1.0),
            CloudState::Uploaded if !item.pinned => weight *= policy.uploaded_local_factor.clamp(0.05, 1.0),
            CloudState::LocalOnly | CloudState::Uploaded => {}
        }
    }
    let age_hours = now_ms.saturating_sub(item.seg.end_ms) as f64 / HOUR_MS;
    let half_life = curve.half_life_hours.max(0.25);
    let decay = (0.5_f64).powf(age_hours / half_life);
    let size_div = if policy.size_penalty && avg_bytes > 0.0 && item.seg.bytes > 0 {
        (item.seg.bytes as f64 / avg_bytes).sqrt().clamp(0.5, 4.0)
    } else {
        1.0
    };
    (weight * decay) / size_div
}

/// Decide which segments to evict to satisfy:
/// - `max_age_days` (when non-zero),
/// - `total_bytes <= max_bytes`, and
/// - `free_bytes >= min_free` (when `free_bytes` is known).
///
/// Returns indices into `items` in the order they should be deleted.
pub fn pick_evictions(
    items: &[TrackedSegment],
    max_bytes: u64,
    min_free: u64,
    free_bytes: Option<u64>,
    now_ms: u64,
    cloud_active: bool,
    policy: &RetentionPolicy,
) -> Vec<usize> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut total: u64 = items.iter().map(|i| i.seg.bytes).sum();
    let mut free = free_bytes;
    let mut evicted = vec![false; items.len()];
    let mut out = Vec::new();

    // 1. Optional hard age cap (e.g. cloud retention_days). Never deletes pinned
    //    items unless budget/free space also forces it below.
    if policy.max_age_days > 0 {
        let max_age_ms = (policy.max_age_days as u64).saturating_mul(86_400_000);
        let cutoff = now_ms.saturating_sub(max_age_ms);
        for (idx, it) in items.iter().enumerate() {
            if !it.pinned && it.seg.end_ms < cutoff {
                evicted[idx] = true;
                total = total.saturating_sub(it.seg.bytes);
                free = free.map(|f| f.saturating_add(it.seg.bytes));
                out.push(idx);
            }
        }
    }

    let needs_room = |total: u64, free: Option<u64>| total > max_bytes || free.is_some_and(|f| f < min_free);
    if !needs_room(total, free) {
        return out;
    }

    // Pure FIFO fallback when smart retention is disabled.
    if !policy.smart {
        for (idx, it) in items.iter().enumerate() {
            if evicted[idx] {
                continue;
            }
            if !needs_room(total, free) {
                break;
            }
            evicted[idx] = true;
            total = total.saturating_sub(it.seg.bytes);
            free = free.map(|f| f.saturating_add(it.seg.bytes));
            out.push(idx);
        }
        return out;
    }

    // 2. Identify the soft continuous hot ring (protected unless everything
    //    outside it is already evicted).
    let mut hot = vec![false; items.len()];
    let hot_cutoff = now_ms.saturating_sub((policy.hot_window_hours as u64).saturating_mul(3_600_000));
    let budget_ref = if max_bytes == u64::MAX { total } else { max_bytes };
    let hot_reserve_bytes = budget_ref.saturating_mul(policy.hot_reserve_pct.min(80) as u64) / 100;
    let mut hot_bytes = 0u64;
    for idx in (0..items.len()).rev() {
        if evicted[idx] {
            continue;
        }
        let in_time = policy.hot_window_hours > 0 && items[idx].seg.end_ms >= hot_cutoff;
        let in_reserve = hot_bytes < hot_reserve_bytes;
        if in_time || in_reserve {
            hot[idx] = true;
            hot_bytes = hot_bytes.saturating_add(items[idx].seg.bytes);
        } else {
            break;
        }
    }

    // 3. Enforce pin cap (if pinned footage exceeds pin_cap_pct of budget,
    //    oldest pinned items lose protection so they can't brick recording).
    let pin_cap_bytes = budget_ref.saturating_mul(policy.pin_cap_pct.min(90) as u64) / 100;
    let mut protected_pin = vec![false; items.len()];
    let mut pin_bytes = 0u64;
    for idx in (0..items.len()).rev() {
        if !evicted[idx] && items[idx].pinned {
            if pin_bytes.saturating_add(items[idx].seg.bytes) <= pin_cap_bytes || pin_bytes == 0 && pin_cap_bytes > 0 {
                protected_pin[idx] = true;
                pin_bytes = pin_bytes.saturating_add(items[idx].seg.bytes);
            }
        }
    }

    // Average segment size for mild size normalization.
    let remaining_count = evicted.iter().filter(|&&e| !e).count().max(1) as f64;
    let avg_bytes = total as f64 / remaining_count;

    // 4. Three-pass priority selection:
    //    Pass A: cold, non-pinned segments sorted by ascending utility score
    //    Pass B: hot-ring, non-pinned segments oldest-first (if cold pool exhausted)
    //    Pass C: pinned segments oldest-first (emergency last resort)
    let mut cold_candidates: Vec<(f64, u64, usize)> = Vec::new();
    for (idx, it) in items.iter().enumerate() {
        if evicted[idx] || hot[idx] || protected_pin[idx] {
            continue;
        }
        let s = score_segment(it, now_ms, avg_bytes, cloud_active, policy);
        cold_candidates.push((s, it.seg.start_ms, idx));
    }
    cold_candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, _, idx) in cold_candidates {
        if !needs_room(total, free) {
            break;
        }
        evicted[idx] = true;
        total = total.saturating_sub(items[idx].seg.bytes);
        free = free.map(|f| f.saturating_add(items[idx].seg.bytes));
        out.push(idx);
    }

    if needs_room(total, free) {
        // Pass B: hot non-pinned, oldest first.
        for (idx, it) in items.iter().enumerate() {
            if evicted[idx] || protected_pin[idx] {
                continue;
            }
            if !needs_room(total, free) {
                break;
            }
            evicted[idx] = true;
            total = total.saturating_sub(it.seg.bytes);
            free = free.map(|f| f.saturating_add(it.seg.bytes));
            out.push(idx);
        }
    }

    if needs_room(total, free) {
        // Pass C: pinned oldest first (never stall recording on a full disk).
        for (idx, it) in items.iter().enumerate() {
            if evicted[idx] {
                continue;
            }
            if !needs_room(total, free) {
                break;
            }
            evicted[idx] = true;
            total = total.saturating_sub(it.seg.bytes);
            free = free.map(|f| f.saturating_add(it.seg.bytes));
            out.push(idx);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const MIN: u64 = 60_000;
    const HR: u64 = 3_600_000;
    const DAY: u64 = 86_400_000;

    fn seg(start_ms: u64, bytes: u64) -> Segment {
        Segment { start_ms, end_ms: start_ms + MIN, bytes, path: PathBuf::from(format!("{start_ms}.wbrec")) }
    }

    fn ev(start: u64, dur: u64, peak: u32, labels: &[&str]) -> MotionBookmark {
        MotionBookmark { start, end: start + dur, peak, labels: labels.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn classifies_events_and_boundary_context_pad() {
        let policy = RetentionPolicy::default();
        let segs = vec![seg(0, 100), seg(MIN, 100), seg(2 * MIN, 100), seg(3 * MIN, 100)];
        // Person event at 65s..75s (within 15s of segment 0's end at 60s -> pads seg 0).
        let events = vec![ev(MIN + 5_000, 10_000, 200, &["person"])];
        let tracked = classify_segments(&segs, &events, &policy);
        assert_eq!(tracked[0].class, SegmentClass::Person);
        assert!(tracked[0].context_only);
        assert_eq!(tracked[1].class, SegmentClass::Person);
        assert!(!tracked[1].context_only);
        assert_eq!(tracked[2].class, SegmentClass::Idle);
        assert_eq!(tracked[3].class, SegmentClass::Idle);
    }

    #[test]
    fn evicts_idle_before_motion_and_person() {
        let policy = RetentionPolicy { hot_window_hours: 1, hot_reserve_pct: 10, ..Default::default() };
        let now = 3 * DAY;
        // 4 old segments at day 0: idle, weak motion, vehicle, person
        // + 1 recent segment inside hot window
        let segs = vec![
            seg(0, 1000),
            seg(10 * MIN, 1000),
            seg(20 * MIN, 1000),
            seg(30 * MIN, 1000),
            seg(now - 5 * MIN, 1000),
        ];
        let events = vec![
            ev(10 * MIN + 20_000, 3_000, 50, &[]),
            ev(20 * MIN + 20_000, 5_000, 120, &["vehicle"]),
            ev(30 * MIN + 20_000, 5_000, 120, &["person"]),
        ];
        let tracked = classify_segments(&segs, &events, &policy);
        // Budget fits only 2 segments: must evict idle, weak motion, vehicle; keep person + hot segment!
        let evicted = pick_evictions(&tracked, 2000, 0, None, now, false, &policy);
        assert_eq!(evicted, vec![0, 1, 2]);
    }

    #[test]
    fn hot_window_protects_recent_idle_against_ancient_motion() {
        let policy = RetentionPolicy { hot_window_hours: 6, hot_reserve_pct: 20, ..Default::default() };
        let now = 30 * DAY;
        let segs = vec![
            seg(0, 1000),             // 30 days old weak motion
            seg(now - 2 * HR, 1000),  // 2 hours old idle (in hot window)
            seg(now - MIN, 1000),     // 1 min old idle (in hot window)
        ];
        let events = vec![ev(20_000, 3_000, 50, &[])];
        let tracked = classify_segments(&segs, &events, &policy);
        let evicted = pick_evictions(&tracked, 2000, 0, None, now, false, &policy);
        assert_eq!(evicted, vec![0], "ancient weak motion evicted before recent hot ring");
    }

    #[test]
    fn cloud_feedback_shields_queued_and_demotes_uploaded() {
        let policy = RetentionPolicy { hot_window_hours: 0, hot_reserve_pct: 0, ..Default::default() };
        let now = 2 * DAY;
        let segs = vec![seg(0, 1000), seg(10 * MIN, 1000), seg(20 * MIN, 1000)];
        let events = vec![
            ev(20_000, 5_000, 200, &["person"]),
            ev(10 * MIN + 20_000, 5_000, 200, &["person"]),
            ev(20 * MIN + 20_000, 5_000, 200, &["person"]),
        ];
        let mut tracked = classify_segments(&segs, &events, &policy);
        tracked[0].cloud = CloudState::Queued;    // oldest, but waiting to upload -> shielded
        tracked[1].cloud = CloudState::Uploaded;  // already safe in R2 -> evicted first!
        tracked[2].cloud = CloudState::LocalOnly;
        let evicted = pick_evictions(&tracked, 2000, 0, None, now, true, &policy);
        assert_eq!(evicted, vec![1], "already-uploaded copy evicted before un-uploaded queued copy");
    }

    #[test]
    fn fifo_mode_deletes_strictly_oldest_first() {
        let policy = RetentionPolicy { smart: false, ..Default::default() };
        let now = DAY;
        let segs = vec![seg(0, 1000), seg(10 * MIN, 1000), seg(20 * MIN, 1000)];
        let events = vec![ev(20_000, 5_000, 200, &["person"])];
        let tracked = classify_segments(&segs, &events, &policy);
        let evicted = pick_evictions(&tracked, 2000, 0, None, now, false, &policy);
        assert_eq!(evicted, vec![0]);
    }

    #[test]
    fn max_age_days_evicts_expired_even_under_byte_budget() {
        let policy = RetentionPolicy { max_age_days: 7, ..Default::default() };
        let now = 10 * DAY;
        let segs = vec![seg(0, 1000), seg(5 * DAY, 1000)];
        let tracked = classify_segments(&segs, &[], &policy);
        let evicted = pick_evictions(&tracked, u64::MAX, 0, None, now, false, &policy);
        assert_eq!(evicted, vec![0]);
    }

    #[test]
    fn bloated_idle_segment_evicted_before_compact_idle_of_same_age() {
        let policy = RetentionPolicy { hot_window_hours: 0, hot_reserve_pct: 0, ..Default::default() };
        let now = 2 * DAY;
        let segs = vec![
            seg(0, 1_000_000),      // compact
            seg(MIN, 9_000_000),    // bloated (noisy night rain)
            seg(2 * MIN, 1_000_000),
        ];
        let tracked = classify_segments(&segs, &[], &policy);
        let evicted = pick_evictions(&tracked, 2_000_000, 0, None, now, false, &policy);
        assert_eq!(evicted, vec![1]);
    }
}
