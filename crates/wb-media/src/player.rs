//! Re-timed playback across segments: each frame is due at
//! `origin + (pts - anchor_pts) / speed`. Starts at the keyframe at or before
//! the requested wall time, auto-advances across segments, supports pause /
//! resume / speed. All time is passed in (`now`), so it is deterministic.
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::container::Reader;
use crate::store::{list_segments, Segment};
use crate::MediaFrame;

pub struct Player {
    segs: Vec<Segment>,
    idx: usize,
    reader: Reader,
    pending: Option<MediaFrame>,
    speed: f32,
    paused_at: Option<Instant>,
    origin: Instant,
    anchor_pts: u64,
    seg_first_pts: u64,
    last_pts: u64,
    done: bool,
}

impl Player {
    /// Start at wall time `start_ms`. `Ok(None)` if nothing is recorded at or after it.
    pub fn open(dir: &Path, start_ms: u64, speed: f32, now: Instant) -> io::Result<Option<Player>> {
        let segs = list_segments(dir);
        let Some(idx) = segs.iter().position(|s| s.end_ms > start_ms) else { return Ok(None) };
        let mut reader = Reader::open(&segs[idx].path)?;
        let offset_us = start_ms.saturating_sub(segs[idx].start_ms) * 1000;
        let seg_first_pts = first_pts(&mut reader)?;
        reader.seek_keyframe(offset_us)?;
        let mut p = Player {
            segs,
            idx,
            reader,
            pending: None,
            speed: speed.clamp(0.25, 16.0),
            paused_at: None,
            origin: now,
            anchor_pts: 0,
            seg_first_pts,
            last_pts: seg_first_pts,
            done: false,
        };
        p.prime(now);
        Ok(Some(p))
    }

    fn prime(&mut self, now: Instant) {
        self.pending = self.reader.next_frame();
        if let Some(f) = &self.pending {
            self.anchor_pts = f.pts_us;
            self.last_pts = f.pts_us;
        }
        self.origin = now;
    }

    fn advance(&mut self, now: Instant) -> bool {
        while self.idx + 1 < self.segs.len() {
            self.idx += 1;
            if let Ok(mut r) = Reader::open(&self.segs[self.idx].path) {
                if let Ok(p) = first_pts(&mut r) {
                    self.seg_first_pts = p;
                    self.reader = r;
                    self.prime(now);
                    if self.pending.is_some() {
                        return true;
                    }
                }
            }
        }
        self.done = true;
        false
    }

    fn due(&self, pts: u64) -> Instant {
        let rel = pts.saturating_sub(self.anchor_pts) as f64 / self.speed as f64;
        self.origin + Duration::from_micros(rel as u64)
    }

    /// The next frame due at or before `now`; call until `None` each tick.
    pub fn poll(&mut self, now: Instant) -> Option<MediaFrame> {
        if self.paused_at.is_some() || self.done {
            return None;
        }
        loop {
            match self.pending.take() {
                None => {
                    if !self.advance(now) {
                        return None;
                    }
                }
                Some(f) if self.due(f.pts_us) <= now => {
                    self.last_pts = f.pts_us;
                    self.pending = self.reader.next_frame();
                    return Some(f);
                }
                Some(f) => {
                    self.pending = Some(f);
                    return None;
                }
            }
        }
    }

    /// When the next frame becomes due (for the loop's poll timeout).
    pub fn next_due(&self) -> Option<Instant> {
        if self.paused_at.is_some() || self.done {
            return None;
        }
        self.pending.as_ref().map(|f| self.due(f.pts_us))
    }

    /// Wall-clock position of the last emitted frame.
    pub fn position_ms(&self) -> u64 {
        let seg = &self.segs[self.idx];
        seg.start_ms + self.last_pts.saturating_sub(self.seg_first_pts) / 1000
    }

    pub fn pause(&mut self, now: Instant) {
        self.paused_at.get_or_insert(now);
    }

    pub fn resume(&mut self, now: Instant) {
        if let Some(t) = self.paused_at.take() {
            self.origin += now.saturating_duration_since(t);
        }
    }

    pub fn set_speed(&mut self, speed: f32, now: Instant) {
        if let Some(f) = &self.pending {
            self.anchor_pts = f.pts_us;
            self.origin = now;
        }
        self.speed = speed.clamp(0.25, 16.0);
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }
    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }
    pub fn is_done(&self) -> bool {
        self.done
    }
}

fn first_pts(r: &mut Reader) -> io::Result<u64> {
    // seek_keyframe(0) leaves us at the first keyframe and returns its pts.
    Ok(r.seek_keyframe(0)?.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::{Header, Writer};
    use crate::store::enforce_budget;
    use crate::{FrameKind, Recorder, RecorderConfig};
    use std::fs::File;
    use std::path::PathBuf;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wbmedia-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 30 fps video with a keyframe every second plus 50 fps audio, `secs` long.
    fn frames(secs: u64, base_pts: u64) -> Vec<MediaFrame> {
        let mut v = Vec::new();
        for i in 0..secs * 30 {
            v.push(MediaFrame::video(base_pts + i * 33_333, i % 30 == 0, vec![i as u8; 100]));
        }
        for i in 0..secs * 50 {
            v.push(MediaFrame::audio(base_pts + i * 20_000, vec![0xAA; 40]));
        }
        v.sort_by_key(|f| f.pts_us);
        v
    }

    fn write_segment(dir: &Path, start_ms: u64, secs: u64, base_pts: u64) {
        let path = dir.join(format!("{start_ms}-{}.wbrec", start_ms + secs * 1000));
        let h = Header { h265: false, width: 1920, height: 1080, start_wall_ms: start_ms };
        let mut w = Writer::new(File::create(path).unwrap(), &h).unwrap();
        for f in frames(secs, base_pts) {
            w.write(&f).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn container_round_trip() {
        let dir = tmpdir("rt");
        write_segment(&dir, 1_000_000, 2, 5_000_000);
        let seg = &list_segments(&dir)[0];
        let mut r = Reader::open(&seg.path).unwrap();
        assert_eq!(r.header.width, 1920);
        let mut n = 0;
        while let Some(f) = r.next_frame() {
            n += 1;
            if n == 1 {
                assert_eq!(f.kind, FrameKind::Video);
                assert!(f.keyframe);
            }
        }
        assert_eq!(n, 60 + 100);
    }

    #[test]
    fn seeks_to_keyframe_at_or_before_target() {
        let dir = tmpdir("seek");
        write_segment(&dir, 1_000_000, 5, 0);
        let mut p = Player::open(&dir, 1_002_500, 1.0, Instant::now()).unwrap().unwrap();
        let f = p.poll(Instant::now()).unwrap();
        assert!(f.keyframe && f.kind == FrameKind::Video);
        assert_eq!(f.pts_us, 2 * 30 * 33_333); // keyframe at 2.0 s, not 2.5 s
        assert_eq!(p.position_ms(), 1_000_000 + 1_999); // 59.99998 frames of 33.333 ms
    }

    #[test]
    fn retimes_by_speed_and_pause() {
        let dir = tmpdir("time");
        write_segment(&dir, 1_000_000, 4, 0);
        let t0 = Instant::now();
        let mut p = Player::open(&dir, 1_000_000, 1.0, t0).unwrap().unwrap();
        let count = |p: &mut Player, at: Instant| std::iter::from_fn(|| p.poll(at)).filter(|f| f.kind == FrameKind::Video).count();
        assert_eq!(count(&mut p, t0 + Duration::from_millis(990)), 30); // frames 0..=29
        p.pause(t0 + Duration::from_secs(1));
        assert_eq!(count(&mut p, t0 + Duration::from_secs(3)), 0);
        p.resume(t0 + Duration::from_secs(3)); // 2 s paused
        p.set_speed(2.0, t0 + Duration::from_secs(3));
        // 1 s of wall time at 2x = 2 s of content = 60 more frames
        assert_eq!(count(&mut p, t0 + Duration::from_millis(3995)), 60);
    }

    #[test]
    fn advances_across_segments_then_finishes() {
        let dir = tmpdir("adv");
        write_segment(&dir, 1_000_000, 1, 0);
        write_segment(&dir, 1_001_000, 1, 1_000_000);
        let t0 = Instant::now();
        let mut p = Player::open(&dir, 0, 16.0, t0).unwrap().unwrap();
        let mut video = 0;
        let mut t = t0;
        while !p.is_done() && video < 1000 {
            t += Duration::from_millis(50);
            video += std::iter::from_fn(|| p.poll(t)).filter(|f| f.kind == FrameKind::Video).count();
        }
        assert_eq!(video, 60);
        assert!(p.is_done());
    }

    #[test]
    fn budget_deletes_oldest_first() {
        let dir = tmpdir("budget");
        for i in 0..3 {
            write_segment(&dir, 1_000_000 + i * 10_000, 1, 0);
        }
        let one = list_segments(&dir)[0].bytes;
        assert_eq!(enforce_budget(&dir, one * 2), 1);
        let left = list_segments(&dir);
        assert_eq!(left.len(), 2);
        assert_eq!(left[0].start_ms, 1_010_000);
    }

    #[test]
    fn recorder_thread_writes_keyframe_aligned_segments() {
        let dir = tmpdir("rec");
        let rec = Recorder::spawn(RecorderConfig {
            dir: dir.clone(),
            segment: Duration::from_secs(1),
            max_bytes: u64::MAX,
            h265: false,
            width: 640,
            height: 360,
        })
        .unwrap();
        // Starts with a non-keyframe (must be skipped), then 3 s of media.
        rec.send(MediaFrame::video(0, false, vec![1; 10]));
        for f in frames(3, 10_000) {
            rec.send(f);
            std::thread::sleep(Duration::from_micros(50));
        }
        drop(rec); // finalizes and joins
        let segs = list_segments(&dir);
        assert!(segs.len() >= 2, "got {segs:?}");
        for s in &segs {
            let mut r = Reader::open(&s.path).unwrap();
            let f = r.next_frame().unwrap();
            assert!(f.keyframe, "segment must start on a keyframe");
        }
        assert!(!std::fs::read_dir(&dir).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "part")));
    }
}
