//! The recorder thread. The live loop calls [`Recorder::send`] (never
//! blocks); the thread writes rolling segments that each start on a video
//! keyframe, enforces the byte budget, and appends motion bookmarks and
//! thumbnails (each segment's in its own `.wbthm`, see thumbs.rs).
//! Dropping the [`Recorder`] closes the current segment cleanly and joins.
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
// MIPS32 has no 64-bit atomics: counters are u32 (bytes in KiB).
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::container::{Header, RecordingKey, RecordingKeyring, Writer};
use crate::retention::{apply_event, classify_segments, pick_evictions, CloudState, RetentionPolicy, StorageBreakdown, TrackedSegment};
use crate::store::{self, MotionBookmark, Segment};
use crate::thumbs::{thumbs_path, ThumbWriter};
use crate::{now_ms, FrameKind, MediaFrame};

/// Transient tmpfs (RAM) spool configuration used when no SD card is mounted
/// and cloud backup is enabled. Segments are shorter (~15s), bounded to a
/// small RAM cap, and deleted immediately once confirmed uploaded to R2.
#[derive(Debug, Clone)]
pub struct SpoolConfig {
    pub dir: PathBuf,
    pub segment: Duration,
    pub max_bytes: u64,
    pub min_free_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct RecorderConfig {
    pub dir: PathBuf,
    /// Target segment length (rotation happens on the next keyframe after it).
    pub segment: Duration,
    /// Store budget: oldest segments are deleted beyond this.
    pub max_bytes: u64,
    /// Keep at least this much free on the store's filesystem, deleting the
    /// oldest segments to get it (needs `free_bytes`).
    pub min_free_bytes: u64,
    /// Free space on the filesystem holding a path (statvfs), if known.
    pub free_bytes: Option<fn(&Path) -> Option<u64>>,
    /// Never create or write the store on this device (`st_dev`): the root
    /// filesystem, so a missing SD card cannot fill the flash. Recording
    /// pauses until the store's mount is back.
    pub guard_dev: Option<u64>,
    pub h265: bool,
    pub width: u16,
    pub height: u16,
    /// Seal segments with this key (kept off the card), so a card taken
    /// from the camera can't be watched. `None`: plain segments.
    pub key: Option<RecordingKey>,
    /// Epoch-based keyring (takes precedence over `key` when set, so key
    /// rotation on device revocation applies immediately on the next segment).
    pub keyring: Option<Arc<Mutex<RecordingKeyring>>>,
    /// Smart importance-based retention policy (default: enabled).
    pub retention: RetentionPolicy,
    /// Whether cloud backup is currently active (enables upload shielding,
    /// local demotion of confirmed cloud-backed segments, and RAM spool fallback
    /// when no SD card is mounted).
    pub cloud_active: bool,
    /// Optional bounded tmpfs spool used automatically when the SD card is
    /// absent and `cloud_active` is true.
    pub spool: Option<SpoolConfig>,
    /// Optional non-blocking notification fired whenever a segment is closed.
    pub on_segment_closed: Option<SyncSender<Segment>>,
    /// Optional hook invoked once at the start of the recorder thread (e.g. to
    /// lower thread priority on a single-core camera).
    pub on_thread_start: Option<fn()>,
}

impl RecorderConfig {
    /// Defaults for a store directory: no free-space floor, no device guard.
    pub fn new(dir: PathBuf, segment: Duration, max_bytes: u64) -> Self {
        Self {
            dir,
            segment,
            max_bytes,
            min_free_bytes: 0,
            free_bytes: None,
            guard_dev: None,
            h265: false,
            width: 1920,
            height: 1080,
            key: None,
            keyring: None,
            retention: RetentionPolicy::default(),
            cloud_active: false,
            spool: None,
            on_segment_closed: None,
            on_thread_start: None,
        }
    }

    fn ensure_spool(&self) -> io::Result<&SpoolConfig> {
        use std::os::unix::fs::MetadataExt;
        let sp = self.spool.as_ref().ok_or_else(|| io::Error::other("no spool configured"))?;
        if let Some(guard) = self.guard_dev {
            if let Ok(m) = fs::metadata(&sp.dir) {
                if m.dev() == guard {
                    return Err(io::Error::other("spool dir is on the guarded root filesystem"));
                }
            } else if let Some(parent) = sp.dir.parent() {
                if let Ok(m) = fs::metadata(parent) {
                    if m.dev() == guard {
                        return Err(io::Error::other("spool parent is on the guarded root filesystem"));
                    }
                }
            }
        }
        fs::create_dir_all(&sp.dir)?;
        Ok(sp)
    }

    fn current_seal_key(&self) -> Option<(u32, RecordingKey)> {
        if let Some(kr) = &self.keyring {
            let g = kr.lock().unwrap_or_else(|p| p.into_inner());
            let (ep, k) = g.current();
            return Some((ep, k.clone()));
        }
        self.key.as_ref().map(|k| (0, k.clone()))
    }

    /// Make sure the store directory exists on an allowed device.
    fn ensure_store(&self) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let Some(guard) = self.guard_dev else { return fs::create_dir_all(&self.dir) };
        if let Ok(m) = fs::metadata(&self.dir) {
            return if m.dev() == guard { Err(io::Error::other("store is on the root filesystem (card not mounted?)")) } else { Ok(()) };
        }
        // Create it only if its parent is on another filesystem (the mounted card).
        let parent = self.dir.parent().ok_or_else(|| io::Error::other("store has no parent"))?;
        match fs::metadata(parent) {
            Ok(m) if m.dev() != guard => fs::create_dir(&self.dir),
            Ok(_) => Err(io::Error::other(format!("{} is not mounted", parent.display()))),
            Err(e) => Err(e),
        }
    }
}

#[derive(Debug, Default)]
pub struct RecorderStats {
    pub segments: AtomicU32,
    pub frames: AtomicU32,
    /// Media bytes written, in KiB.
    pub kib: AtomicU32,
    pub dropped: AtomicU32,
    pub write_errors: AtomicU32,
    pub deleted: AtomicU32,
    pub events: AtomicU32,
    pub thumbs: AtomicU32,
}

enum Msg {
    Frame(MediaFrame),
    Event(MotionBookmark),
    Thumb { wall_ms: u64, flags: u8, jpeg: Vec<u8> },
    SetPolicy(RetentionPolicy),
    SetCloudActive(bool),
    CloudState { start_ms: u64, state: CloudState },
    SetPinned { start_ms: u64, pinned: bool },
}

/// Maximum capacity of a recycled frame buffer (prevents an outlier IDR from
/// permanently pinning a huge allocation in the pool).
const MAX_RECYCLE_CAP: usize = 256 * 1024;

pub struct Recorder {
    tx: Option<SyncSender<Msg>>,
    /// Recycled `Vec<u8>` buffers returned by the recorder thread after writing,
    /// eliminating ~80 heap malloc/free cycles per second on the media loop.
    pool: Receiver<Vec<u8>>,
    stats: Arc<RecorderStats>,
    /// Completed segments cached in memory (oldest first), updated on rotation
    /// and retention so neither rotation nor `ListRecordings` rescans the card.
    segments: Arc<Mutex<Option<Vec<TrackedSegment>>>>,
    /// True while recording into the tmpfs RAM spool (no SD card mounted, cloud active).
    using_spool: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Recorder {
    pub fn spawn(cfg: RecorderConfig) -> std::io::Result<Recorder> {
        match cfg.ensure_store() {
            Ok(()) => {
                store::recover_partials(&cfg.dir);
            }
            Err(e) if cfg.guard_dev.is_some() => log::warn!("recorder: {}: {e}; waiting for it", cfg.dir.display()),
            Err(e) => return Err(e),
        }
        // ~6.4 s of 30 fps video + 50 fps audio headroom for SD card flash GC pauses.
        let (tx, rx) = sync_channel(512);
        let (pool_tx, pool) = sync_channel(8);
        let stats = Arc::new(RecorderStats::default());
        let segments = Arc::new(Mutex::new(None));
        let using_spool = Arc::new(AtomicBool::new(false));
        let s = stats.clone();
        let segs_shared = segments.clone();
        let spool_flag = using_spool.clone();
        let thread = std::thread::Builder::new().name("recorder".into()).spawn(move || {
            if let Some(hook) = cfg.on_thread_start {
                hook();
            }
            run(rx, pool_tx, cfg, s, segs_shared, spool_flag)
        })?;
        Ok(Recorder { tx: Some(tx), pool, stats, segments, using_spool, thread: Some(thread) })
    }

    /// True while recording into the transient tmpfs RAM spool (no SD card mounted).
    pub fn is_using_spool(&self) -> bool {
        self.using_spool.load(Relaxed)
    }

    /// Borrow a recycled buffer from the pool (or allocate one) filled with `data`.
    pub fn buf_from_slice(&self, data: &[u8]) -> Vec<u8> {
        let mut v = self.pool.try_recv().unwrap_or_else(|_| Vec::with_capacity(data.len()));
        v.clear();
        v.extend_from_slice(data);
        v
    }

    /// Snapshot of completed segments from the recorder's in-memory cache
    /// (`None` if the store hasn't been scanned yet or is unmounted).
    pub fn cached_segments(&self) -> Option<Vec<Segment>> {
        self.segments
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|v| v.iter().map(|t| t.seg.clone()).collect())
    }

    /// Snapshot of completed segments with their smart retention annotations.
    pub fn tracked_segments(&self) -> Option<Vec<TrackedSegment>> {
        self.segments.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Local storage breakdown across cached segments.
    pub fn storage_breakdown(&self) -> StorageBreakdown {
        self.segments
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|v| StorageBreakdown::from_items(v))
            .unwrap_or_default()
    }

    /// Update the retention policy live without restarting the recorder.
    pub fn set_policy(&self, policy: RetentionPolicy) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::SetPolicy(policy));
        }
    }

    /// Notify the recorder whether cloud backup is active.
    pub fn set_cloud_active(&self, active: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::SetCloudActive(active));
        }
    }

    /// Update a segment's cloud sync state (shield queued, demote uploaded).
    pub fn mark_cloud_state(&self, start_ms: u64, state: CloudState) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::CloudState { start_ms, state });
        }
    }

    /// Pin or unpin a segment so smart retention keeps it protected.
    pub fn set_pinned(&self, start_ms: u64, pinned: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::SetPinned { start_ms, pinned });
        }
    }

    /// Hand a frame to the recorder. Never blocks: if the recorder is behind,
    /// the frame is dropped and counted.
    pub fn send(&self, frame: MediaFrame) {
        if let Some(tx) = &self.tx {
            if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = tx.try_send(Msg::Frame(frame)) {
                self.stats.dropped.fetch_add(1, Relaxed);
            }
        }
    }

    pub fn bookmark(&self, ev: MotionBookmark) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::Event(ev));
        }
    }

    /// A thumbnail of the scene now (a JPEG; `flags` from thumbs.rs), kept
    /// with the segment being written. Dropped if no segment is open (the
    /// recorder is waiting for a card or a keyframe) or the recorder is behind.
    pub fn thumbnail(&self, wall_ms: u64, flags: u8, jpeg: Vec<u8>) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(Msg::Thumb { wall_ms, flags, jpeg });
        }
    }

    pub fn stats(&self) -> &RecorderStats {
        &self.stats
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        drop(self.tx.take()); // closes the channel → thread finalizes and exits
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Open {
    writer: Writer<File>,
    part: PathBuf,
    start_ms: u64,
    first_pts: u64,
    /// Seal key `(epoch, key)` captured when the segment opened (reused by its `.wbthm`).
    seal_key: Option<(u32, RecordingKey)>,
    /// This segment's thumbnails, created with the first one.
    thumbs: Option<ThumbWriter>,
}

/// Rewrite `events.jsonl` after at least this many retired segments instead of
/// every single minute once the card is full.
const PRUNE_EVERY_DELETIONS: usize = 15;

struct SegCache {
    segs: Vec<TrackedSegment>,
    total_bytes: u64,
    deletions_since_prune: usize,
    needs_prune: bool,
    /// Recent bookmarks kept in memory so newly closed segments inherit motion
    /// events that ended just before rotation.
    recent_events: Vec<MotionBookmark>,
}

impl SegCache {
    fn load(dir: &Path, policy: &RetentionPolicy) -> Self {
        let raw = store::list_segments(dir);
        let events = store::list_events(dir);
        let uploaded = store::load_cloud_uploaded(dir);
        let pins = store::load_pins(dir);
        let mut segs = classify_segments(&raw, &events, policy);
        for it in &mut segs {
            if uploaded.contains(&it.seg.start_ms) {
                it.cloud = CloudState::Uploaded;
            }
            if pins.contains(&it.seg.start_ms) {
                it.pinned = true;
            }
        }
        let total_bytes = segs.iter().map(|s| s.seg.bytes).sum();
        let keep_tail = events.len().saturating_sub(32);
        Self {
            segs,
            total_bytes,
            deletions_since_prune: 0,
            needs_prune: false,
            recent_events: events[keep_tail..].to_vec(),
        }
    }

    fn push(&mut self, s: Segment, policy: &RetentionPolicy, cloud_active: bool) {
        self.total_bytes = self.total_bytes.saturating_add(s.bytes);
        let mut tracked = TrackedSegment::new(s);
        if cloud_active {
            tracked.cloud = CloudState::Queued;
        }
        self.segs.push(tracked);
        // Apply recent bookmarks (covers events that ended while this segment was open).
        for ev in &self.recent_events {
            apply_event(&mut self.segs, ev, policy);
        }
    }

    fn note_event(&mut self, ev: MotionBookmark, policy: &RetentionPolicy) {
        apply_event(&mut self.segs, &ev, policy);
        self.recent_events.push(ev);
        if self.recent_events.len() > 64 {
            let drain = self.recent_events.len() - 32;
            self.recent_events.drain(..drain);
        }
    }

    fn mark_cloud(&mut self, dir: &Path, start_ms: u64, state: CloudState, delete_on_upload: bool) -> bool {
        if let Ok(idx) = self.segs.binary_search_by_key(&start_ms, |t| t.seg.start_ms) {
            if delete_on_upload && state == CloudState::Uploaded {
                let seg = self.segs.remove(idx).seg;
                self.total_bytes = self.total_bytes.saturating_sub(seg.bytes);
                let _ = store::remove_segment(dir, &seg);
                let kept: Vec<Segment> = self.segs.iter().map(|t| t.seg.clone()).collect();
                store::prune_events_for_segments(dir, &kept);
                return true;
            }
            self.segs[idx].cloud = state;
            if state == CloudState::Uploaded {
                let _ = store::append_cloud_uploaded(dir, start_ms);
            }
        }
        false
    }

    fn set_pinned(&mut self, dir: &Path, start_ms: u64, pinned: bool) {
        if let Ok(idx) = self.segs.binary_search_by_key(&start_ms, |t| t.seg.start_ms) {
            self.segs[idx].pinned = pinned;
            let pins = self.segs.iter().filter(|t| t.pinned).map(|t| t.seg.start_ms).collect();
            let _ = store::save_pins(dir, &pins);
        }
    }

    fn reclassify(&mut self, dir: &Path, policy: &RetentionPolicy) {
        let raw: Vec<Segment> = self.segs.iter().map(|t| t.seg.clone()).collect();
        let events = store::list_events(dir);
        let mut next = classify_segments(&raw, &events, policy);
        for (n, old) in next.iter_mut().zip(&self.segs) {
            n.cloud = old.cloud;
            n.pinned = old.pinned;
        }
        self.segs = next;
    }

    fn make_room(
        &mut self,
        dir: &Path,
        max_bytes: u64,
        min_free: u64,
        free_bytes: Option<fn(&Path) -> Option<u64>>,
        cloud_active: bool,
        policy: &RetentionPolicy,
    ) -> usize {
        if self.segs.is_empty() {
            return 0;
        }
        let mut deleted = 0;
        let now = now_ms();
        // Repeat up to 3 passes in case cluster rounding means statvfs needs a bit more freed.
        for _ in 0..3 {
            let free = free_bytes.and_then(|f| f(dir));
            let victims = pick_evictions(&self.segs, max_bytes, min_free, free, now, cloud_active, policy);
            if victims.is_empty() {
                break;
            }
            let mut removed = vec![false; self.segs.len()];
            let mut pass_deleted = 0;
            for idx in victims {
                if store::remove_segment(dir, &self.segs[idx].seg) {
                    self.total_bytes = self.total_bytes.saturating_sub(self.segs[idx].seg.bytes);
                    removed[idx] = true;
                    deleted += 1;
                    pass_deleted += 1;
                    self.deletions_since_prune += 1;
                    self.needs_prune = true;
                }
            }
            if pass_deleted == 0 {
                break;
            }
            let mut i = 0;
            self.segs.retain(|_| {
                let keep = !removed[i];
                i += 1;
                keep
            });
            if free_bytes.is_none() || self.segs.is_empty() {
                break;
            }
        }
        if self.deletions_since_prune >= PRUNE_EVERY_DELETIONS {
            self.flush_prune(dir);
        }
        deleted
    }

    fn flush_prune(&mut self, dir: &Path) {
        if self.needs_prune {
            let kept: Vec<Segment> = self.segs.iter().map(|t| t.seg.clone()).collect();
            store::prune_events_for_segments(dir, &kept);
            store::prune_cloud_uploaded(dir, &kept);
            self.deletions_since_prune = 0;
            self.needs_prune = false;
        }
    }

    fn publish(&self, shared: &Arc<Mutex<Option<Vec<TrackedSegment>>>>) {
        *shared.lock().unwrap_or_else(|p| p.into_inner()) = Some(self.segs.clone());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveStore {
    None,
    Sd,
    Spool,
}

fn spool_policy(base: &RetentionPolicy) -> RetentionPolicy {
    // Inside the small RAM spool, never pin a multi-hour hot window: keep
    // highest-value (person/pet/vehicle/motion) chunks if Wi-Fi drops.
    RetentionPolicy {
        hot_window_hours: 0,
        hot_reserve_pct: 0,
        ..base.clone()
    }
}

fn run(
    rx: Receiver<Msg>,
    pool_tx: SyncSender<Vec<u8>>,
    mut cfg: RecorderConfig,
    stats: Arc<RecorderStats>,
    shared_segs: Arc<Mutex<Option<Vec<TrackedSegment>>>>,
    using_spool: Arc<AtomicBool>,
) {
    let budget = if cfg.max_bytes == u64::MAX { "whole filesystem".to_string() } else { format!("{} MB", cfg.max_bytes >> 20) };
    log::info!(
        "recorder: {}s segments in {} (budget {budget}, keep {} MB free, smart_retention={})",
        cfg.segment.as_secs(),
        cfg.dir.display(),
        cfg.min_free_bytes >> 20,
        cfg.retention.smart
    );
    let mut seg: Option<Open> = None;
    let mut cache: Option<SegCache> = None;
    let mut active_store = ActiveStore::None;
    let mut active_dir = cfg.dir.clone();

    if cfg.ensure_store().is_ok() {
        let c = SegCache::load(&cfg.dir, &cfg.retention);
        c.publish(&shared_segs);
        cache = Some(c);
        active_store = ActiveStore::Sd;
        active_dir = cfg.dir.clone();
    } else if cfg.cloud_active {
        if let Ok(sp) = cfg.ensure_spool() {
            let sp_dir = sp.dir.clone();
            store::recover_partials(&sp_dir);
            let c = SegCache::load(&sp_dir, &spool_policy(&cfg.retention));
            c.publish(&shared_segs);
            cache = Some(c);
            active_store = ActiveStore::Spool;
            active_dir = sp_dir;
            using_spool.store(true, Relaxed);
            log::info!(
                "recorder: no SD card; using {}s RAM spool in {} (cap {} MB, keep {} MB free)",
                sp.segment.as_secs(),
                sp.dir.display(),
                sp.max_bytes >> 20,
                sp.min_free_bytes >> 20,
            );
        }
    }

    let mut healthy = true;
    while let Ok(msg) = rx.recv() {
        let f = match msg {
            Msg::Frame(f) => f,
            Msg::Event(ev) => {
                if active_store != ActiveStore::None {
                    match store::append_event(&active_dir, &ev) {
                        Ok(()) => {
                            stats.events.fetch_add(1, Relaxed);
                            if let Some(c) = cache.as_mut() {
                                c.note_event(ev, &cfg.retention);
                                c.publish(&shared_segs);
                            }
                        }
                        Err(e) => {
                            warn_rate_limited(&stats, format_args!("bookmark: {e}"));
                            stats.write_errors.fetch_add(1, Relaxed);
                        }
                    }
                }
                continue;
            }
            Msg::Thumb { wall_ms, flags, jpeg } => {
                if let Some(s) = seg.as_mut() {
                    match add_thumb(s, wall_ms, flags, &jpeg) {
                        Ok(()) => stats.thumbs.fetch_add(1, Relaxed),
                        Err(e) => {
                            warn_rate_limited(&stats, format_args!("thumbnail: {e}"));
                            stats.write_errors.fetch_add(1, Relaxed)
                        }
                    };
                }
                continue;
            }
            Msg::SetPolicy(policy) => {
                cfg.retention = policy;
                if let Some(c) = cache.as_mut() {
                    let eff = if active_store == ActiveStore::Spool { spool_policy(&cfg.retention) } else { cfg.retention.clone() };
                    c.reclassify(&active_dir, &eff);
                    c.publish(&shared_segs);
                }
                continue;
            }
            Msg::SetCloudActive(active) => {
                let was = cfg.cloud_active;
                cfg.cloud_active = active;
                // Turning cloud off while in RAM spool: stop spooling and free RAM.
                if was && !active && active_store == ActiveStore::Spool {
                    if let Some(s) = seg.take() {
                        if let Some(done) = close(s, &stats) {
                            let _ = store::remove_segment(&active_dir, &done);
                        }
                    }
                    if let Some(c) = cache.take() {
                        for it in &c.segs {
                            let _ = store::remove_segment(&active_dir, &it.seg);
                        }
                        store::prune_events_for_segments(&active_dir, &[]);
                    }
                    active_store = ActiveStore::None;
                    using_spool.store(false, Relaxed);
                    *shared_segs.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    log::info!("recorder: cloud backup disabled; cleared RAM spool");
                }
                continue;
            }
            Msg::CloudState { start_ms, state } => {
                if let Some(c) = cache.as_mut() {
                    let delete_on_upload = active_store == ActiveStore::Spool;
                    c.mark_cloud(&active_dir, start_ms, state, delete_on_upload);
                    c.publish(&shared_segs);
                }
                continue;
            }
            Msg::SetPinned { start_ms, pinned } => {
                if let Some(c) = cache.as_mut() {
                    c.set_pinned(&active_dir, start_ms, pinned);
                    c.publish(&shared_segs);
                }
                continue;
            }
        };
        let seg_us = match active_store {
            ActiveStore::Spool => cfg.spool.as_ref().map_or(cfg.segment, |s| s.segment).as_micros() as u64,
            _ => cfg.segment.as_micros() as u64,
        };
        let keyframe = f.kind == FrameKind::Video && f.keyframe;
        if keyframe && seg.as_ref().is_none_or(|s| f.pts_us.saturating_sub(s.first_pts) >= seg_us) {
            if let Some(s) = seg.take() {
                if let Some(done) = close(s, &stats) {
                    if let Some(tx) = &cfg.on_segment_closed {
                        let _ = tx.try_send(done.clone());
                    }
                    if let Some(c) = cache.as_mut() {
                        let eff = if active_store == ActiveStore::Spool { spool_policy(&cfg.retention) } else { cfg.retention.clone() };
                        c.push(done, &eff, cfg.cloud_active);
                    }
                }
            }
            // Choose target store: prefer SD card; fall back to tmpfs RAM spool when cloud is enabled.
            let target = match cfg.ensure_store() {
                Ok(()) => Ok((ActiveStore::Sd, cfg.dir.clone(), cfg.max_bytes, cfg.min_free_bytes)),
                Err(sd_err) => {
                    if cfg.cloud_active {
                        match cfg.ensure_spool() {
                            Ok(sp) => Ok((ActiveStore::Spool, sp.dir.clone(), sp.max_bytes, sp.min_free_bytes)),
                            Err(_) => Err(sd_err),
                        }
                    } else {
                        Err(sd_err)
                    }
                }
            };
            seg = match target.and_then(|(next_store, next_dir, max_bytes, min_free)| {
                if next_store != active_store {
                    if next_store == ActiveStore::Spool {
                        log::info!(
                            "recorder: no SD card; switching to {}s RAM spool in {} (cap {} MB)",
                            cfg.spool.as_ref().map_or(15, |s| s.segment.as_secs()),
                            next_dir.display(),
                            max_bytes >> 20,
                        );
                    } else if active_store == ActiveStore::Spool {
                        log::info!("recorder: SD card mounted; switching back from RAM spool to {}", next_dir.display());
                    }
                    active_store = next_store;
                    active_dir = next_dir.clone();
                    using_spool.store(next_store == ActiveStore::Spool, Relaxed);
                    cache = None;
                }
                let eff_policy = if next_store == ActiveStore::Spool { spool_policy(&cfg.retention) } else { cfg.retention.clone() };
                let c = cache.get_or_insert_with(|| SegCache::load(&next_dir, &eff_policy));
                let deleted = c.make_room(&next_dir, max_bytes, min_free, cfg.free_bytes, cfg.cloud_active, &eff_policy);
                stats.deleted.fetch_add(deleted as u32, Relaxed);
                c.publish(&shared_segs);
                open_in(&next_dir, &cfg, f.pts_us)
            }) {
                Ok(s) => {
                    if stats.write_errors.load(Relaxed) > 0 && !healthy {
                        log::info!("recorder: writing again");
                    }
                    healthy = true;
                    stats.segments.fetch_add(1, Relaxed);
                    Some(s)
                }
                Err(e) => {
                    healthy = false;
                    active_store = ActiveStore::None;
                    using_spool.store(false, Relaxed);
                    cache = None;
                    *shared_segs.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    warn_rate_limited(&stats, format_args!("open segment in {}: {e}", cfg.dir.display()));
                    stats.write_errors.fetch_add(1, Relaxed);
                    None
                }
            };
        }
        // Frames before the first keyframe are dropped: segments start decodable.
        if let Some(s) = seg.as_mut() {
            let payload_len = f.data.len() as u32;
            match s.writer.write_owned(f) {
                Ok(mut buf) => {
                    stats.frames.fetch_add(1, Relaxed);
                    stats.kib.fetch_add(payload_len.div_ceil(1024), Relaxed);
                    if buf.capacity() <= MAX_RECYCLE_CAP {
                        buf.clear();
                        let _ = pool_tx.try_send(buf);
                    }
                }
                Err(e) => {
                    healthy = false;
                    cache = None;
                    *shared_segs.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    warn_rate_limited(&stats, format_args!("write: {e}"));
                    stats.write_errors.fetch_add(1, Relaxed);
                    // Abandon (keeping what reached the card); a fresh segment opens on the next keyframe.
                    if let Some(s) = seg.take() {
                        close(s, &stats);
                    }
                }
            }
        }
    }
    if let Some(s) = seg.take() {
        if let Some(done) = close(s, &stats) {
            if let Some(tx) = &cfg.on_segment_closed {
                let _ = tx.try_send(done.clone());
            }
            if let Some(c) = cache.as_mut() {
                let eff = if active_store == ActiveStore::Spool { spool_policy(&cfg.retention) } else { cfg.retention.clone() };
                c.push(done, &eff, cfg.cloud_active);
                c.publish(&shared_segs);
            }
        }
    }
    if let Some(c) = cache.as_mut() {
        c.flush_prune(&active_dir);
    }
    log::info!("recorder: stopped");
}

/// Log the 1st, 2nd, 4th, 8th… error so a pulled card cannot flood the log.
fn warn_rate_limited(stats: &RecorderStats, msg: std::fmt::Arguments<'_>) {
    let n = stats.write_errors.load(Relaxed) + 1;
    if n.is_power_of_two() {
        log::warn!("recorder: {msg} (error #{n})");
    }
}

fn open_in(store_dir: &Path, cfg: &RecorderConfig, first_pts: u64) -> std::io::Result<Open> {
    let start_ms = now_ms();
    // The hour bucket is created inside the (already checked) store directory.
    let bucket = store::bucket_dir(store_dir, start_ms);
    fs::create_dir_all(&bucket)?;
    let part = bucket.join(format!("{start_ms}.wbrec.part"));
    let file = File::create(&part)?;
    let header = Header { h265: cfg.h265, width: cfg.width, height: cfg.height, start_wall_ms: start_ms };
    let seal_key = cfg.current_seal_key();
    let writer = Writer::new_sealed_epoch(file, &header, seal_key.as_ref().map(|(e, k)| (*e, k)))?;
    Ok(Open { writer, part, start_ms, first_pts, seal_key, thumbs: None })
}

fn add_thumb(s: &mut Open, wall_ms: u64, flags: u8, jpeg: &[u8]) -> io::Result<()> {
    if s.thumbs.is_none() {
        let dir = s.part.parent().ok_or_else(|| io::Error::other("segment has no directory"))?;
        s.thumbs = Some(ThumbWriter::create_epoch(
            &thumbs_path(dir, s.start_ms),
            s.seal_key.as_ref().map(|(e, k)| (*e, k)),
        )?);
    }
    s.thumbs.as_mut().expect("just made").append(wall_ms, flags, jpeg)
}

fn close(s: Open, stats: &RecorderStats) -> Option<Segment> {
    let bytes = s.writer.bytes;
    // Index first: a crash before the rename leaves a .part, which recovery
    // salvages; an index without its segment is harmless (and retired with it).
    if let Some(dir) = s.part.parent() {
        if let Err(e) = crate::container::write_index(&store::index_path(dir, s.start_ms), s.writer.keyframes()) {
            log::warn!("recorder: index: {e}");
        }
    }
    match s.writer.finish() {
        Ok(file) => {
            let _ = file.sync_data();
        }
        Err(e) => {
            log::warn!("recorder: flush: {e}");
            stats.write_errors.fetch_add(1, Relaxed);
        }
    }
    let end_ms = now_ms().max(s.start_ms + 1);
    let done = s.part.with_file_name(format!("{}-{end_ms}.wbrec", s.start_ms));
    match fs::rename(&s.part, &done) {
        Ok(()) => Some(Segment { start_ms: s.start_ms, end_ms, bytes, path: done }),
        Err(e) => {
            log::warn!("recorder: finalize {}: {e}", s.part.display());
            None
        }
    }
}
