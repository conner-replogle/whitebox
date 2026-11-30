//! The recorder thread. The live loop calls [`Recorder::send`] (never
//! blocks); the thread writes rolling segments that each start on a video
//! keyframe, enforces the byte budget, and appends motion bookmarks.
//! Dropping the [`Recorder`] closes the current segment cleanly and joins.
use std::fs::{self, File};
use std::path::PathBuf;
// MIPS32 has no 64-bit atomics: counters are u32 (bytes in KiB).
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::container::{Header, Writer};
use crate::store::{self, MotionBookmark};
use crate::{now_ms, FrameKind, MediaFrame};

#[derive(Debug, Clone)]
pub struct RecorderConfig {
    pub dir: PathBuf,
    /// Target segment length (rotation happens on the next keyframe after it).
    pub segment: Duration,
    /// Store budget: oldest segments are deleted beyond this.
    pub max_bytes: u64,
    pub h265: bool,
    pub width: u16,
    pub height: u16,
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
}

enum Msg {
    Frame(MediaFrame),
    Event(MotionBookmark),
}

pub struct Recorder {
    tx: Option<SyncSender<Msg>>,
    stats: Arc<RecorderStats>,
    thread: Option<JoinHandle<()>>,
}

impl Recorder {
    pub fn spawn(cfg: RecorderConfig) -> std::io::Result<Recorder> {
        fs::create_dir_all(&cfg.dir)?;
        store::cleanup_partials(&cfg.dir);
        // ~4 s of 30 fps video + 50 fps audio before frames are dropped.
        let (tx, rx) = sync_channel(320);
        let stats = Arc::new(RecorderStats::default());
        let s = stats.clone();
        let thread = std::thread::Builder::new().name("recorder".into()).spawn(move || run(rx, cfg, s))?;
        Ok(Recorder { tx: Some(tx), stats, thread: Some(thread) })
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
}

fn run(rx: Receiver<Msg>, cfg: RecorderConfig, stats: Arc<RecorderStats>) {
    log::info!("recorder: {}s segments in {} (budget {} MB)", cfg.segment.as_secs(), cfg.dir.display(), cfg.max_bytes >> 20);
    let mut seg: Option<Open> = None;
    let seg_us = cfg.segment.as_micros() as u64;
    while let Ok(msg) = rx.recv() {
        let f = match msg {
            Msg::Frame(f) => f,
            Msg::Event(ev) => {
                match store::append_event(&cfg.dir, &ev) {
                    Ok(()) => stats.events.fetch_add(1, Relaxed),
                    Err(e) => {
                        log::warn!("recorder: bookmark: {e}");
                        stats.write_errors.fetch_add(1, Relaxed)
                    }
                };
                continue;
            }
        };
        let keyframe = f.kind == FrameKind::Video && f.keyframe;
        if keyframe && seg.as_ref().is_none_or(|s| f.pts_us.saturating_sub(s.first_pts) >= seg_us) {
            if let Some(s) = seg.take() {
                close(s, &stats);
            }
            let deleted = store::enforce_budget(&cfg.dir, cfg.max_bytes);
            stats.deleted.fetch_add(deleted as u32, Relaxed);
            seg = match open(&cfg, f.pts_us) {
                Ok(s) => {
                    stats.segments.fetch_add(1, Relaxed);
                    Some(s)
                }
                Err(e) => {
                    log::warn!("recorder: open segment: {e}");
                    stats.write_errors.fetch_add(1, Relaxed);
                    None
                }
            };
        }
        // Frames before the first keyframe are dropped: segments start decodable.
        if let Some(s) = seg.as_mut() {
            match s.writer.write(&f) {
                Ok(()) => {
                    stats.frames.fetch_add(1, Relaxed);
                    stats.kib.fetch_add((f.data.len() as u32).div_ceil(1024), Relaxed);
                }
                Err(e) => {
                    log::warn!("recorder: write: {e}");
                    stats.write_errors.fetch_add(1, Relaxed);
                    seg = None; // abandon; a fresh segment opens on the next keyframe
                }
            }
        }
    }
    if let Some(s) = seg.take() {
        close(s, &stats);
    }
    log::info!("recorder: stopped");
}

fn open(cfg: &RecorderConfig, first_pts: u64) -> std::io::Result<Open> {
    let start_ms = now_ms();
    let part = cfg.dir.join(format!("{start_ms}.wbrec.part"));
    let file = File::create(&part)?;
    let header = Header { h265: cfg.h265, width: cfg.width, height: cfg.height, start_wall_ms: start_ms };
    Ok(Open { writer: Writer::new(file, &header)?, part, start_ms, first_pts })
}

fn close(s: Open, stats: &RecorderStats) {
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
    if let Err(e) = fs::rename(&s.part, &done) {
        log::warn!("recorder: finalize {}: {e}", s.part.display());
    }
}
