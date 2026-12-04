//! The recorder thread. The live loop calls [`Recorder::send`] (never
//! blocks); the thread writes rolling segments that each start on a video
//! keyframe, enforces the byte budget, and appends motion bookmarks and
//! thumbnails (each segment's in its own `.wbthm`, see thumbs.rs).
//! Dropping the [`Recorder`] closes the current segment cleanly and joins.
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
// MIPS32 has no 64-bit atomics: counters are u32 (bytes in KiB).
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::container::{Header, RecordingKey, Writer};
use crate::store::{self, MotionBookmark, Segment};
use crate::thumbs::{thumbs_path, ThumbWriter};
use crate::{now_ms, FrameKind, MediaFrame};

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
    /// Optional hook invoked once at the start of the recorder thread (e.g. to
    /// lower thread priority on a single-core camera).
    pub on_thread_start: Option<fn()>,
}

impl RecorderConfig {
    /// Defaults for a store directory: no free-space floor, no device guard.
    pub fn new(dir: PathBuf, segment: Duration, max_bytes: u64) -> Self {
        Self { dir, segment, max_bytes, min_free_bytes: 0, free_bytes: None, guard_dev: None, h265: false, width: 1920, height: 1080, key: None, on_thread_start: None }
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
    segments: Arc<Mutex<Option<Vec<Segment>>>>,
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
        let s = stats.clone();
        let segs_shared = segments.clone();
        let thread = std::thread::Builder::new().name("recorder".into()).spawn(move || {
            if let Some(hook) = cfg.on_thread_start {
                hook();
            }
            run(rx, pool_tx, cfg, s, segs_shared)
        })?;
        Ok(Recorder { tx: Some(tx), pool, stats, segments, thread: Some(thread) })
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
        self.segments.lock().unwrap_or_else(|p| p.into_inner()).clone()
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
    /// This segment's thumbnails, created with the first one.
    thumbs: Option<ThumbWriter>,
}

/// Rewrite `events.jsonl` after at least this many retired segments instead of
/// every single minute once the card is full.
const PRUNE_EVERY_DELETIONS: usize = 15;

struct SegCache {
    segs: VecDeque<Segment>,
    total_bytes: u64,
    pending_prune_cutoff: Option<u64>,
    deletions_since_prune: usize,
}

impl SegCache {
    fn load(dir: &Path) -> Self {
        let v = store::list_segments(dir);
        let total_bytes = v.iter().map(|s| s.bytes).sum();
        Self { segs: v.into(), total_bytes, pending_prune_cutoff: None, deletions_since_prune: 0 }
    }

    fn push(&mut self, s: Segment) {
        self.total_bytes = self.total_bytes.saturating_add(s.bytes);
        self.segs.push_back(s);
    }

    fn make_room(&mut self, dir: &Path, max_bytes: u64, min_free: u64, free_bytes: Option<fn(&Path) -> Option<u64>>) -> usize {
        let mut deleted = 0;
        let mut free = free_bytes.and_then(|f| f(dir));
        while !self.segs.is_empty() {
            if self.total_bytes <= max_bytes && free.is_none_or(|f| f >= min_free) {
                break;
            }
            let s = self.segs.pop_front().expect("front");
            self.total_bytes = self.total_bytes.saturating_sub(s.bytes);
            if store::remove_segment(dir, &s) {
                deleted += 1;
                self.deletions_since_prune += 1;
                self.pending_prune_cutoff = Some(s.end_ms);
                free = free.map(|f| free_bytes.and_then(|g| g(dir)).unwrap_or(f + s.bytes));
            }
        }
        if self.deletions_since_prune >= PRUNE_EVERY_DELETIONS {
            self.flush_prune(dir);
        }
        deleted
    }

    fn flush_prune(&mut self, dir: &Path) {
        if let Some(cutoff) = self.pending_prune_cutoff.take() {
            store::prune_events(dir, cutoff);
            self.deletions_since_prune = 0;
        }
    }

    fn publish(&self, shared: &Arc<Mutex<Option<Vec<Segment>>>>) {
        let snapshot: Vec<Segment> = self.segs.iter().cloned().collect();
        *shared.lock().unwrap_or_else(|p| p.into_inner()) = Some(snapshot);
    }
}

fn run(
    rx: Receiver<Msg>,
    pool_tx: SyncSender<Vec<u8>>,
    cfg: RecorderConfig,
    stats: Arc<RecorderStats>,
    shared_segs: Arc<Mutex<Option<Vec<Segment>>>>,
) {
    let budget = if cfg.max_bytes == u64::MAX { "whole filesystem".to_string() } else { format!("{} MB", cfg.max_bytes >> 20) };
    log::info!(
        "recorder: {}s segments in {} (budget {budget}, keep {} MB free)",
        cfg.segment.as_secs(),
        cfg.dir.display(),
        cfg.min_free_bytes >> 20
    );
    let mut seg: Option<Open> = None;
    let mut cache: Option<SegCache> = None;
    if cfg.ensure_store().is_ok() {
        let c = SegCache::load(&cfg.dir);
        c.publish(&shared_segs);
        cache = Some(c);
    }
    let seg_us = cfg.segment.as_micros() as u64;
    let mut healthy = true;
    while let Ok(msg) = rx.recv() {
        let f = match msg {
            Msg::Frame(f) => f,
            Msg::Event(ev) => {
                match store::append_event(&cfg.dir, &ev) {
                    Ok(()) => stats.events.fetch_add(1, Relaxed),
                    Err(e) => {
                        warn_rate_limited(&stats, format_args!("bookmark: {e}"));
                        stats.write_errors.fetch_add(1, Relaxed)
                    }
                };
                continue;
            }
            Msg::Thumb { wall_ms, flags, jpeg } => {
                if let Some(s) = seg.as_mut() {
                    match add_thumb(s, &cfg, wall_ms, flags, &jpeg) {
                        Ok(()) => stats.thumbs.fetch_add(1, Relaxed),
                        Err(e) => {
                            warn_rate_limited(&stats, format_args!("thumbnail: {e}"));
                            stats.write_errors.fetch_add(1, Relaxed)
                        }
                    };
                }
                continue;
            }
        };
        let keyframe = f.kind == FrameKind::Video && f.keyframe;
        if keyframe && seg.as_ref().is_none_or(|s| f.pts_us.saturating_sub(s.first_pts) >= seg_us) {
            if let Some(s) = seg.take() {
                if let Some(done) = close(s, &stats) {
                    if let Some(c) = cache.as_mut() {
                        c.push(done);
                    }
                }
            }
            seg = match cfg.ensure_store().and_then(|()| {
                let c = cache.get_or_insert_with(|| SegCache::load(&cfg.dir));
                let deleted = c.make_room(&cfg.dir, cfg.max_bytes, cfg.min_free_bytes, cfg.free_bytes);
                stats.deleted.fetch_add(deleted as u32, Relaxed);
                c.publish(&shared_segs);
                open(&cfg, f.pts_us)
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
            if let Some(c) = cache.as_mut() {
                c.push(done);
                c.publish(&shared_segs);
            }
        }
    }
    if let Some(c) = cache.as_mut() {
        c.flush_prune(&cfg.dir);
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

fn open(cfg: &RecorderConfig, first_pts: u64) -> std::io::Result<Open> {
    let start_ms = now_ms();
    // The hour bucket is created inside the (already checked) store directory.
    let bucket = store::bucket_dir(&cfg.dir, start_ms);
    fs::create_dir_all(&bucket)?;
    let part = bucket.join(format!("{start_ms}.wbrec.part"));
    let file = File::create(&part)?;
    let header = Header { h265: cfg.h265, width: cfg.width, height: cfg.height, start_wall_ms: start_ms };
    Ok(Open { writer: Writer::new_sealed(file, &header, cfg.key.as_ref())?, part, start_ms, first_pts, thumbs: None })
}

fn add_thumb(s: &mut Open, cfg: &RecorderConfig, wall_ms: u64, flags: u8, jpeg: &[u8]) -> io::Result<()> {
    if s.thumbs.is_none() {
        let dir = s.part.parent().ok_or_else(|| io::Error::other("segment has no directory"))?;
        s.thumbs = Some(ThumbWriter::create(&thumbs_path(dir, s.start_ms), cfg.key.as_ref())?);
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
