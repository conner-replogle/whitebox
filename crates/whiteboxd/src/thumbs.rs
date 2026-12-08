//! Recording thumbnails (docs/security.md, "Thumbnails").
//!
//! [`Capture`] runs in the media loop: it asks the camera's thumbnail JPEG
//! channel for a picture every `every` while recording, and one shortly after
//! motion starts (the alert's picture, also kept with the recording). Asking
//! and collecting never block; nothing is taken in setup mode (the lens may
//! be looking at a setup code with a Wi-Fi password in it).
//!
//! [`Server`] runs on its own thread: viewers ask for thumbnails near times
//! (`thumbs` on the control channel) and get one [`ThumbReply`] per time on
//! their `thumbs` data channel. Reading the card happens there, never on the
//! media loop. A viewer's newer request replaces what is left of its older one
//! (scrubbing sends many).
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use wb_device_t31::T31Motion;
use wb_media::{RecordingKeyring, ThumbIndex};
use wb_proto::ThumbReply;

/// After motion starts, wait this long for the picture: whatever moved is
/// then usually in view, not just entering it.
const MOTION_DELAY: Duration = Duration::from_millis(700);

enum Shot {
    Periodic,
    Motion(u64),
}

/// A picture the capture took.
pub enum Taken {
    /// For the recording.
    Periodic(Vec<u8>),
    /// For the motion event that started at `at_ms` (wall); `None` if it
    /// couldn't be taken (the alert goes out without one).
    Motion { at_ms: u64, jpeg: Option<Vec<u8>> },
}

pub struct Capture {
    every: Duration,
    next: Instant,
    motion: Option<(Instant, u64)>,
    inflight: Option<Shot>,
}

impl Capture {
    pub fn new(every: Duration) -> Self {
        // The first one soon after start, once AE has settled.
        Self { every, next: Instant::now() + Duration::from_secs(2), motion: None, inflight: None }
    }

    /// Whether a picture is on its way (the loop should look again soon).
    pub fn busy(&self) -> bool {
        self.inflight.is_some() || self.motion.is_some()
    }

    pub fn motion_started(&mut self, now: Instant, at_ms: u64) {
        self.motion = Some((now + MOTION_DELAY, at_ms));
    }

    /// Take an alert picture for `at_ms` right away (used when an object class
    /// is confirmed after the initial `MOTION_DELAY` picture already completed).
    /// No-op if a motion picture for `at_ms` is already queued or in flight.
    pub fn motion_now(&mut self, now: Instant, at_ms: u64) {
        if self.motion.is_some_and(|(_, a)| a == at_ms)
            || matches!(self.inflight, Some(Shot::Motion(a)) if a == at_ms)
        {
            return;
        }
        self.motion = Some((now, at_ms));
    }

    /// `allowed`: not in setup mode. `recording`: periodic pictures are wanted.
    pub fn tick(&mut self, now: Instant, cam: Option<&mut T31Motion>, allowed: bool, recording: bool, out: &mut Vec<Taken>) {
        let Some(cam) = cam.filter(|c| c.has_thumbnails() && allowed) else {
            // No pictures now: an alert waiting for one goes without.
            if let Some((_, at_ms)) = self.motion.take() {
                out.push(Taken::Motion { at_ms, jpeg: None });
            }
            if let Some(Shot::Motion(at_ms)) = self.inflight.take() {
                out.push(Taken::Motion { at_ms, jpeg: None });
            }
            return;
        };
        if self.inflight.is_some() {
            let got = match cam.poll_thumbnail() {
                Ok(None) => return,
                Ok(Some(jpeg)) => Some(jpeg),
                Err(e) => {
                    log::warn!("thumbs: {e}");
                    None
                }
            };
            match (self.inflight.take().expect("checked"), got) {
                (Shot::Motion(at_ms), jpeg) => out.push(Taken::Motion { at_ms, jpeg }),
                (Shot::Periodic, Some(jpeg)) => out.push(Taken::Periodic(jpeg)),
                (Shot::Periodic, None) => {}
            }
            return;
        }
        let shot = match self.motion {
            Some((due, at_ms)) if now >= due => {
                self.motion = None;
                Shot::Motion(at_ms)
            }
            _ if recording && now >= self.next => {
                self.next = now + self.every;
                Shot::Periodic
            }
            _ => return,
        };
        match cam.request_thumbnail() {
            Ok(()) => self.inflight = Some(shot),
            Err(e) => {
                log::warn!("thumbs: {e}");
                if let Shot::Motion(at_ms) = shot {
                    out.push(Taken::Motion { at_ms, jpeg: None });
                }
            }
        }
    }
}

/// A viewer's request: one picture near each time.
pub struct Request {
    pub device: String,
    pub session: String,
    pub req: u32,
    pub times_ms: Vec<u64>,
    pub tolerance_ms: u64,
}

/// One encoded [`ThumbReply`] for a viewer.
pub struct Reply {
    pub device: String,
    pub session: String,
    pub data: Vec<u8>,
}

pub struct Server {
    tx: Sender<Request>,
    pub rx: Receiver<Reply>,
    /// Most recent hardware-encoded JPEG in RAM (serves live preview thumbnails
    /// even when no SD card is mounted or before the disk index reloads).
    latest: Arc<Mutex<Option<(u64, Vec<u8>)>>>,
}

impl Server {
    pub fn spawn(dir: PathBuf, keyring: Option<Arc<Mutex<RecordingKeyring>>>) -> std::io::Result<Server> {
        let (tx, req_rx) = mpsc::channel();
        // Small: back-pressure from a slow viewer lands on the thread.
        let (out, rx) = mpsc::sync_channel(4);
        let latest = Arc::new(Mutex::new(None));
        let latest_srv = latest.clone();
        thread::Builder::new().name("thumbs".into()).spawn(move || {
            wb_os::lower_thread_priority();
            serve(ThumbIndex::new(dir), latest_srv, keyring, req_rx, out)
        })?;
        Ok(Server { tx, rx, latest })
    }

    pub fn request(&self, r: Request) {
        let _ = self.tx.send(r);
    }

    /// Update the in-RAM latest JPEG snapshot (`wall_ms`, JPEG bytes).
    pub fn note_latest(&self, wall_ms: u64, jpeg: Vec<u8>) {
        if let Ok(mut g) = self.latest.lock() {
            *g = Some((wall_ms, jpeg));
        }
    }
}

struct Item {
    device: String,
    session: String,
    req: u32,
    t: u64,
    tolerance: u64,
}

fn serve(
    mut index: ThumbIndex,
    latest: Arc<Mutex<Option<(u64, Vec<u8>)>>>,
    keyring: Option<Arc<Mutex<RecordingKeyring>>>,
    rx: Receiver<Request>,
    out: SyncSender<Reply>,
) {
    let mut queue: VecDeque<Item> = VecDeque::new();
    loop {
        // Wait for work when idle; otherwise just take what has arrived.
        let first = if queue.is_empty() {
            match rx.recv_timeout(Duration::from_secs(3600)) {
                Ok(r) => Some(r),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            None
        };
        for r in first.into_iter().chain(std::iter::from_fn(|| match rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        })) {
            // A newer request from a viewer replaces its older one.
            queue.retain(|i| !(i.device == r.device && i.session == r.session));
            let tolerance = r.tolerance_ms.min(wb_proto::MAX_THUMB_TOLERANCE_MS);
            queue.extend(r.times_ms.into_iter().take(wb_proto::MAX_THUMBS).map(|t| Item {
                device: r.device.clone(),
                session: r.session.clone(),
                req: r.req,
                t,
                tolerance,
            }));
        }
        let Some(i) = queue.pop_front() else { continue };
        let ring_snap = keyring.as_ref().map(|k| k.lock().unwrap_or_else(|p| p.into_inner()).clone());
        let reply = lookup(&mut index, &latest, ring_snap.as_ref(), i.req, i.t, i.tolerance);
        if out.send(Reply { device: i.device, session: i.session, data: reply.encode() }).is_err() {
            return;
        }
    }
}

fn lookup(
    index: &mut ThumbIndex,
    latest: &Mutex<Option<(u64, Vec<u8>)>>,
    keyring: Option<&RecordingKeyring>,
    req: u32,
    t: u64,
    tolerance: u64,
) -> ThumbReply {
    let none = ThumbReply { req, asked_ms: t, wall_ms: 0, motion: false, jpeg: None };
    let mem = latest.lock().ok().and_then(|g| {
        let (w, j) = g.as_ref()?;
        (w.abs_diff(t) <= tolerance).then(|| (*w, j.clone()))
    });
    // Twice: retention may have retired a file the index still lists.
    let mut disk: Option<(u64, bool, Vec<u8>)> = None;
    for _ in 0..2 {
        let Some(f) = index.nearest(t, tolerance, wb_media::now_ms()) else { break };
        match wb_media::thumbs::read_keyring(&f.path, keyring, &f.entry) {
            Ok(jpeg) => {
                disk = Some((f.entry.wall_ms, f.entry.flags & wb_media::thumbs::MOTION != 0, jpeg));
                break;
            }
            Err(e) => {
                log::debug!("thumbs: {}: {e}", f.path.display());
                index.invalidate(f.entry.wall_ms);
            }
        }
    }
    match (mem, disk) {
        (Some((mw, mj)), Some((dw, dm, dj))) => {
            if mw.abs_diff(t) < dw.abs_diff(t) {
                ThumbReply { req, asked_ms: t, wall_ms: mw, motion: false, jpeg: Some(mj) }
            } else {
                ThumbReply { req, asked_ms: t, wall_ms: dw, motion: dm, jpeg: Some(dj) }
            }
        }
        (Some((mw, mj)), None) => ThumbReply { req, asked_ms: t, wall_ms: mw, motion: false, jpeg: Some(mj) },
        (None, Some((dw, dm, dj))) => ThumbReply { req, asked_ms: t, wall_ms: dw, motion: dm, jpeg: Some(dj) },
        (None, None) => none,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_the_nearest_picture_or_none() {
        let dir = std::env::temp_dir().join(format!("wb-thumbserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = wb_media::RecordingKey::generate();
        let start = 1_700_000_000_000u64;
        let b = wb_media::store::bucket_dir(&dir, start);
        std::fs::create_dir_all(&b).unwrap();
        let mut w = wb_media::thumbs::ThumbWriter::create(&wb_media::thumbs::thumbs_path(&b, start), Some(&key)).unwrap();
        for i in 0..6 {
            w.append(start + i * 10_000, (i == 3) as u8, format!("pic {i}").as_bytes()).unwrap();
        }
        drop(w);
        let srv = Server::spawn(dir.clone(), Some(Arc::new(Mutex::new(RecordingKeyring::single(key))))).unwrap();
        let ask = |req, times: Vec<u64>| Request { device: "d".into(), session: "s".into(), req, times_ms: times, tolerance_ms: 4_000 };
        srv.request(ask(1, vec![start + 31_000, start + 100_000]));
        let a = ThumbReply::decode(&srv.rx.recv_timeout(Duration::from_secs(5)).unwrap().data).unwrap();
        assert_eq!((a.req, a.wall_ms, a.motion, a.jpeg.as_deref()), (1, start + 30_000, true, Some(&b"pic 3"[..])));
        let b2 = ThumbReply::decode(&srv.rx.recv_timeout(Duration::from_secs(5)).unwrap().data).unwrap();
        assert_eq!((b2.asked_ms, b2.jpeg), (start + 100_000, None));
        // In-RAM latest thumbnail serves live preview even when absent from disk.
        srv.note_latest(start + 101_000, b"live pic".to_vec());
        srv.request(ask(2, vec![start + 100_000]));
        let b3 = ThumbReply::decode(&srv.rx.recv_timeout(Duration::from_secs(5)).unwrap().data).unwrap();
        assert_eq!((b3.req, b3.wall_ms, b3.jpeg.as_deref()), (2, start + 101_000, Some(&b"live pic"[..])));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
