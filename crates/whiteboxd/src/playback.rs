//! Recorded playback, off the media loop. Each playing viewer gets a thread
//! that owns the `Player` (SD reads, seeking, segment changes, pacing) and
//! hands due frames to the loop over a bounded channel. Before this, all of
//! that ran on the media loop: a seek or a fast playback stalled live video
//! for everyone for up to 2 s (wb-loadgen playback phases).
//!
//! The loop never blocks on a feed: it drains what is ready each pass. A slow
//! card fills nothing but this viewer's channel. Dropping a `Feed` ends its
//! thread (its sends fail, its command channel disconnects); it is never
//! joined, so the loop cannot wait on an in-progress SD read.
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use wb_media::{FrameKind, MediaFrame, Player, RecordingKeyring};

/// Above this speed only keyframes are sent (and no audio): fast-forward costs
/// a frame every few seconds of recording instead of `speed` × the bitrate.
pub const KEYFRAMES_ONLY_ABOVE: f32 = 2.0;
/// Frames buffered between the thread and the loop (~3 s at 30 fps + audio).
const QUEUE: usize = 128;

pub enum Cmd {
    Pause,
    Resume,
    Speed(f32),
}

pub enum Item {
    /// The recording was opened and positioned: playback has started.
    Opened,
    NotFound,
    Failed(String),
    /// A frame and the instant it was due (its presentation time).
    Frame { frame: MediaFrame, due: Instant },
    Position { ms: u64, speed: f32, paused: bool },
    Ended,
}

pub struct Feed {
    cmd: Sender<Cmd>,
    pub rx: Receiver<Item>,
    /// The `play` request to acknowledge once the thread reports `Opened`.
    pub pending_ack: Option<Option<u32>>,
    pub opened: bool,
}

impl Feed {
    pub fn start(
        dirs: Vec<PathBuf>,
        keyring: Option<Arc<Mutex<RecordingKeyring>>>,
        start_ms: u64,
        speed: f32,
        ack: Option<u32>,
    ) -> std::io::Result<Feed> {
        let ring = keyring.map(|k| k.lock().unwrap_or_else(|p| p.into_inner()).clone());
        let (cmd, cmd_rx) = mpsc::channel();
        let (out, rx) = mpsc::sync_channel(QUEUE);
        thread::Builder::new().name("playback".into()).spawn(move || {
            wb_os::set_thread_nice(5);
            run(dirs, ring, start_ms, speed, cmd_rx, out)
        })?;
        Ok(Feed { cmd, rx, pending_ack: Some(ack), opened: false })
    }

    pub fn command(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }
}

fn wanted(f: &MediaFrame, speed: f32) -> bool {
    match f.kind {
        FrameKind::Audio => (speed - 1.0).abs() < 0.01,
        FrameKind::Video => speed <= KEYFRAMES_ONLY_ABOVE || f.keyframe,
    }
}

fn run(dirs: Vec<PathBuf>, keyring: Option<RecordingKeyring>, start_ms: u64, speed: f32, cmd: Receiver<Cmd>, out: SyncSender<Item>) {
    let mut player = match Player::open_keyring_live(&dirs, keyring, start_ms, speed, wb_media::now_ms(), Instant::now()) {
        Ok(Some(p)) => p,
        Ok(None) => return drop(out.send(Item::NotFound)),
        Err(e) => return drop(out.send(Item::Failed(e.to_string()))),
    };
    if out.send(Item::Opened).is_err() {
        return;
    }
    let apply = |player: &mut Player, c: Cmd| {
        let now = Instant::now();
        match c {
            Cmd::Pause => player.pause(now),
            Cmd::Resume => player.resume(now),
            Cmd::Speed(s) => player.set_speed(s, now),
        }
    };
    let mut last_position = Instant::now() - Duration::from_secs(1);
    loop {
        loop {
            match cmd.try_recv() {
                Ok(c) => apply(&mut player, c),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let now = Instant::now();
        if now.duration_since(last_position) >= Duration::from_secs(1) {
            last_position = now;
            let pos = Item::Position { ms: player.position_ms(), speed: player.speed(), paused: player.is_paused() };
            // Position is advisory: never block on it.
            if let Err(TrySendError::Disconnected(_)) = out.try_send(pos) {
                return;
            }
        }
        loop {
            let due = player.next_due();
            let Some(frame) = player.poll(Instant::now()) else { break };
            if wanted(&frame, player.speed()) {
                let due = due.unwrap_or_else(Instant::now);
                // Blocking send: back-pressure lands on this thread, not the loop.
                if out.send(Item::Frame { frame, due }).is_err() {
                    return;
                }
            }
        }
        if player.is_done() {
            let _ = out.send(Item::Ended);
            return;
        }
        let wait = player
            .next_due()
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_millis(50))
            .min(Duration::from_millis(50));
        match cmd.recv_timeout(wait) {
            Ok(c) => apply(&mut player, c),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}
