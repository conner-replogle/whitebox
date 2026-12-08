//! Re-timed playback across segments: each frame is due at
//! `origin + (pts - anchor_pts) / speed`. Starts at the keyframe at or before
//! the requested wall time, auto-advances across segments, supports pause /
//! resume / speed. All time is passed in (`now`), so it is deterministic.
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::container::{read_index, Reader, RecordingKey, RecordingKeyring};
use crate::store::{index_path, list_segments, list_segments_live, Segment};
use crate::MediaFrame;

pub struct Player {
    dirs: Vec<PathBuf>,
    live: bool,
    keyring: Option<RecordingKeyring>,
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

/// Position `reader` at the last keyframe at or before `offset_us` into the
/// segment: straight from its index when there is one, else by scanning.
fn seek(reader: &mut Reader, seg: &Segment, first_pts: u64, offset_us: u64) -> io::Result<()> {
    let index = seg.path.parent().and_then(|d| read_index(&index_path(d, seg.start_ms)));
    match index.filter(|k| !k.is_empty()) {
        Some(kf) => {
            let target = first_pts.saturating_add(offset_us);
            let (_, off) = kf.iter().rev().find(|(pts, _)| *pts <= target).unwrap_or(&kf[0]);
            reader.seek_to(*off)
        }
        None => reader.seek_keyframe(offset_us).map(|_| ()),
    }
}

impl Player {
    /// Start at wall time `start_ms`. `Ok(None)` if nothing is recorded at or after it.
    /// `key` opens sealed segments (epoch 0).
    pub fn open(dir: &Path, key: Option<RecordingKey>, start_ms: u64, speed: f32, now: Instant) -> io::Result<Option<Player>> {
        Self::open_keyring(dir, key.map(RecordingKeyring::single), start_ms, speed, now)
    }

    /// Start at wall time `start_ms` with an epoch keyring (opens both v1 epoch-0
    /// and v2 rotated-epoch sealed segments).
    pub fn open_keyring(
        dir: &Path,
        keyring: Option<RecordingKeyring>,
        start_ms: u64,
        speed: f32,
        now: Instant,
    ) -> io::Result<Option<Player>> {
        let segs = list_segments(dir);
        Self::open_from_segments(vec![dir.to_path_buf()], false, segs, keyring, start_ms, speed, now)
    }

    /// Start at wall time `start_ms` across one or more store directories (e.g. SD card
    /// + RAM spool), including any active in-progress `.wbrec.part` segment so recent
    /// alerts play immediately without waiting for segment finalization.
    pub fn open_keyring_live(
        dirs: &[PathBuf],
        keyring: Option<RecordingKeyring>,
        start_ms: u64,
        speed: f32,
        now_wall_ms: u64,
        now: Instant,
    ) -> io::Result<Option<Player>> {
        let segs = collect_live_segments(dirs, now_wall_ms);
        Self::open_from_segments(dirs.to_vec(), true, segs, keyring, start_ms, speed, now)
    }

    fn open_from_segments(
        dirs: Vec<PathBuf>,
        live: bool,
        segs: Vec<Segment>,
        keyring: Option<RecordingKeyring>,
        start_ms: u64,
        speed: f32,
        now: Instant,
    ) -> io::Result<Option<Player>> {
        let Some(idx) = segs.iter().position(|s| s.end_ms > start_ms) else { return Ok(None) };
        let mut reader = Reader::open_sealed_keyring(&segs[idx].path, keyring.as_ref())?;
        let offset_us = start_ms.saturating_sub(segs[idx].start_ms) * 1000;
        let seg_first_pts = first_pts(&mut reader)?;
        seek(&mut reader, &segs[idx], seg_first_pts, offset_us)?;
        let mut p = Player {
            dirs,
            live,
            keyring,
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
        loop {
            while self.idx + 1 < self.segs.len() {
                self.idx += 1;
                if let Ok(mut r) = Reader::open_sealed_keyring(&self.segs[self.idx].path, self.keyring.as_ref()) {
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
            // In live mode, re-scan for newly finalized/opened segments beyond the current one.
            if self.live {
                let last_start = self.segs.get(self.idx).map(|s| s.start_ms).unwrap_or(0);
                let fresh = collect_live_segments(&self.dirs, crate::now_ms());
                let newer: Vec<Segment> = fresh.into_iter().filter(|s| s.start_ms > last_start).collect();
                if !newer.is_empty() {
                    self.segs.extend(newer);
                    continue;
                }
            }
            self.done = true;
            return false;
        }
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

fn collect_live_segments(dirs: &[PathBuf], now_wall_ms: u64) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    for d in dirs {
        for s in list_segments_live(d, now_wall_ms) {
            if seen.insert(s.start_ms) {
                out.push(s);
            }
        }
    }
    out.sort_by_key(|s| s.start_ms);
    out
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
    fn sealed_segments_need_the_key() {
        use crate::container::RecordingKey;
        let dir = tmpdir("sealed");
        let key = RecordingKey::generate();
        let path = dir.join("1000000-1003000.wbrec");
        let h = Header { h265: false, width: 1920, height: 1080, start_wall_ms: 1_000_000 };
        let mut w = Writer::new_sealed(File::create(&path).unwrap(), &h, Some(&key)).unwrap();
        let written = frames(3, 0);
        for f in &written {
            w.write(f).unwrap();
        }
        crate::container::write_index(&crate::store::index_path(&dir, 1_000_000), w.keyframes()).unwrap();
        w.finish().unwrap();

        // With the key: every frame back, exactly.
        let mut r = Reader::open_sealed(&path, Some(&key)).unwrap();
        assert!(r.is_sealed());
        let read: Vec<MediaFrame> = std::iter::from_fn(|| r.next_frame()).collect();
        assert_eq!(read.len(), written.len());
        assert!(read.iter().zip(&written).all(|(a, b)| a.data == b.data && a.pts_us == b.pts_us && a.keyframe == b.keyframe));
        // No plaintext on the card: the frames are runs of one byte value.
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.windows(40).any(|w| w.iter().all(|&b| b == 0xAA)), "audio payload in the clear");
        // Headers still readable without the key (indexing, salvage).
        assert_eq!(Reader::open(&path).unwrap().keyframe_offsets().unwrap().len(), 3);
        // Without it, or with another key: no frames.
        assert!(Reader::open(&path).unwrap().next_frame().is_none());
        assert!(Reader::open_sealed(&path, Some(&RecordingKey::generate())).unwrap().next_frame().is_none());
        // A flipped bit in a frame is caught.
        let mut tampered = bytes.clone();
        tampered[(crate::container::HEADER_LEN + crate::container::REC_HEADER_LEN + 5) as usize] ^= 1;
        std::fs::write(&path, &tampered).unwrap();
        assert!(Reader::open_sealed(&path, Some(&key)).unwrap().next_frame().is_none());
        std::fs::write(&path, &bytes).unwrap();
        // Playback seeks through the index and decrypts.
        let t0 = Instant::now();
        let mut p = Player::open(&dir, Some(key), 1_001_500, 1.0, t0).unwrap().unwrap();
        let f = p.poll(t0).expect("a frame");
        assert!(f.keyframe && f.pts_us == 30 * 33_333 && f.data == vec![30u8; 100], "{} {}", f.keyframe, f.pts_us);
    }

    #[test]
    fn seeks_to_keyframe_at_or_before_target() {
        let dir = tmpdir("seek");
        write_segment(&dir, 1_000_000, 5, 0);
        let mut p = Player::open(&dir, None, 1_002_500, 1.0, Instant::now()).unwrap().unwrap();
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
        let mut p = Player::open(&dir, None, 1_000_000, 1.0, t0).unwrap().unwrap();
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
        let mut p = Player::open(&dir, None, 0, 16.0, t0).unwrap().unwrap();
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
        let rec = Recorder::spawn(RecorderConfig { width: 640, height: 360, ..RecorderConfig::new(dir.clone(), Duration::from_secs(1), u64::MAX) })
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

    #[test]
    fn make_room_keeps_a_free_space_floor() {
        let dir = tmpdir("free");
        for i in 0..4 {
            write_segment(&dir, 2_000_000 + i * 10_000, 1, 0);
        }
        let one = list_segments(&dir)[0].bytes;
        // A filesystem whose free space never grows: deletes everything once, then stops.
        let deleted = crate::store::make_room(&dir, u64::MAX, one * 3, Some(|| Some(one)));
        assert_eq!(deleted, 4);
        for i in 0..4 {
            write_segment(&dir, 3_000_000 + i * 10_000, 1, 0);
        }
        // A filesystem that frees space as files go: deletes exactly 2.
        let d = dir.clone();
        let deleted = crate::store::make_room(&dir, u64::MAX, one * 3, Some(move || {
            let left = list_segments(&d).len() as u64;
            Some(one * (5 - left))
        }));
        assert_eq!(deleted, 2);
        assert_eq!(list_segments(&dir)[0].start_ms, 3_020_000);
    }

    #[test]
    fn guarded_store_is_never_created_on_the_guarded_device() {
        use std::os::unix::fs::MetadataExt;
        let parent = tmpdir("guard");
        let dir = parent.join("store");
        let dev = std::fs::metadata(&parent).unwrap().dev();
        let cfg = RecorderConfig { guard_dev: Some(dev), ..RecorderConfig::new(dir.clone(), Duration::from_secs(1), u64::MAX) };
        let rec = Recorder::spawn(cfg).unwrap();
        for f in frames(2, 10_000) {
            rec.send(f);
        }
        drop(rec);
        assert!(!dir.exists(), "must not create the store on the guarded device");
    }

    #[test]
    fn torn_partial_segments_are_salvaged_not_deleted() {
        let dir = tmpdir("salvage");
        write_segment(&dir, 4_000_000, 3, 0);
        let full = dir.join("4000000-4003000.wbrec");
        let part = dir.join("4000000.wbrec.part");
        // Simulate a power cut: drop the last 1000 bytes mid-record.
        let bytes = std::fs::read(&full).unwrap();
        std::fs::write(&part, &bytes[..bytes.len() - 1000]).unwrap();
        std::fs::remove_file(&full).unwrap();
        std::fs::write(dir.join("4100000.wbrec.part"), b"WBR1").unwrap(); // torn header: removed
        assert_eq!(crate::store::recover_partials(&dir), 1);
        let segs = list_segments(&dir);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].start_ms, 4_000_000);
        assert!((2_500..3_000).contains(&(segs[0].end_ms - segs[0].start_ms)), "{segs:?}");
        assert!(!dir.join("4100000.wbrec.part").exists());
        let mut r = Reader::open(&segs[0].path).unwrap();
        assert!(r.next_frame().unwrap().keyframe);
    }

    #[test]
    fn recorder_buckets_by_hour_and_indexes_keyframes() {
        let dir = tmpdir("buckets");
        let rec = Recorder::spawn(RecorderConfig { width: 640, height: 360, ..RecorderConfig::new(dir.clone(), Duration::from_secs(1), u64::MAX) })
            .unwrap();
        for f in frames(3, 10_000) {
            rec.send(f);
            std::thread::sleep(Duration::from_micros(50));
        }
        drop(rec);
        let segs = list_segments(&dir);
        assert!(segs.len() >= 2, "{segs:?}");
        for s in &segs {
            let bucket = s.path.parent().unwrap();
            assert_ne!(bucket, dir.as_path(), "segments go in an hour bucket");
            assert_eq!(bucket, crate::store::bucket_dir(&dir, s.start_ms));
            let kf = crate::container::read_index(&crate::store::index_path(bucket, s.start_ms)).expect("index");
            assert!(!kf.is_empty());
            let mut r = Reader::open(&s.path).unwrap();
            for (pts, off) in kf {
                r.seek_to(off).unwrap();
                let f = r.next_frame().unwrap();
                assert!(f.keyframe && f.pts_us == pts, "index entry must point at that keyframe");
            }
        }
    }

    #[test]
    fn thumbnails_follow_their_segment() {
        let dir = tmpdir("thumbs");
        let key = crate::RecordingKey::generate();
        let rec = Recorder::spawn(RecorderConfig { key: Some(key.clone()), ..RecorderConfig::new(dir.clone(), Duration::from_secs(60), u64::MAX) })
            .unwrap();
        // Before the first keyframe no segment is open: dropped.
        rec.thumbnail(1, 0, b"too early".to_vec());
        std::thread::sleep(Duration::from_millis(20));
        let mut fs = frames(2, 0).into_iter();
        rec.send(fs.next().unwrap());
        rec.thumbnail(crate::now_ms(), crate::thumbs::MOTION, b"jpeg".to_vec());
        for f in fs {
            rec.send(f);
        }
        drop(rec);
        let segs = list_segments(&dir);
        assert_eq!(segs.len(), 1);
        let path = crate::thumbs::thumbs_path(segs[0].path.parent().unwrap(), segs[0].start_ms);
        let entries = crate::thumbs::list(&path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].flags, crate::thumbs::MOTION);
        assert_eq!(crate::thumbs::read(&path, Some(&key), &entries[0]).unwrap(), b"jpeg");
        // Retired with the segment.
        assert_eq!(enforce_budget(&dir, 0), 1);
        assert!(!path.exists());
    }

    #[test]
    fn index_seek_matches_scan_seek() {
        let dir = tmpdir("idxseek");
        let bucket = crate::store::bucket_dir(&dir, 5_000_000);
        std::fs::create_dir_all(&bucket).unwrap();
        // One 5 s segment with an index, in its bucket.
        let path = bucket.join("5000000-5005000.wbrec");
        let h = Header { h265: false, width: 1920, height: 1080, start_wall_ms: 5_000_000 };
        let mut w = Writer::new(File::create(&path).unwrap(), &h).unwrap();
        for f in frames(5, 0) {
            w.write(&f).unwrap();
        }
        crate::container::write_index(&crate::store::index_path(&bucket, 5_000_000), w.keyframes()).unwrap();
        w.finish().unwrap();
        let now = Instant::now();
        for at in [5_000_000u64, 5_001_500, 5_003_999, 5_004_900] {
            let mut p = Player::open(&dir, None, at, 1.0, now).unwrap().unwrap();
            let via_index = p.poll(now).unwrap();
            let mut r = Reader::open(&path).unwrap();
            r.seek_keyframe((at - 5_000_000) * 1000).unwrap();
            let via_scan = r.next_frame().unwrap();
            assert_eq!(via_index.pts_us, via_scan.pts_us, "seek to {at}");
            assert!(via_index.keyframe);
        }
    }

    #[test]
    fn retention_spans_flat_and_bucketed_segments() {
        let dir = tmpdir("mixed");
        write_segment(&dir, 6_000_000, 1, 0); // old flat layout
        let b = crate::store::bucket_dir(&dir, 7_200_000);
        std::fs::create_dir_all(&b).unwrap();
        write_segment(&b, 7_200_000, 1, 0);
        std::fs::write(crate::store::index_path(&b, 7_200_000), b"WBI1\0\0\0\0").unwrap();
        write_segment(&b, 7_210_000, 1, 0);
        let segs = list_segments(&dir);
        assert_eq!(segs.iter().map(|s| s.start_ms).collect::<Vec<_>>(), vec![6_000_000, 7_200_000, 7_210_000]);
        let one = segs[0].bytes;
        assert_eq!(enforce_budget(&dir, one), 2);
        assert!(!crate::store::index_path(&b, 7_200_000).exists(), "index retired with its segment");
        assert!(b.exists(), "bucket kept while it still holds a segment");
        assert_eq!(enforce_budget(&dir, 0), 1);
        assert!(!b.exists(), "empty bucket removed");
    }

    #[test]
    fn backfilled_index_matches_what_the_recorder_writes() {
        let dir = tmpdir("backfill");
        // A flat, unindexed segment (old layout) ...
        write_segment(&dir, 8_000_000, 4, 0);
        assert_eq!(crate::store::build_missing_indexes(&dir), 1);
        assert_eq!(crate::store::build_missing_indexes(&dir), 0, "idempotent");
        let built = crate::container::read_index(&crate::store::index_path(&dir, 8_000_000)).unwrap();
        // ... gets the same entries a Writer records while writing it.
        let h = Header { h265: false, width: 1920, height: 1080, start_wall_ms: 8_000_000 };
        let mut w = Writer::new(Vec::new(), &h).unwrap();
        for f in frames(4, 0) {
            w.write(&f).unwrap();
        }
        assert_eq!(built, w.keyframes().to_vec());
        assert_eq!(built.len(), 4);
    }

    #[test]
    fn rotated_epoch_keyring_reads_both_v1_and_v2_segments_and_thumbs() {
        use crate::container::RecordingKeyring;
        let dir = tmpdir("epochs");
        let kr_path = dir.join("recording-keys.json");
        let (mut ring, created) = RecordingKeyring::load_or_create(&kr_path, None).unwrap();
        assert!(created);
        assert_eq!(ring.current_epoch(), 0);

        // Segment 0 under epoch 0 (v1 header)
        let p0 = dir.join("1000000-1002000.wbrec");
        let h0 = Header { h265: false, width: 1920, height: 1080, start_wall_ms: 1_000_000 };
        let (e0, k0) = ring.current();
        let mut w0 = Writer::new_sealed_epoch(File::create(&p0).unwrap(), &h0, Some((e0, k0))).unwrap();
        for f in frames(2, 0) {
            w0.write(&f).unwrap();
        }
        w0.finish().unwrap();

        // Rotate to epoch 1 (simulating device revocation)
        let e1 = ring.rotate(Some(&kr_path)).unwrap();
        assert_eq!(e1, 1);

        // Segment 1 under epoch 1 (v2 header)
        let p1 = dir.join("1002000-1004000.wbrec");
        let h1 = Header { h265: false, width: 1920, height: 1080, start_wall_ms: 1_002_000 };
        let (_, k1) = ring.current();
        let mut w1 = Writer::new_sealed_epoch(File::create(&p1).unwrap(), &h1, Some((e1, k1))).unwrap();
        for f in frames(2, 2_000_000) {
            w1.write(&f).unwrap();
        }
        w1.finish().unwrap();

        // Thumbnail under epoch 1
        let tp = dir.join("1002000.wbthm");
        let mut tw = crate::thumbs::ThumbWriter::create_epoch(&tp, Some((e1, k1))).unwrap();
        tw.append(1_002_500, crate::thumbs::MOTION, b"epoch1-jpeg").unwrap();
        drop(tw);

        // Reload keyring from disk
        let (reloaded, created2) = RecordingKeyring::load_or_create(&kr_path, None).unwrap();
        assert!(!created2);
        assert_eq!(reloaded.current_epoch(), 1);
        assert_eq!(crate::container::header_epoch(&p0).unwrap(), 0);
        assert_eq!(crate::container::header_epoch(&p1).unwrap(), 1);

        // Revoked device (only epoch 0) can read segment 0 but NOT segment 1 or thumb 1
        let revoked_ring = RecordingKeyring::single(reloaded.get(0).unwrap().clone());
        assert!(Reader::open_sealed_keyring(&p0, Some(&revoked_ring)).unwrap().next_frame().is_some());
        assert!(Reader::open_sealed_keyring(&p1, Some(&revoked_ring)).unwrap().next_frame().is_none());
        let te = crate::thumbs::list(&tp).unwrap()[0];
        assert!(crate::thumbs::read_keyring(&tp, Some(&revoked_ring), &te).is_err());

        // Active device (full keyring) plays seamlessly across epoch 0 -> epoch 1 and opens thumb 1
        assert_eq!(crate::thumbs::read_keyring(&tp, Some(&reloaded), &te).unwrap(), b"epoch1-jpeg");
        let t0 = Instant::now();
        let mut p = Player::open_keyring(&dir, Some(reloaded), 1_000_000, 16.0, t0).unwrap().unwrap();
        let mut video = 0;
        let mut t = t0;
        while !p.is_done() && video < 1000 {
            t += Duration::from_millis(50);
            video += std::iter::from_fn(|| p.poll(t)).filter(|f| f.kind == FrameKind::Video).count();
        }
        assert_eq!(video, 120);
        assert!(p.is_done());
    }

    #[test]
    fn smart_make_room_keeps_person_over_idle_and_prunes_events_by_overlap() {
        let dir = tmpdir("smartroom");
        let day = 86_400_000u64;
        // seg0 (old person), seg1 (old idle), seg2 (recent idle)
        write_segment(&dir, 1_000_000, 2, 0);
        write_segment(&dir, 1_000_000 + 600_000, 2, 0);
        write_segment(&dir, 1_000_000 + 3 * day, 2, 0);
        crate::store::append_event(
            &dir,
            &crate::MotionBookmark { start: 1_000_500, end: 1_001_500, peak: 300, labels: vec!["person".into()] },
        )
        .unwrap();
        let one = list_segments(&dir)[0].bytes;
        let policy = crate::RetentionPolicy { hot_window_hours: 1, hot_reserve_pct: 10, ..Default::default() };
        let deleted = crate::store::make_room_smart(
            &dir,
            one * 2,
            0,
            None::<fn() -> Option<u64>>,
            1_000_000 + 3 * day + 60_000,
            false,
            &policy,
        );
        assert_eq!(deleted, 1);
        let left = list_segments(&dir);
        assert_eq!(left.len(), 2);
        // Must have kept seg0 (person) and seg2 (hot), deleted seg1 (idle)!
        assert_eq!(left[0].start_ms, 1_000_000);
        assert_eq!(left[1].start_ms, 1_000_000 + 3 * day);
        // Person bookmark must still be present!
        assert_eq!(crate::store::list_events(&dir).len(), 1);
    }

    #[test]
    fn ram_spool_records_when_sd_missing_and_deletes_on_upload() {
        let missing_sd = tmpdir("missing-sd").join("not-mounted").join("whitebox");
        let spool_dir = tmpdir("ram-spool");
        let mut cfg = RecorderConfig::new(missing_sd, Duration::from_secs(1), u64::MAX);
        // Simulate missing SD card via guard_dev = root of missing_sd's ancestor (not mounted).
        cfg.cloud_active = true;
        cfg.spool = Some(crate::SpoolConfig {
            dir: spool_dir.clone(),
            segment: Duration::from_secs(1),
            max_bytes: 12 << 20,
            min_free_bytes: 0,
        });
        // missing_sd's parent doesn't exist -> ensure_store fails if guard_dev is set:
        cfg.guard_dev = Some(u64::MAX);
        let rec = Recorder::spawn(cfg).unwrap();
        for f in frames(3, 10_000) {
            rec.send(f);
            std::thread::sleep(Duration::from_micros(50));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(rec.is_using_spool(), "should automatically use RAM spool when SD is missing and cloud is active");
        let segs = list_segments(&spool_dir);
        assert!(!segs.is_empty(), "spool should hold completed segments");
        let first_start = segs[0].start_ms;
        // Marking uploaded immediately deletes the segment from the RAM spool!
        rec.mark_cloud_state(first_start, crate::CloudState::Uploaded);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!list_segments(&spool_dir).iter().any(|s| s.start_ms == first_start));
        drop(rec);
    }

    #[test]
    fn live_part_segment_is_immediately_playable() {
        let dir = tmpdir("live-part");
        let start_ms = 2_000_000u64;
        let part = dir.join(format!("{start_ms}.wbrec.part"));
        let key = RecordingKey::generate();
        let f = std::fs::File::create(&part).unwrap();
        let hdr = crate::container::Header { h265: false, width: 1920, height: 1080, start_wall_ms: start_ms };
        let mut w = Writer::new_sealed_epoch(f, &hdr, Some((0, &key))).unwrap();
        // Write 2 GOPs (keyframe flushes automatically!) and keep Writer open (still .part).
        for f in frames(2, 0) {
            let _ = w.write_owned(f).unwrap();
        }
        let segs = list_segments_live(&dir, start_ms + 3_000);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].start_ms, start_ms);
        let t0 = Instant::now();
        let ring = RecordingKeyring::single(key);
        let mut p = Player::open_keyring_live(&[dir.clone()], Some(ring), start_ms + 500, 1.0, start_ms + 3_000, t0)
            .unwrap()
            .expect("active .wbrec.part must be immediately playable");
        let first = p.poll(t0).expect("first frame due immediately");
        assert!(first.keyframe);
        drop(w);
    }
}
