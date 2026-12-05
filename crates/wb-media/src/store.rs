//! The on-disk store: `<start_ms>-<end_ms>.wbrec` segments (`.part` while
//! open), each with a `<start_ms>.wbidx` keyframe index, in one subdirectory
//! per hour (`<start_ms / 3_600_000>/`), plus `events.jsonl` motion bookmarks
//! at the top, and a `<start_ms>.wbthm` of thumbnails (thumbs.rs) beside
//! each segment. Hour buckets keep every directory far below the camera's exFAT
//! limit of 1023 files per directory (a flat store stopped recording after
//! ~17 h of 60 s segments). Segments at the top level (the old flat layout)
//! are still listed, played and retired.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Segment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub bytes: u64,
    #[serde(skip)]
    pub path: PathBuf,
}

/// Length of one store subdirectory (hour bucket).
pub const BUCKET_MS: u64 = 3_600_000;

/// The subdirectory a segment starting at `start_ms` belongs in.
pub fn bucket_dir(dir: &Path, start_ms: u64) -> PathBuf {
    dir.join((start_ms / BUCKET_MS).to_string())
}

/// The keyframe index beside a segment that starts at `start_ms`.
pub fn index_path(seg_dir: &Path, start_ms: u64) -> PathBuf {
    seg_dir.join(format!("{start_ms}.wbidx"))
}

/// The store directory itself (old flat layout) and every hour bucket in it.
fn segment_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![dir.to_path_buf()];
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let is_bucket = e.file_name().to_str().is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if is_bucket && e.file_type().is_ok_and(|t| t.is_dir()) {
            dirs.push(e.path());
        }
    }
    dirs
}

/// Completed segments, oldest first.
pub fn list_segments(dir: &Path) -> Vec<Segment> {
    let mut out = Vec::new();
    for e in segment_dirs(dir).iter().flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten()) {
        let path = e.path();
        let Some(stem) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".wbrec")) else {
            continue;
        };
        let Some((a, b)) = stem.split_once('-') else { continue };
        if let (Ok(start_ms), Ok(end_ms)) = (a.parse(), b.parse()) {
            let bytes = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(Segment { start_ms, end_ms, bytes, path });
        }
    }
    out.sort_by_key(|s| s.start_ms);
    out
}

/// A motion event bookmark over the continuous recording (wall ms).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotionBookmark {
    pub start: u64,
    pub end: u64,
    pub peak: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

pub fn append_event(dir: &Path, ev: &MotionBookmark) -> std::io::Result<()> {
    let mut f = fs::OpenOptions::new().create(true).append(true).open(dir.join("events.jsonl"))?;
    writeln!(f, "{}", serde_json::to_string(ev).map_err(std::io::Error::other)?)
}

/// Bookmarks, oldest first; malformed lines are skipped.
pub fn list_events(dir: &Path) -> Vec<MotionBookmark> {
    fs::read_to_string(dir.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Drop bookmarks that end before `cutoff_ms` (called after retention).
pub fn prune_events(dir: &Path, cutoff_ms: u64) {
    let kept: Vec<_> = list_events(dir).into_iter().filter(|e| e.end >= cutoff_ms).collect();
    let body: String = kept.iter().filter_map(|e| serde_json::to_string(e).ok()).map(|l| l + "\n").collect();
    let tmp = dir.join("events.jsonl.tmp");
    if fs::write(&tmp, body).is_ok() {
        let _ = fs::rename(tmp, dir.join("events.jsonl"));
    }
}

/// Write a keyframe index for every completed segment that has none (the old
/// flat layout, salvaged segments). One header scan per segment (~1.5 s for a
/// 20 MB segment on the camera's card): run it off the media loop and the
/// recorder thread. Returns how many indexes were written.
pub fn build_missing_indexes(dir: &Path) -> usize {
    let mut built = 0;
    for seg in list_segments(dir) {
        let Some(parent) = seg.path.parent() else { continue };
        let index = index_path(parent, seg.start_ms);
        if index.exists() {
            continue;
        }
        let Ok(keyframes) = crate::container::Reader::open(&seg.path).and_then(|mut r| r.keyframe_offsets()) else { continue };
        if keyframes.is_empty() || crate::container::write_index(&index, &keyframes).is_err() {
            continue;
        }
        // Retention may have deleted the segment meanwhile: don't leave an orphan.
        if !seg.path.exists() {
            let _ = fs::remove_file(&index);
            continue;
        }
        built += 1;
    }
    built
}

/// Delete a segment, its index and its thumbnails; drop its hour bucket once empty.
pub fn remove_segment(dir: &Path, s: &Segment) -> bool {
    if fs::remove_file(&s.path).is_err() {
        return false;
    }
    if let Some(parent) = s.path.parent() {
        let _ = fs::remove_file(index_path(parent, s.start_ms));
        let _ = fs::remove_file(crate::thumbs::thumbs_path(parent, s.start_ms));
        if parent != dir {
            let _ = fs::remove_dir(parent); // fails (and is ignored) while not empty
        }
    }
    true
}

/// Finish `.part` segments left by a crash or power cut mid-segment: the
/// container is append-only, so everything up to the torn tail is playable.
/// The end time comes from the last frame's pts. Empty or unreadable partials
/// are removed. Returns how many were salvaged.
pub fn recover_partials(dir: &Path) -> usize {
    let mut salvaged = 0;
    for e in segment_dirs(dir).iter().flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten()) {
        let path = e.path();
        let Some(start_ms) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".wbrec.part"))
            .and_then(|n| n.parse::<u64>().ok())
        else {
            continue;
        };
        let span = crate::container::Reader::open(&path).and_then(|mut r| r.pts_span()).ok().flatten();
        match span {
            Some((first, last)) => {
                let end_ms = start_ms + ((last - first) / 1000).max(1);
                let done = path.with_file_name(format!("{start_ms}-{end_ms}.wbrec"));
                if fs::rename(&path, &done).is_ok() {
                    log::info!("store: salvaged {} ({} s)", done.display(), (end_ms - start_ms) / 1000);
                    salvaged += 1;
                }
            }
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    salvaged
}

/// Delete oldest segments until the store fits in `max_bytes`. Returns how
/// many were deleted.
pub fn enforce_budget(dir: &Path, max_bytes: u64) -> usize {
    make_room(dir, max_bytes, 0, None::<fn() -> Option<u64>>)
}

/// Delete oldest segments until the store fits in `max_bytes` and, when
/// `free_bytes` reports the filesystem's free space, until at least
/// `min_free` is free. Returns how many were deleted.
pub fn make_room(dir: &Path, max_bytes: u64, min_free: u64, free_bytes: Option<impl Fn() -> Option<u64>>) -> usize {
    let segs = list_segments(dir);
    let mut total: u64 = segs.iter().map(|s| s.bytes).sum();
    let mut deleted = 0;
    let mut newest_deleted_end = None;
    let mut free = free_bytes.as_ref().and_then(|f| f());
    for s in &segs {
        if total <= max_bytes && free.is_none_or(|f| f >= min_free) {
            break;
        }
        if remove_segment(dir, s) {
            total -= s.bytes;
            deleted += 1;
            newest_deleted_end = Some(s.end_ms);
            // Re-measure (cluster rounding); assume the bytes came back if it fails.
            free = free.map(|f| free_bytes.as_ref().and_then(|g| g()).unwrap_or(f + s.bytes));
        }
    }
    if let Some(cutoff) = newest_deleted_end {
        prune_events(dir, cutoff);
    }
    deleted
}
