//! Recording/playback storage benchmark on the camera, on the real SD card,
//! normally while whiteboxd is running (so it measures under the contention
//! the real recorder sees). Uses the same wb-media code as the daemon.
//!
//!   mediabench [bench_dir] [store_dir]
//!     bench_dir  scratch directory, created and removed (default /mnt/mmcblk0p1/wb-bench)
//!     store_dir  the daemon's recordings, read-only here (default /mnt/mmcblk0p1/whitebox)
//!
//! 1. raw write throughput (as fast as possible, 64 MiB)
//! 2. real-time writes at 2/4/8/16 Mbps: per-frame write latency, finish+fsync time
//! 3. the Recorder thread fed at 4 and 16 Mbps in real time: frames it had to drop
//! 4. retention: list and budget-delete with ~27 h worth of 60 s segment files
//! 5. crash recovery: salvaging an 18 MB torn segment
//! 6. playback: Player::open (seek) at random points, and segment read throughput
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use wb_media::container::{Header, Reader, Writer};
use wb_media::{store, MediaFrame, Player, Recorder, RecorderConfig};

fn main() {
    let mut a = std::env::args().skip(1);
    let bench = PathBuf::from(a.next().unwrap_or_else(|| "/mnt/mmcblk0p1/wb-bench".into()));
    let store_dir = PathBuf::from(a.next().unwrap_or_else(|| "/mnt/mmcblk0p1/whitebox".into()));
    let _ = fs::remove_dir_all(&bench);
    fs::create_dir_all(&bench).expect("create bench dir");
    println!("mediabench: scratch {} | store {}", bench.display(), store_dir.display());
    let cpu0 = wb_os::process_cpu_time();
    let t0 = Instant::now();

    raw_throughput(&bench);
    for mbps in [2, 4, 8, 16] {
        realtime_write(&bench, mbps, Duration::from_secs(15));
    }
    for mbps in [4, 16] {
        recorder_thread(&bench, mbps, Duration::from_secs(25));
    }
    retention(&bench);
    salvage(&bench);
    playback(&bench, &store_dir);

    let _ = fs::remove_dir_all(&bench);
    let cpu = wb_os::process_cpu_time() - cpu0;
    println!("\ndone in {:.0} s, cpu {:.1} s ({:.0}% of one core)", t0.elapsed().as_secs_f64(), cpu.as_secs_f64(), cpu.as_secs_f64() / t0.elapsed().as_secs_f64() * 100.0);
}

/// "p50/p99/max" in ms.
fn pct(v: &mut [f64]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    format!("{:.2}/{:.2}/{:.1}", at(0.5), at(0.99), v[v.len() - 1])
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// 30 fps video at `mbps` (keyframe every second, 8× a P-frame) + 50/s Opus packets,
/// in timestamp order, one second at a time.
fn second_of_media(sec: u64, mbps: u64) -> Vec<MediaFrame> {
    let per_sec = mbps * 1_000_000 / 8;
    let unit = per_sec as usize / (8 + 29); // I = 8 units, P = 1 unit
    let mut v = Vec::with_capacity(80);
    for i in 0..30u64 {
        let key = i == 0;
        let len = if key { unit * 8 } else { unit };
        v.push(MediaFrame::video(sec * 1_000_000 + i * 33_333, key, vec![(i as u8) | 1; len]));
    }
    for i in 0..50u64 {
        v.push(MediaFrame::audio(sec * 1_000_000 + i * 20_000, vec![0xA5; 60]));
    }
    v.sort_by_key(|f| f.pts_us);
    v
}

fn header() -> Header {
    Header { h265: false, width: 1920, height: 1080, start_wall_ms: wb_media::now_ms() }
}

fn raw_throughput(dir: &Path) {
    let path = dir.join("raw.bin");
    let block = vec![0x5Au8; 256 * 1024];
    let t = Instant::now();
    let mut f = File::create(&path).expect("create");
    for _ in 0..256 {
        f.write_all(&block).expect("write");
    }
    f.sync_all().expect("sync");
    let secs = t.elapsed().as_secs_f64();
    println!("\n[1] raw sequential write: 64 MiB in {secs:.2} s = {:.1} MB/s ({:.0} Mbps)", 64.0 * 1.048576 / secs, 64.0 * 8.388608 / secs);
    let t = Instant::now();
    let n = fs::read(&path).map(|b| b.len()).unwrap_or(0);
    println!("    read back (page cache likely): {:.1} MB/s", n as f64 / 1e6 / t.elapsed().as_secs_f64());
    let _ = fs::remove_file(path);
}

fn realtime_write(dir: &Path, mbps: u64, dur: Duration) {
    let path = dir.join(format!("rt-{mbps}.wbrec"));
    let mut w = Writer::new(File::create(&path).expect("create"), &header()).expect("writer");
    let mut lat = Vec::new();
    let start = Instant::now();
    for sec in 0..dur.as_secs() {
        for f in second_of_media(sec, mbps) {
            let due = start + Duration::from_micros(f.pts_us);
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            let t = Instant::now();
            w.write(&f).expect("write");
            lat.push(ms(t.elapsed()));
        }
    }
    let t = Instant::now();
    let file = w.finish().expect("finish");
    let flush = t.elapsed();
    let t = Instant::now();
    file.sync_data().expect("fsync");
    let sync = t.elapsed();
    let behind = start.elapsed().saturating_sub(dur);
    println!(
        "\n[2] real-time write {mbps:>2} Mbps for {}s: per-frame write ms p50/p99/max {} | finish {:.0} ms, fsync {:.0} ms | fell behind real time by {:.0} ms",
        dur.as_secs(),
        pct(&mut lat),
        ms(flush),
        ms(sync),
        ms(behind)
    );
    let _ = fs::remove_file(path);
}

fn recorder_thread(dir: &Path, mbps: u64, dur: Duration) {
    let sub = dir.join(format!("rec-{mbps}"));
    let rec = Recorder::spawn(RecorderConfig::new(sub.clone(), Duration::from_secs(10), u64::MAX)).expect("recorder");
    let start = Instant::now();
    let mut sent = 0u64;
    for sec in 0..dur.as_secs() {
        for f in second_of_media(sec, mbps) {
            let due = start + Duration::from_micros(f.pts_us);
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            rec.send(f);
            sent += 1;
        }
    }
    let t = Instant::now();
    use std::sync::atomic::Ordering::Relaxed;
    let (segs, dropped, errors) = (rec.stats().segments.load(Relaxed), rec.stats().dropped.load(Relaxed), rec.stats().write_errors.load(Relaxed));
    drop(rec);
    println!(
        "\n[3] Recorder thread at {mbps:>2} Mbps for {}s: {sent} frames sent, {dropped} dropped ({:.2}%), {errors} write errors, {segs} segments | final close+join {:.0} ms",
        dur.as_secs(),
        dropped as f64 / sent as f64 * 100.0,
        ms(t.elapsed())
    );
    let _ = fs::remove_dir_all(sub);
}

fn retention(dir: &Path) {
    // a) The card's per-directory limit, with the old flat layout.
    let flat = dir.join("flat");
    fs::create_dir_all(&flat).expect("mkdir");
    let mut limit = None;
    for i in 0..1100u64 {
        let s = 1_700_000_000_000 + i * 60_000;
        if let Err(e) = File::create(flat.join(format!("{s}-{}.wbrec", s + 60_000))) {
            limit = Some(format!("file #{} failed: {e}", i + 1));
            break;
        }
    }
    println!("\n[4] one flat directory: {}", limit.as_deref().unwrap_or("1100 files ok (no limit hit)"));
    let _ = fs::remove_dir_all(flat);

    // b) The store layout: 27 h of 60 s segments (a full 32 GB card) in hour buckets, with indexes.
    let sub = dir.join("retention");
    fs::create_dir_all(&sub).expect("mkdir");
    let n = 1620u64;
    let t = Instant::now();
    for i in 0..n {
        let s = 1_700_000_000_000 + i * 60_000;
        let b = store::bucket_dir(&sub, s);
        fs::create_dir_all(&b).expect("bucket");
        let mut f = File::create(b.join(format!("{s}-{}.wbrec", s + 60_000))).expect("create in bucket");
        f.write_all(&[0u8; 4096]).expect("write");
        wb_media::container::write_index(&store::index_path(&b, s), &[(0, 32)]).expect("index");
    }
    let create = t.elapsed();
    let t = Instant::now();
    let segs = store::list_segments(&sub);
    let list = t.elapsed();
    let t = Instant::now();
    let deleted = store::enforce_budget(&sub, (n - 100) * 4096);
    let budget = t.elapsed();
    let buckets = fs::read_dir(&sub).map(|d| d.count()).unwrap_or(0);
    println!(
        "    hour buckets: {n} segments + indexes created in {:.1} s | list_segments {:.0} ms ({} found) | enforce_budget deleting {deleted} {:.0} ms | {buckets} buckets left",
        create.as_secs_f64(),
        ms(list),
        segs.len(),
        ms(budget)
    );
    println!("    note: the recorder runs make_room (list + statvfs) at every segment rotation");
    let _ = fs::remove_dir_all(sub);
}

fn salvage(dir: &Path) {
    let sub = dir.join("salvage");
    fs::create_dir_all(&sub).expect("mkdir");
    let start_ms = wb_media::now_ms();
    let part = sub.join(format!("{start_ms}.wbrec.part"));
    let mut w = Writer::new(File::create(&part).expect("create"), &header()).expect("writer");
    for sec in 0..60 {
        for f in second_of_media(sec, 2) {
            w.write(&f).expect("write");
        }
    }
    let mut file = w.finish().expect("finish");
    file.write_all(&[1, 0, 0, 0]).expect("torn tail"); // half a record header
    file.sync_data().expect("sync");
    drop(file);
    let mb = fs::metadata(&part).map(|m| m.len()).unwrap_or(0) as f64 / 1e6;
    // Drop the page cache's copy if we can, so the scan reads the card.
    let _ = fs::write("/proc/sys/vm/drop_caches", "1");
    let t = Instant::now();
    let n = store::recover_partials(&sub);
    println!("\n[5] crash recovery: salvaged {n} torn segment ({mb:.1} MB) in {:.0} ms (runs once at recorder start)", ms(t.elapsed()));
    let _ = fs::remove_dir_all(sub);
}

fn playback(dir: &Path, store_dir: &Path) {
    // A synthetic store: 4 indexed 60 s segments at 2 Mbps, written like the recorder does.
    let sub = dir.join("play");
    let base = wb_media::now_ms() - 10 * 60_000;
    for k in 0..4u64 {
        let s = base + k * 60_000;
        let b = store::bucket_dir(&sub, s);
        fs::create_dir_all(&b).expect("bucket");
        let h = Header { h265: false, width: 1920, height: 1080, start_wall_ms: s };
        let mut w = Writer::new(File::create(b.join(format!("{s}-{}.wbrec", s + 60_000))).expect("create"), &h).expect("writer");
        for sec in 0..60 {
            for f in second_of_media(sec, 2) {
                w.write(&f).expect("write");
            }
        }
        wb_media::container::write_index(&store::index_path(&b, s), w.keyframes()).expect("index");
        w.finish().expect("finish").sync_data().expect("sync");
    }
    let seek_times = |label: &str| {
        let mut v = Vec::new();
        let mut rnd: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..12 {
            rnd ^= rnd << 13;
            rnd ^= rnd >> 7;
            rnd ^= rnd << 17;
            let at = base + rnd % (4 * 60_000 - 1_000);
            let _ = fs::write("/proc/sys/vm/drop_caches", "1");
            let t = Instant::now();
            if matches!(Player::open(&sub, None, at, 1.0, Instant::now()), Ok(Some(_))) {
                v.push(ms(t.elapsed()));
            }
        }
        println!("    {label}: Player::open ms p50/p99/max {} ({} of 12 ok)", pct(&mut v), v.len());
    };
    println!("\n[6] playback seek (cold cache, 4 × 60 s segments at 2 Mbps; runs on the media loop thread):");
    seek_times("with index   ");
    for e in fs::read_dir(&sub).into_iter().flatten().flatten() {
        for f in fs::read_dir(e.path()).into_iter().flatten().flatten() {
            if f.path().extension().is_some_and(|x| x == "wbidx") {
                let _ = fs::remove_file(f.path());
            }
        }
    }
    seek_times("without index");

    // Read throughput of one real recorded segment.
    let segs = store::list_segments(store_dir);
    let Some(seg) = segs.get(segs.len() / 2) else { return };
    let _ = fs::write("/proc/sys/vm/drop_caches", "1");
    let t = Instant::now();
    let mut frames = 0u64;
    let mut bytes = 0u64;
    if let Ok(mut r) = Reader::open(&seg.path) {
        while let Some(f) = r.next_frame() {
            frames += 1;
            bytes += f.data.len() as u64;
        }
    }
    let secs = t.elapsed().as_secs_f64();
    let span = (seg.end_ms - seg.start_ms) as f64 / 1000.0;
    println!(
        "    full read of one real {span:.0} s segment ({:.1} MB, {frames} frames): {:.0} ms = {:.1} MB/s, max sustainable playback ≈ {:.0}×",
        bytes as f64 / 1e6,
        secs * 1000.0,
        bytes as f64 / 1e6 / secs,
        span / secs
    );
}
