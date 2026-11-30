//! The on-disk store: `<start_ms>-<end_ms>.wbrec` segments (`.part` while
//! open) and `events.jsonl` motion bookmarks, all in one directory.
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

/// Completed segments, oldest first.
pub fn list_segments(dir: &Path) -> Vec<Segment> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotionBookmark {
    pub start: u64,
    pub end: u64,
    pub peak: u32,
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

/// Remove `.part` files left by a crash or power cut mid-segment.
pub fn cleanup_partials(dir: &Path) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().extension().and_then(|x| x.to_str()) == Some("part") {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Delete oldest segments until the store fits in `max_bytes`. Returns how
/// many were deleted.
pub fn enforce_budget(dir: &Path, max_bytes: u64) -> usize {
    let segs = list_segments(dir);
    let mut total: u64 = segs.iter().map(|s| s.bytes).sum();
    let mut deleted = 0;
    let mut newest_deleted_end = None;
    for s in &segs {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&s.path).is_ok() {
            total -= s.bytes;
            deleted += 1;
            newest_deleted_end = Some(s.end_ms);
        }
    }
    if let Some(cutoff) = newest_deleted_end {
        prune_events(dir, cutoff);
    }
    deleted
}
