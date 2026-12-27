//! The media loop: one thread, one poll() over the UDP socket, the encoder
//! fd and the signaling wake pipe. str0m is sans-IO, so this loop owns all
//! I/O and time.
//!
//! Per pass: drain viewers → wait for I/O → signaling → network input →
//! video (live fan-out + recorder) → mic (Opus: live + recorder) → playback
//! pumps → motion → thumbnails → housekeeping. Every drain is bounded so no source can
//! starve the loop.
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use str0m::media::{Frequency, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::Input;
use wb_core::{
    AudioSink, AudioSource, AutoDayNight, AutoDayNightConfig, DayNight, EncodedFrame, MotionTransition, NightVision,
    PcmFrame, Ptz, Result, VideoSource,
};
use wb_device_t31::T31Camera;
use wb_media::{now_ms, CloudState, MediaFrame, MotionBookmark, Recorder, RecordingKeyring};
use wb_os::PollFd;
use wb_proto::{
    CameraEvent, CameraState, CloudMode, ControlFrame, ControlMsg, DetectClass, ErrorCode, MotionSpan, NightMode,
    OtaStatus, PtzState, RecordingSpan, StorageConfig,
};

use crate::cloud::{local_retention_policy, CloudSync};
use crate::detect::DetectorCtl;
use crate::motion::MotionCtl;
use crate::ota::OtaConfig;
use crate::peer::{Peer, PeerEvent};
use crate::prefs::PrefsFile;
use crate::playback::{Cmd, Feed, Item};
use crate::setup::{Setup, Tone, Tones};
use crate::voice::{Phrase, Sound};
use crate::signaling::{FromMedia, SharedTrust, Signaling, ToMedia};
use wb_proto::DeviceRole;
use wb_trust::Action;
use crate::stun::Stun;
use crate::thumbs::{Capture, Request as ThumbRequest, Server as ThumbServer, Taken};

#[derive(Debug, Clone)]
pub struct Options {
    pub audio: bool,
    pub opus_complexity: u8,
    pub max_viewers: usize,
    pub night: NightMode,
    pub stun_server: String,
    /// Recording store, if recording is enabled.
    pub rec_dir: Option<PathBuf>,
    /// Epoch keyring recordings are sealed with.
    pub rec_keyring: Option<Arc<Mutex<RecordingKeyring>>>,
    /// Configured local SD budget in bytes (`u64::MAX` = whole card minus min_free).
    pub rec_max_bytes: u64,
    /// Initial storage config (prefs merged with optional env overrides).
    pub initial_storage: StorageConfig,
    /// Exit if the encoder delivers no frame for this long (`None`: never).
    pub stall_after: Option<Duration>,
    /// Settings changed from the app (motion tracking).
    pub prefs: PathBuf,
    /// A recording thumbnail this often (`None`: no thumbnails).
    pub thumbs_every: Option<Duration>,
    /// Directory containing `yolo11n_int8.{param,bin}` (`None`: detection disabled).
    pub detect_dir: Option<PathBuf>,
    /// GitHub Releases OTA configuration (`None`: OTA disabled).
    pub ota: Option<OtaConfig>,
}

/// Describe an error without trusting its string fields. A loop error once
/// carried a `&'static str` with a ~1.98 GB length (memory corruption), and
/// `to_string()` aborted on the allocation. Print each string's address and
/// length (resolvable against the binary's .rodata) and its text only when
/// the length is sane.
fn describe_error(e: &wb_core::Error) -> String {
    fn s(v: &'static str) -> String {
        if v.len() <= 128 {
            format!("{v:?}")
        } else {
            format!("<corrupt &str at {:p}, len {}>", v.as_ptr(), v.len())
        }
    }
    match e {
        wb_core::Error::Hardware { op, code } => format!("hardware: {} failed ({code})", s(op)),
        wb_core::Error::Io(io) => format!("io: kind {:?}, os error {:?}", io.kind(), io.raw_os_error()),
        wb_core::Error::Busy(w) => format!("busy: {}", s(w)),
        wb_core::Error::Invalid(w) => format!("invalid: {}", s(w)),
        wb_core::Error::Unsupported(w) => format!("unsupported: {}", s(w)),
    }
}

/// Exit status after a video stall. The supervisor restarts us.
pub const EXIT_STALLED: i32 = 3;
/// Exit status after a hardware/OS error inside the media loop.
pub const EXIT_LOOP_ERROR: i32 = 4;

/// Inside the media loop: on error, record what failed and leave the loop.
/// The error is logged *before* anything is torn down (libimp teardown has
/// been seen to hang after such errors, which used to hide the error).
macro_rules! or_fatal {
    ($fatal:ident, $label:lifetime, $what:expr, $e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => {
                // Name the call first: formatting a corrupted error has aborted us.
                log::error!("media: {} returned an error", $what);
                $fatal = Some(($what, describe_error(&e)));
                break $label;
            }
        }
    };
}

/// While this file exists the loop stops draining the encoder, so the stall
/// path can be tested on a real camera (`touch` it, watch the restart).
const FAKE_STALL_FILE: &str = "/run/whitebox/fake-stall";

/// A counter rewritten every second from the media loop. The supervisor
/// restarts us if it stops changing (a hung loop never reaches the stall check).
const HEARTBEAT_FILE: &str = "/run/whitebox/heartbeat";

/// How long a read setup code waits for its phone before the camera listens again.
const CLAIM_WAIT: Duration = Duration::from_secs(15 * 60);
/// In setup mode, how often to say again how to show the code.
const SETUP_REMINDER: Duration = Duration::from_secs(60);

/// Extra peer slots reserved for standby connections (ICE/DTLS/SCTP only, no media)
/// so phones sitting on the camera list stay pre-connected without blocking real viewers.
const MAX_STANDBY_PEERS: usize = 8;

pub fn run(
    mut cam: T31Camera,
    sig: Signaling,
    trust: SharedTrust,
    rec: Option<Recorder>,
    cloud: Option<CloudSync>,
    opts: Options,
    stop: &AtomicBool,
) -> Result<()> {
    // Win the single MIPS core over recording, signaling, playback, thumbs, and IVS.
    wb_os::raise_thread_priority();

    let udp = UdpSocket::bind("0.0.0.0:0")?;
    udp.set_nonblocking(true)?;
    match wb_os::set_send_buffer(udp.as_raw_fd(), 1 << 20) {
        Ok(n) => log::info!("media: udp send buffer {} KB", n / 1024),
        Err(e) => log::warn!("media: udp send buffer: {e}"),
    }
    match wb_os::set_recv_buffer(udp.as_raw_fd(), 256 << 10) {
        Ok(n) => log::info!("media: udp recv buffer {} KB", n / 1024),
        Err(e) => log::warn!("media: udp recv buffer: {e}"),
    }
    let host = SocketAddr::new(local_ip(), udp.local_addr()?.port());
    log::info!(
        "media: udp {host}, ≤{} viewers, audio {}, recording {}, motion {}, talk-back {}",
        opts.max_viewers,
        opts.audio,
        rec.is_some(),
        cam.motion().is_some(),
        cam.speaker().is_some()
    );

    // One DTLS certificate for every viewer of this process (see Peer::answer).
    let t = Instant::now();
    let dtls_cert = str0m::crypto::from_feature_flags()
        .dtls_provider
        .generate_certificate()
        .ok_or(wb_core::Error::Invalid("DTLS certificate generation failed"))?;
    log::info!("media: DTLS certificate generated in {:?}", t.elapsed());

    // Ready-made Rtc instances, so answering a viewer doesn't stall the loop for
    // the ~250 ms str0m spends creating one (measured). A low-priority thread keeps
    // two spares; when it can't keep up the loop builds one inline, as before.
    let (spare_tx, spares) = std::sync::mpsc::sync_channel::<str0m::Rtc>(2);
    {
        let cert = dtls_cert.clone();
        std::thread::Builder::new().name("rtc-pool".into()).spawn(move || {
            wb_os::lower_thread_priority();
            while spare_tx.send(Peer::new_rtc(&cert)).is_ok() {}
        })?;
    }

    let mut stun = Stun::new();
    let mut stun_addr: Option<SocketAddr> = None;
    let mut stun_resolving = false;
    let mut next_stun = Instant::now();
    let mut next_mic = Instant::now();

    let mut opus = if opts.audio {
        Some(opus::Encoder::new(&opus::EncoderConfig::voice_16k(opts.opus_complexity)).map_err(|e| {
            log::error!("opus: {e}");
            wb_core::Error::Invalid("opus encoder init failed")
        })?)
    } else {
        None
    };
    let mut opus_fec = true;
    let mut talk = if cam.speaker().is_some() { opus::Decoder::new(16_000, 1).ok() } else { None };
    let mut opus_buf = vec![0u8; 1500];
    let mut pcm_buf = vec![0i16; 16_000 / 50 * 6]; // up to 120 ms

    let started = Instant::now();
    let mut prefs = PrefsFile::load(&opts.prefs);
    prefs.prefs.storage = opts.initial_storage.clone();
    if let Some(name) = prefs.prefs.name.as_deref().and_then(|n| wb_proto::check_camera_name(n).ok()) {
        trust.lock().unwrap_or_else(|p| p.into_inner()).set_name(name);
    }
    crate::privacy::startup(&mut cam, &mut prefs);
    crate::devmode::startup(prefs.prefs.dev_mode);
    // Results of work a control message started on another thread.
    let (late_tx, late_rx) = std::sync::mpsc::channel::<Late>();
    let mut ota_status: Option<OtaStatus> = None;
    let mut night_mode = opts.night;
    let mut auto = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
    if let Some(n) = cam.night() {
        n.set_mode(if night_mode == NightMode::Night && !prefs.prefs.privacy { DayNight::Night } else { DayNight::Day })?;
    }
    let mut next_light = Instant::now() + Duration::from_secs(2);
    let mut light_logged = false;
    let mut last_video = Instant::now();
    let mut fake_stall = false;
    let mut next_stall_check = Instant::now();
    let mut heartbeat: u64 = 0;
    let mut sent_viewers = ViewerCounts::default();

    let mut motion = MotionCtl::new(started, prefs.prefs.tracking);
    let mut detector = opts.detect_dir.as_deref().and_then(DetectorCtl::spawn);
    let detection_enabled = detector.is_some();
    motion.set_semantic_mode(detection_enabled);
    let mut capture = opts.thumbs_every.map(Capture::new);
    let mut taken = Vec::new();
    // Thumbnails for viewers, read off the card on their own thread.
    let thumb_server = match (&opts.rec_dir, opts.thumbs_every) {
        (Some(dir), Some(_)) => Some(ThumbServer::spawn(dir.clone(), opts.rec_keyring.clone())?),
        _ => None,
    };
    let thumbnails = thumb_server.is_some() && cam.motion().is_some_and(|m| m.has_thumbnails());
    // A reply waiting for its viewer's channel to drain.
    let mut held_thumb: Option<crate::thumbs::Reply> = None;
    // Alert picture held until the detector finishes classifying the event.
    let mut pending_alert: Option<(u64, Option<Vec<u8>>)> = None;
    // Debounced save of the user's resting pan/tilt position after manual PTZ.
    let mut pose_dirty_at: Option<Instant> = None;

    let mut setup = Setup::spawn()?;
    let mut tones = Tones::default();
    // Spoken prompts (voice.rs): the button, setup mode and onboarding talk.
    let (voice, voice_pcm) = crate::voice::spawn(crate::voice::DIR);
    crate::button::spawn(voice.clone());
    crate::onboard::spawn(trust.clone(), voice.clone());
    let mut next_reminder = Instant::now();
    // Setup mode ended because a code was read (not because it timed out).
    let mut code_taken = false;
    let mut next_tick = Instant::now();
    // When the camera started waiting for a phone to claim it (setup.rs).
    let mut claim_wait: Option<Instant> = None;
    let mut next_claim_check = Instant::now();
    let mut rec_paused = false;
    // Wait for NTP (/run/sync_success) before writing recording segments so
    // filenames and bookmarks don't get stamped with the firmware build date.
    // Bounded so an offline camera still records eventually.
    const CLOCK_SYNC_FILE: &str = "/run/sync_success";
    const CLOCK_WAIT_MAX: Duration = Duration::from_secs(180);
    let mut clock_ok = std::path::Path::new(CLOCK_SYNC_FILE).exists();
    let mut next_clock_check = Instant::now() + Duration::from_secs(1);
    let clock_fallback = Instant::now() + CLOCK_WAIT_MAX;
    // Talk-back audio arriving (for the log: start / stop / peak).
    let mut talk_since: Option<Instant> = None;
    let mut talk_last = Instant::now();
    let mut talk_peak: i32 = 0;

    let mut peers: Vec<Peer> = Vec::new();
    let mut events = Vec::new();
    let mut buf = vec![0u8; 2048];
    let mut stats = Stats::new();
    let mut scratch = Vec::new();
    let mut fatal: Option<(&str, String)> = None;

    let mut pass_start = Instant::now();
    let mut poll_wait = Duration::ZERO;
    let mut step8_more_tx = false;
    let mut step8_wake: Option<Instant> = None;
    'main: while !stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        // Busy time of the previous pass (excludes the poll wait, measured below).
        stats.note_pass(busy_since(pass_start, now, &mut poll_wait));
        pass_start = now;

        // 0. Late results & cloud upload feedback.
        if let (Some(c), Some(r)) = (cloud.as_ref(), rec.as_ref()) {
            c.drain_uploaded(|start_ms| r.mark_cloud_state(start_ms, CloudState::Uploaded));
        }
        while let Ok(l) = late_rx.try_recv() {
            match l {
                Late::DevMode(on) => {
                    prefs.prefs.dev_mode = on;
                    if let Err(e) = prefs.save() {
                        log::error!("prefs: {e}");
                    }
                }
                Late::Reply { session, frame } => {
                    if let Some(p) = peers.iter_mut().find(|p| p.session == session) {
                        p.send_control(&frame);
                    }
                }
                Late::Ota(status) => {
                    let frame = ControlFrame::new(ControlMsg::OtaProgress { status: status.clone() });
                    ota_status = Some(status);
                    for p in peers.iter_mut() {
                        p.send_control(&frame);
                    }
                }
                Late::StunAddr(addr) => {
                    stun_resolving = false;
                    stun_addr = addr;
                    if let Some(a) = stun_addr {
                        let _ = udp.send_to(&stun.request(), a);
                    }
                }
            }
        }

        // 1. Drain every viewer: transmits (bounded per pass), events, next timeout.
        //    If step 8 already flushed a full TX chunk for this frame, skip a second
        //    immediate burst so the 1 ms Wi-Fi pacing wait in step 2 runs first.
        let mut next_wake = now + Duration::from_millis(500);
        let more_tx = if std::mem::take(&mut step8_more_tx) {
            if let Some(t) = step8_wake.take() {
                next_wake = next_wake.min(t);
            }
            true
        } else {
            step8_wake = None;
            let (wake, more) = drain_peers(
                now,
                &mut peers,
                &mut events,
                &udp,
                &mut stats,
                &mut cam,
                &sig,
                &trust,
                rec.as_ref(),
                cloud.as_ref(),
                &opts,
                thumb_server.as_ref().filter(|_| thumbnails),
                &late_tx,
                host.ip(),
                ota_status.as_ref(),
                detection_enabled,
                &mut night_mode,
                &mut auto,
                &mut motion,
                &mut prefs,
                &mut pose_dirty_at,
                &mut talk,
                &mut pcm_buf,
                &mut talk_since,
                &mut talk_last,
                &mut talk_peak,
            );
            if let Some(t) = wake {
                next_wake = next_wake.min(t);
            }
            more
        };
        // Playback threads pace their own frames; drain them at least every 10 ms.
        if peers.iter().any(|p| p.playback.is_some()) {
            next_wake = next_wake.min(now + Duration::from_millis(10));
        }

        // 2. Wait for I/O. The mic and IVS have no fd: align wakeups to the next
        //    20 ms mic frame instead of polling blindly at 100 Hz. When a keyframe
        //    burst hit the per-pass TX cap, pace the next 24-pkt chunk by 1 ms to
        //    keep control/UDP responsive and avoid overflowing the Wi-Fi SDIO queue.
        let video_fd = cam.video().and_then(|v| v.ready_fd()).unwrap_or(-1);
        let mut fds = [PollFd::new(udp.as_raw_fd()), PollFd::new(video_fd), PollFd::new(sig.wake_fd())];
        if opus.is_some() {
            next_wake = next_wake.min(next_mic);
        }
        // Round sub-millisecond waits UP to 1 ms so poll() never busy-spins
        // with timeout 0 while waiting for a future timer (e.g. next_mic).
        // When pacing a multi-chunk keyframe (more_tx), give the 2.4 GHz Wi-Fi
        // TX queue 1 ms to drain between 24-packet chunks.
        let wait_dur = next_wake.saturating_duration_since(Instant::now());
        let mut wait = if more_tx {
            1
        } else if wait_dur.is_zero() {
            0
        } else {
            wait_dur.as_millis().max(1) as i32
        };
        if tones.pending() || capture.as_ref().is_some_and(|c| c.busy()) || pending_alert.is_some() {
            wait = wait.min(20);
        }
        let waited = Instant::now();
        or_fatal!(fatal, 'main, "poll", wb_os::poll_readable(&mut fds, wait.max(0)).map_err(wb_core::Error::Io));
        poll_wait += waited.elapsed();
        let now = Instant::now();

        // 3. Signaling.
        if fds[2].readable {
            sig.drain_wake();
        }
        while let Ok(msg) = sig.rx.try_recv() {
            match msg {
                ToMedia::Offer { device, session, sdp, standby } => {
                    // Signaling checked the sender, but a revoke may have been
                    // handled since this offer was queued.
                    if trust.lock().unwrap_or_else(|p| p.into_inner()).role(&device).is_none() {
                        log::info!("media: dropping an offer from {device}: no longer paired");
                        continue;
                    }
                    peers.retain(|p| !(p.session == session && p.device == device));
                    // A viewer that never finished connecting can't hold a slot.
                    peers.retain(|p| p.connected || p.created.elapsed() < Duration::from_secs(20));
                    // Enforce the active streaming cap only for offers that want media right
                    // away; standby peers check the cap when they later send `live` or `play`.
                    let active = peers.iter().filter(|p| p.is_streaming()).count();
                    if !standby && active >= opts.max_viewers {
                        log::info!("media: at the {}-viewer limit, refusing {session}", opts.max_viewers);
                        let message = format!(
                            "The camera is already streaming to {} viewers, its limit. It will connect when someone leaves.",
                            opts.max_viewers
                        );
                        sig.send(FromMedia::Error { device, session, code: ErrorCode::Busy, message });
                        continue;
                    }
                    // Bound total peer memory (live + standby); evict the oldest standby peer
                    // first so standby connections never block a real viewer or wedge the camera.
                    let max_total = opts.max_viewers.saturating_add(MAX_STANDBY_PEERS);
                    if peers.len() >= max_total {
                        if let Some(idx) = peers.iter().position(|p| !p.is_streaming()) {
                            let evicted = peers.remove(idx);
                            log::info!("media: evicting standby peer {} to make room for {session}", evicted.session);
                        } else {
                            log::info!("media: at total peer limit ({max_total}), refusing {session}");
                            let message = format!(
                                "The camera is already streaming to {} viewers, its limit. It will connect when someone leaves.",
                                opts.max_viewers
                            );
                            sig.send(FromMedia::Error { device, session, code: ErrorCode::Busy, message });
                            continue;
                        }
                    }
                    let t = Instant::now();
                    let (rtc, pooled) = match spares.try_recv() {
                        Ok(rtc) => (rtc, true),
                        Err(_) => (Peer::new_rtc(&dtls_cert), false),
                    };
                    match Peer::answer(device.clone(), session.clone(), &sdp, host, stun.mapped, standby, rtc) {
                        Ok((peer, answer)) => {
                            log::info!(
                                "media: answering viewer {session}{} (answer built in {:?}, {})",
                                if standby { " [standby]" } else { "" },
                                t.elapsed(),
                                if pooled { "pooled rtc" } else { "rtc built inline" }
                            );
                            peers.push(peer);
                            sig.send(FromMedia::Answer { device, session, sdp: answer });
                        }
                        Err(message) => {
                            log::warn!("media: offer {session} rejected: {message}");
                            sig.send(FromMedia::Error { device, session, code: ErrorCode::BadRequest, message });
                        }
                    }
                }
                ToMedia::Hangup { device, session } => peers.retain(|p| !(p.session == session && p.device == device)),
                ToMedia::Revoked(id) => {
                    drop_revoked(&mut peers, std::slice::from_ref(&id));
                    if let Some(c) = cloud.as_ref() {
                        c.on_devices_changed(true);
                    }
                }
                ToMedia::DevicesPublished => {
                    if let Some(c) = cloud.as_ref() {
                        c.on_devices_changed(false);
                    }
                }
                ToMedia::JoinRequested(request) => {
                    let t = trust.lock().unwrap_or_else(|p| p.into_inner());
                    let msg = ControlFrame::new(ControlMsg::JoinRequest { request });
                    for p in peers.iter_mut().filter(|p| t.role(&p.device) == Some(DeviceRole::Owner)) {
                        p.send_control(&msg);
                    }
                }
            }
        }

        // 4. Network input → our STUN client or the owning viewer.
        let mut got_peer_udp = false;
        if fds[0].readable {
            for _ in 0..256 {
                let Ok((n, source)) = udp.recv_from(&mut buf) else { break };
                stats.rx_bytes += n as u64;
                if stun.handle(&buf[..n]) {
                    continue;
                }
                let Ok(contents) = (&buf[..n]).try_into() else { continue };
                let input = Input::Receive(now, Receive { proto: Protocol::Udp, source, destination: host, contents });
                if let Some(p) = peers.iter_mut().find(|p| p.rtc.accepts(&input)) {
                    let _ = p.rtc.handle_input(input);
                    got_peer_udp = true;
                }
            }
        }
        // Dispatch incoming control/PTZ/talkback/NACKs immediately (< 1 ms)
        // before video encoding, motion polling, or NV12 snapshots run.
        if got_peer_udp {
            let (wake, more) = drain_peers(
                now,
                &mut peers,
                &mut events,
                &udp,
                &mut stats,
                &mut cam,
                &sig,
                &trust,
                rec.as_ref(),
                cloud.as_ref(),
                &opts,
                thumb_server.as_ref().filter(|_| thumbnails),
                &late_tx,
                host.ip(),
                ota_status.as_ref(),
                detection_enabled,
                &mut night_mode,
                &mut auto,
                &mut motion,
                &mut prefs,
                &mut pose_dirty_at,
                &mut talk,
                &mut pcm_buf,
                &mut talk_since,
                &mut talk_last,
                &mut talk_peak,
            );
            if more {
                step8_more_tx = true;
                step8_wake = wake;
            }
        }

        // No recording while in setup mode (the footage would show the setup
        // code, and any Wi-Fi password in it, held up to the lens), privacy mode,
        // or before the wall clock has been synced by NTP.
        if !clock_ok && now >= next_clock_check {
            next_clock_check = now + Duration::from_secs(1);
            if std::path::Path::new(CLOCK_SYNC_FILE).exists() {
                clock_ok = true;
                log::info!("media: clock synced; recording allowed");
            } else if now >= clock_fallback {
                clock_ok = true;
                log::warn!("media: clock still unsynced after {} s; allowing recording anyway", CLOCK_WAIT_MAX.as_secs());
            }
        }
        let private = prefs.prefs.privacy;
        let pause = setup.active() || private || !clock_ok;
        let rec_now = rec.as_ref().filter(|_| !pause);
        if pause != rec_paused {
            rec_paused = pause;
            let why = if setup.active() {
                "setup"
            } else if private {
                "privacy"
            } else {
                "clock"
            };
            log::info!("media: recording {}", if rec_paused { format!("paused for {why}") } else { "resumed".into() });
            // Segments must start on a keyframe.
            if !rec_paused {
                if let Some(v) = cam.video() {
                    let _ = v.request_keyframe();
                }
            }
        }

        // 5. Video: drain the encoder whenever its eventfd signaled ready (or when
        //    no fd is available); fan each frame out live and to the recorder.
        let mut wrote_live = false;
        if fds[1].readable || video_fd < 0 {
            if let Some(video) = cam.video().filter(|_| !fake_stall) {
                for _ in 0..8 {
                    let Some(frame) = or_fatal!(fatal, 'main, "video", video.next_frame(false)) else { break };
                    stats.frames += 1;
                    last_video = now;
                    let live = !private && peers.iter().any(|p| p.wants_live());
                    if !live && rec_now.is_none() {
                        continue;
                    }
                    let pts_us = frame.pts_us().max(0) as u64;
                    let data: &[u8] = match frame.as_contiguous() {
                        Some(d) => d,
                        None => {
                            scratch.clear();
                            frame.copy_to(&mut scratch);
                            &scratch
                        }
                    };
                    if frame.is_keyframe() {
                        stats.max_kf_bytes = stats.max_kf_bytes.max(data.len() as u64);
                    }
                    if live {
                        let ts = MediaTime::new(pts_us * 9 / 100, Frequency::NINETY_KHZ);
                        for p in peers.iter_mut() {
                            p.write_live_video(now, ts, data);
                        }
                        wrote_live = true;
                    }
                    if let Some(r) = rec_now {
                        r.send(MediaFrame::video(pts_us, frame.is_keyframe(), r.buf_from_slice(data)));
                    }
                }
            }
        }

        // 6. Audio: drain the mic ring on its 20 ms cadence (avoiding redundant
        //    ioctls on every video/UDP wake); encode only if someone listens or records.
        if now >= next_mic {
            if let (Some(mic), Some(enc)) = (cam.mic(), opus.as_mut()) {
                let listeners = !private && peers.iter().any(|p| p.wants_live_audio());
                // Only run SILK in-band FEC when live WebRTC listeners exist.
                if listeners != opus_fec {
                    let _ = enc.set_inband_fec(listeners);
                    opus_fec = listeners;
                }
                let mut got_any = false;
                for _ in 0..16 {
                    let Some(f) = or_fatal!(fatal, 'main, "mic", mic.read(0)) else { break };
                    got_any = true;
                    if !listeners && rec_now.is_none() {
                        continue;
                    }
                    let pts_us = f.pts_us().max(0) as u64;
                    match enc.encode(f.samples(), &mut opus_buf) {
                        Ok(len) => {
                            if listeners {
                                let ts = MediaTime::new(pts_us * 48 / 1000, Frequency::FORTY_EIGHT_KHZ);
                                for p in peers.iter_mut() {
                                    p.write_live_audio(now, ts, &opus_buf[..len]);
                                }
                                wrote_live = true;
                            }
                            if let Some(r) = rec_now {
                                r.send(MediaFrame::audio(pts_us, r.buf_from_slice(&opus_buf[..len])));
                            }
                        }
                        Err(e) => log::debug!("opus: {e}"),
                    }
                }
                next_mic = now + Duration::from_millis(if got_any { 20 } else { 4 });
            }
        }

        // 7. Playback: take what each viewer's playback thread has ready (bounded per
        //    pass), acknowledge `play` once it opened, relay position, finish.
        for p in peers.iter_mut() {
            let Some(mut feed) = p.playback.take() else { continue };
            let mut keep = true;
            for _ in 0..96 {
                match feed.rx.try_recv() {
                    Ok(Item::Frame { frame, due }) => p.write_recorded(now, &frame, due),
                    Ok(Item::Opened) => {
                        feed.opened = true;
                        if let Some(id) = feed.pending_ack.take() {
                            p.send_control(&ControlFrame::ok(id));
                        }
                    }
                    Ok(Item::NotFound) => {
                        if let Some(id) = feed.pending_ack.take() {
                            p.send_control(&ControlFrame::err(id, ErrorCode::NotFound, "nothing recorded at or after that time"));
                        }
                        keep = false;
                        break;
                    }
                    Ok(Item::Failed(e)) => {
                        if let Some(id) = feed.pending_ack.take() {
                            p.send_control(&ControlFrame::err(id, ErrorCode::Internal, e));
                        }
                        keep = false;
                        break;
                    }
                    Ok(Item::Position { ms, speed, paused }) => {
                        p.send_control(&ControlFrame::new(ControlMsg::Playback { position_ms: ms, speed, paused }));
                    }
                    Ok(Item::Ended) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        p.send_control(&ControlFrame::new(ControlMsg::PlaybackEnded));
                        keep = false;
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
            if keep {
                p.playback = Some(feed);
            } else if p.wants_live() {
                // Back to live (wants_live is true again): resume with a keyframe.
                if let Some(v) = cam.video() {
                    let _ = v.request_keyframe();
                }
            }
        }

        // 8. Advance str0m's clocks and flush freshly queued live media onto
        //    UDP immediately before motion/detect/thumbnails run (so an NV12
        //    snap never delays sending the frame that just arrived).
        for p in peers.iter_mut() {
            let _ = p.rtc.handle_input(Input::Timeout(now));
        }
        if wrote_live {
            let (wake, more) = drain_peers(
                now,
                &mut peers,
                &mut events,
                &udp,
                &mut stats,
                &mut cam,
                &sig,
                &trust,
                rec.as_ref(),
                cloud.as_ref(),
                &opts,
                thumb_server.as_ref().filter(|_| thumbnails),
                &late_tx,
                host.ip(),
                ota_status.as_ref(),
                detection_enabled,
                &mut night_mode,
                &mut auto,
                &mut motion,
                &mut prefs,
                &mut pose_dirty_at,
                &mut talk,
                &mut pcm_buf,
                &mut talk_since,
                &mut talk_last,
                &mut talk_peak,
            );
            step8_more_tx = more;
            step8_wake = wake;
        }

        // 9. Motion: events, boxes for live viewers, tracking (see motion.rs).
        let need_boxes = !private && peers.iter().any(|p| p.wants_live());
        let tick = or_fatal!(fatal, 'main, "motion", motion.tick(now, &mut cam, setup.active(), private, need_boxes));
        if let Some(tr) = tick.transition {
            let wall_now = now_ms();
            let labels = match &tr {
                MotionTransition::Started { .. } => {
                    if let Some((old_at, old_jpeg)) = pending_alert.take() {
                        let old_labels = detector.as_ref().map_or_else(Vec::new, |d| d.confirmed());
                        sig.send(FromMedia::AlertImage { at_ms: old_at, jpeg: old_jpeg, labels: old_labels });
                    }
                    if let Some(c) = capture.as_mut() {
                        c.motion_started(now, wall_now);
                    }
                    if let Some(d) = detector.as_mut() {
                        d.on_motion_started(now, wall_now);
                    }
                    Vec::new()
                }
                MotionTransition::Ended(_) => {
                    let labels = detector.as_mut().map_or_else(Vec::new, |d| d.on_motion_ended());
                    if let Some((at_ms, jpeg)) = pending_alert.take() {
                        sig.send(FromMedia::AlertImage { at_ms, jpeg, labels: labels.clone() });
                    }
                    labels
                }
            };
            let is_start = matches!(tr, MotionTransition::Started { .. });
            let wait_for_alert = capture.is_some() || detector.is_some();
            on_motion(tr, wall_now, labels, &sig, &rec, &mut peers, wait_for_alert);
            if capture.is_none() && is_start {
                if let Some(d) = detector.as_mut() {
                    if d.request_alert_check(now, wall_now) {
                        sig.send(FromMedia::AlertImage { at_ms: wall_now, jpeg: None, labels: d.confirmed() });
                    } else {
                        pending_alert = Some((wall_now, None));
                    }
                }
            }
        }
        // 9b. Object detection (motion-gated, off-loop MXU2 worker thread).
        let motor_busy = motion.detect_suppressed(now);
        let tracking = motion.tracking();
        let det_tick = detector
            .as_mut()
            .map(|d| {
                d.sync_move_epoch(now, motion.move_epoch());
                d.tick(now, &mut cam, motion.is_active(), setup.active() || private, motor_busy, need_boxes, tracking)
            })
            .unwrap_or_default();
        let mut yolo_moved = false;
        if let Some((snapped_at, dets)) = det_tick.track_dets {
            yolo_moved = motion.on_detections(now, &mut cam, snapped_at, &dets, setup.active(), private);
            if yolo_moved {
                if let Some(d) = detector.as_mut() {
                    d.sync_move_epoch(now, motion.move_epoch());
                }
            }
        }
        if !det_tick.newly_confirmed.is_empty() {
            if let Some(at_ms) = det_tick.event_at_ms {
                sig.send(FromMedia::Detected { at_ms, labels: det_tick.confirmed.clone() });
                let already_held = pending_alert.as_ref().is_some_and(|(a, _)| *a == at_ms);
                if !already_held {
                    if let Some(c) = capture.as_mut() {
                        c.motion_now(now, at_ms);
                    } else {
                        sig.send(FromMedia::AlertImage { at_ms, jpeg: None, labels: det_tick.confirmed.clone() });
                    }
                }
            }
        }
        if det_tick.alert_check_done {
            if let Some((at_ms, jpeg)) = pending_alert.take() {
                sig.send(FromMedia::AlertImage { at_ms, jpeg, labels: det_tick.confirmed.clone() });
            }
        }
        let det_boxes_fresh = detector.as_ref().is_some_and(|d| d.has_fresh_boxes(now));
        if yolo_moved {
            if need_boxes {
                let msg = ControlFrame::new(ControlMsg::MotionBoxes { boxes: Vec::new() });
                for p in peers.iter_mut().filter(|p| p.wants_live()) {
                    p.send_control(&msg);
                }
            }
        } else if let Some(boxes) = det_tick.boxes {
            if need_boxes {
                let msg = ControlFrame::new(ControlMsg::MotionBoxes { boxes });
                for p in peers.iter_mut().filter(|p| p.wants_live()) {
                    p.send_control(&msg);
                }
            }
        } else if let Some(boxes) = tick.boxes {
            // Prefer labeled object boxes while fresh; clear boxes always go through.
            if boxes.is_empty() || !det_boxes_fresh {
                let msg = ControlFrame::new(ControlMsg::MotionBoxes { boxes });
                for p in peers.iter_mut().filter(|p| p.wants_live()) {
                    p.send_control(&msg);
                }
            }
        }

        // 10. Thumbnails: take them (never in setup mode or privacy), keep them
        //     with the recording and in RAM for instant camera-list previews,
        //     hand the motion one to alerts; send viewers theirs.
        if let Some(c) = capture.as_mut() {
            let allow_capture = !setup.active() && !private;
            c.tick(now, cam.motion(), allow_capture, allow_capture, &mut taken);
            for t in taken.drain(..) {
                match t {
                    Taken::Periodic(jpeg) => {
                        let ts = now_ms();
                        if let Some(srv) = &thumb_server {
                            srv.note_latest(ts, jpeg.clone());
                        }
                        if let Some(r) = rec_now {
                            r.thumbnail(ts, 0, jpeg);
                        }
                    }
                    Taken::Motion { at_ms, jpeg } => {
                        if let Some(j) = jpeg.as_ref() {
                            let ts = now_ms();
                            if let Some(srv) = &thumb_server {
                                srv.note_latest(ts, j.clone());
                            }
                            if let Some(r) = rec_now {
                                r.thumbnail(ts, wb_media::thumbs::MOTION, j.clone());
                            }
                        }
                        if detector.as_mut().map_or(true, |d| d.request_alert_check(now, at_ms)) {
                            let labels = detector.as_ref().map_or_else(Vec::new, |d| d.confirmed());
                            sig.send(FromMedia::AlertImage { at_ms, jpeg, labels });
                        } else {
                            if let Some((old_at, old_jpeg)) = pending_alert.replace((at_ms, jpeg)) {
                                sig.send(FromMedia::AlertImage { at_ms: old_at, jpeg: old_jpeg, labels: Vec::new() });
                            }
                        }
                    }
                }
            }
        }
        if let Some(srv) = &thumb_server {
            for _ in 0..8 {
                let Some(r) = held_thumb.take().or_else(|| srv.rx.try_recv().ok()) else { break };
                // A viewer that left gets nothing (and holds nothing up).
                let Some(p) = peers.iter_mut().find(|p| p.session == r.session && p.device == r.device) else { continue };
                if !p.send_thumb(&r.data) {
                    held_thumb = Some(r);
                    break;
                }
            }
        }

        // 11. Housekeeping: STUN refresh (DNS resolved off-loop so a DNS outage
        //     cannot block video or trigger the stall watchdog), auto day/night, stats.
        if now >= next_stun {
            next_stun = now + Duration::from_secs(if stun.mapped.is_some() { 60 } else { 10 });
            if let Some(a) = stun_addr {
                let _ = udp.send_to(&stun.request(), a);
            } else if !stun_resolving {
                stun_resolving = true;
                let server = opts.stun_server.clone();
                let tx = late_tx.clone();
                let _ = std::thread::Builder::new().name("stun-dns".into()).spawn(move || {
                    wb_os::lower_thread_priority();
                    let addr = server.to_socket_addrs().ok().and_then(|mut a| a.find(|a| a.is_ipv4()));
                    let _ = tx.send(Late::StunAddr(addr));
                });
            }
        }
        // Setup and privacy mode hold day mode; auto switching resumes after.
        if night_mode == NightMode::Auto && now >= next_light && !setup.active() && !private {
            next_light = now + Duration::from_millis(360);
            if let Some(n) = cam.night() {
                match n.light_level() {
                    Ok(level) => {
                        if !light_logged {
                            light_logged = true;
                            log::info!(
                                "night: initial light (ev {}, rg {}, bg {}, luma {}, gain {})",
                                level.ev,
                                level.rgain,
                                level.bgain,
                                level.luma,
                                level.gain,
                            );
                        }
                        if let Some(mode) = auto.update(now - started, level) {
                            log::info!(
                                "night: auto → {mode:?} ({}, ev {}, rg {}, bg {}, luma {}, gain {})",
                                auto.state_name(),
                                level.ev,
                                level.rgain,
                                level.bgain,
                                level.luma,
                                level.gain,
                            );
                            let _ = n.set_mode(mode);
                        }
                    }
                    Err(e) if !light_logged => {
                        light_logged = true;
                        log::warn!("night: light_level failed: {e}");
                    }
                    Err(_) => {}
                }
            }
        }
        stats.maybe_report(now, &peers, rec.as_ref());
        if let Some(t) = talk_since.filter(|_| now.duration_since(talk_last) > Duration::from_secs(1)) {
            log::info!("talk: audio stopped after {:.1} s (peak {talk_peak}/32767)", talk_last.duration_since(t).as_secs_f32());
            talk_since = None;
            talk_peak = 0;
        }

        // A code was read but no phone has claimed the camera: give up after
        // a while (wrong Wi-Fi password, the phone gave up), so an unowned
        // camera is back in setup mode instead of silent for good. Counted
        // from this start too: the pending code survives restarts.
        if now >= next_claim_check {
            next_claim_check = now + Duration::from_secs(5);
            let mut t = trust.lock().unwrap_or_else(|p| p.into_inner());
            if t.setup_pending() && !t.has_owner() {
                let since = *claim_wait.get_or_insert(now);
                if now.duration_since(since) > CLAIM_WAIT {
                    log::warn!("setup: no phone claimed the camera in {} min; listening for a new code", CLAIM_WAIT.as_secs() / 60);
                    t.cancel_setup();
                    claim_wait = None;
                }
            } else {
                claim_wait = None;
            }
        }

        // Setup mode: read a phone's setup code through the lens.
        let event = setup.tick(now, &mut cam, || {
            let t = trust.lock().unwrap_or_else(|p| p.into_inner());
            !t.has_owner() && !t.setup_pending()
        });
        match event {
            Some(crate::setup::Event::Entered) => {
                log::info!("setup: waiting for a setup code (show it to the camera)");
                // The lens must see the code: someone pressed the camera's button.
                if prefs.prefs.privacy {
                    if let Err(e) = crate::privacy::set(&mut cam, &mut prefs, false, None) {
                        log::warn!("privacy: saving the setting: {e}");
                    }
                    privacy_changed(false, &mut cam, night_mode, &mut auto, &mut motion, &mut peers);
                }
                // Day mode: the IR lights glare off a phone screen's glass.
                if let Some(n) = cam.night() {
                    let _ = n.set_mode(DayNight::Day);
                }
                crate::setup::face_forward(&mut cam);
                voice.play(&[Sound::Tone(Tone::Ready), Sound::Say(Phrase::SetupReady)]);
                next_reminder = now + SETUP_REMINDER;
                code_taken = false;
            }
            Some(crate::setup::Event::Left) => {
                log::info!("setup: left setup mode");
                if !std::mem::take(&mut code_taken) {
                    voice.say(Phrase::SetupEnded);
                }
                // Back to the configured mode; auto re-decides within a second.
                if let Some(n) = cam.night() {
                    let _ = n.set_mode(if night_mode == NightMode::Night { DayNight::Night } else { DayNight::Day });
                }
                auto = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
            }
            Some(crate::setup::Event::Code(_)) if !setup.active() => {
                // Decoded from a frame queued just before setup mode ended.
                log::info!("setup: ignoring a code read after setup mode ended");
            }
            Some(crate::setup::Event::Code(code)) if code.wifi.is_none() && !crate::setup::has_wifi() => {
                // "Camera is already on Wi-Fi" in the app, shown to a camera
                // that has none: it could never reach the phone. Say so, and
                // keep looking for a code that brings a network.
                log::warn!("setup: this code has no Wi-Fi and the camera has no network; make one with the Wi-Fi details");
                voice.play(&[Sound::Tone(Tone::Error), Sound::Say(Phrase::CodeNeedsWifi)]);
            }
            Some(crate::setup::Event::Code(code)) => {
                // Read it: the phone claims the camera over the hub (signaling
                // sends hellos at the code's rendezvous until it does).
                log::info!("setup: code read ({})", if code.wifi.is_some() { "with Wi-Fi" } else { "keeping the current network" });
                let started = trust.lock().unwrap_or_else(|p| p.into_inner()).start_setup(code.secret.clone());
                match started {
                    Ok(()) => {
                        sig.wake();
                        voice.play(&[Sound::Tone(Tone::Success), Sound::Say(Phrase::CodeRead)]);
                        code_taken = true;
                        setup.done(&mut cam);
                        if let Some(w) = code.wifi {
                            crate::setup::apply_wifi(w.ssid, w.password, voice.clone());
                        }
                    }
                    Err(e) => {
                        log::warn!("setup: {e}");
                        voice.play(&[Sound::Tone(Tone::Error), Sound::Say(Phrase::CodeNotWhitebox)]);
                    }
                }
            }
            Some(crate::setup::Event::Rejected(why)) => {
                if setup.active() {
                    log::warn!("setup: unusable code: {why:?}");
                    let p = match why {
                        crate::setup::Reject::BadWifi => Phrase::CodeBadWifi,
                        crate::setup::Reject::NotWhitebox(_) => Phrase::CodeNotWhitebox,
                    };
                    voice.play(&[Sound::Tone(Tone::Error), Sound::Say(p)]);
                }
            }
            None => {}
        }
        // Speech and tones from voice.rs; the button's cut off what's playing.
        while let Ok(pcm) = voice_pcm.try_recv() {
            if pcm.interrupt {
                tones.clear();
            }
            tones.push(&pcm.samples);
            next_tick = now + Duration::from_secs(3);
        }
        // Still looking after a while: say how to show the code.
        if setup.active() && now >= next_reminder {
            next_reminder = now + SETUP_REMINDER;
            voice.say(Phrase::SetupReminder);
        }
        // While looking for a code, a short tick every 3 s says so.
        if setup.active() && now >= next_tick && !tones.pending() {
            tones.play(Tone::Tick);
            next_tick = now + Duration::from_secs(3);
        }
        tones.feed(now, &mut cam);

        // Tell every viewer when who-is-watching changes (join, leave, playback
        // start/end). A viewer whose control channel opens later gets the counts
        // from its first get_state.
        let viewers = ViewerCounts::of(&peers);
        if viewers != sent_viewers {
            sent_viewers = viewers;
            let msg = ControlFrame::new(ControlMsg::Viewers { live: viewers.live, playback: viewers.playback });
            for p in peers.iter_mut() {
                p.send_control(&msg);
            }
        }

        // 12. Stall watchdog: the encoder has been seen to go silent with no kernel
        //     error, and libimp teardown then hangs. Keep the recording, skip the
        //     vendor teardown and exit for the supervisor to restart us. Exiting from
        //     here (not returning) keeps the instance lock until the kernel has closed
        //     the hardware fds, so the next instance cannot start too early.
        if now >= next_stall_check {
            next_stall_check = now + Duration::from_secs(1);
            if let Some(dirty_at) = pose_dirty_at {
                if prefs.prefs.privacy {
                    pose_dirty_at = None;
                } else if now.saturating_duration_since(dirty_at) >= Duration::from_secs(2) {
                    if let Some(pos) = cam.ptz().and_then(|p| p.position().ok()) {
                        if !pos.moving {
                            pose_dirty_at = None;
                            let pose = crate::prefs::Pose { pan: pos.pan, tilt: pos.tilt };
                            if prefs.prefs.pose != Some(pose) {
                                prefs.prefs.pose = Some(pose);
                                prefs.save_background();
                                log::info!("ptz: saved position pan {} tilt {}", pose.pan, pose.tilt);
                            }
                        }
                    }
                }
            }
            fake_stall = std::path::Path::new(FAKE_STALL_FILE).exists();
            heartbeat += 1;
            let _ = std::fs::write(HEARTBEAT_FILE, heartbeat.to_string());
            if let Some(limit) = opts.stall_after {
                if cam.video().is_some() && now.duration_since(last_video) >= limit {
                    log::error!(
                        "media: no video frame for {:?} (night {:?}, {} viewers, {} in playback, slowest recent pass {:?}); exiting for a restart",
                        now.duration_since(last_video),
                        cam.night().and_then(|n| n.mode()),
                        peers.len(),
                        peers.iter().filter(|p| p.playback.is_some()).count(),
                        stats.max_pass,
                    );
                    drop(peers);
                    drop(rec); // closes the open segment cleanly
                    std::process::exit(EXIT_STALLED);
                }
            }
        }
    }
    if let Some((what, e)) = fatal {
        // Same exit as a stall: keep the recording, skip the vendor teardown.
        log::error!("media: {what}: {e}; exiting for a restart");
        drop(peers);
        drop(rec);
        std::process::exit(EXIT_LOOP_ERROR);
    }
    if !prefs.prefs.privacy && (pose_dirty_at.is_some() || (prefs.prefs.pose.is_none() && !prefs.prefs.tracking)) {
        if let Some(pos) = cam.ptz().and_then(|p| p.position().ok()) {
            if pose_dirty_at.is_some() || pos.tilt > 0 {
                let pose = crate::prefs::Pose { pan: pos.pan, tilt: pos.tilt };
                if prefs.prefs.pose != Some(pose) {
                    prefs.prefs.pose = Some(pose);
                    if let Err(e) = prefs.save() {
                        log::warn!("ptz: saving position before stop: {e}");
                    } else {
                        log::info!("ptz: saved position pan {} tilt {} before stop", pose.pan, pose.tilt);
                    }
                }
            }
        }
    }
    log::info!("media: stopping; tearing down {} viewers, recorder and camera", peers.len());
    drop(peers);
    drop(rec); // closes the open segment cleanly
    let t = Instant::now();
    drop(cam);
    log::info!("media: camera closed in {:?}", t.elapsed());
    Ok(())
}

/// Drain every viewer's outbound packets (bounded per pass) and dispatch
/// incoming control/talkback/keyframe events. If control handlers queue replies
/// (or a control channel opens and pushes initial state), run one immediate
/// flush pass so replies go out to UDP right away.
#[allow(clippy::too_many_arguments)]
fn drain_peers(
    now: Instant,
    peers: &mut Vec<Peer>,
    events: &mut Vec<PeerEvent>,
    udp: &UdpSocket,
    stats: &mut Stats,
    cam: &mut T31Camera,
    sig: &Signaling,
    trust: &SharedTrust,
    rec: Option<&Recorder>,
    cloud: Option<&CloudSync>,
    opts: &Options,
    thumbs: Option<&ThumbServer>,
    late_tx: &std::sync::mpsc::Sender<Late>,
    host_ip: IpAddr,
    ota_status: Option<&OtaStatus>,
    detection_enabled: bool,
    night_mode: &mut NightMode,
    auto: &mut AutoDayNight,
    motion: &mut MotionCtl,
    prefs: &mut PrefsFile,
    pose_dirty_at: &mut Option<Instant>,
    talk: &mut Option<opus::Decoder>,
    pcm_buf: &mut [i16],
    talk_since: &mut Option<Instant>,
    talk_last: &mut Instant,
    talk_peak: &mut i32,
) -> (Option<Instant>, bool) {
    let mut next_wake: Option<Instant> = None;
    let mut more_tx = false;
    for pass in 0..2 {
        let mut replied = false;
        let mut gone = Vec::new();
        let mut revoked: Vec<String> = Vec::new();
        let mut want_idr = false;
        let mut wake_sig = false;
        for i in 0..peers.len() {
            events.clear();
            let (t, more) = peers[i].poll(udp, &mut stats.tx_bytes, &mut stats.tx_errors, events);
            if let Some(t) = t {
                next_wake = Some(next_wake.map_or(t, |w| w.min(t)));
            }
            more_tx |= more;
            for ev in events.drain(..) {
                match ev {
                    PeerEvent::KeyframeRequest => {
                        want_idr = true;
                        stats.plis += 1;
                    }
                    PeerEvent::ControlOpen => {
                        let ctx = Ctx {
                            rec_dir: opts.rec_dir.as_deref(),
                            rec_keyring: opts.rec_keyring.as_ref(),
                            rec_max_bytes: opts.rec_max_bytes,
                            rec,
                            cloud,
                            viewers: ViewerCounts::of(peers),
                            recording: rec.is_some(),
                            thumbs,
                            late: late_tx,
                            host_ip,
                            ota: opts.ota.as_ref(),
                            ota_status,
                            active_streams: peers.iter().filter(|p| p.is_streaming()).count(),
                            max_viewers: opts.max_viewers,
                            detection: detection_enabled,
                        };
                        let state = build_state(cam, *night_mode, motion, prefs, &ctx, trust);
                        peers[i].send_control(&ControlFrame::new(ControlMsg::State { state }));
                        replied = true;
                    }
                    PeerEvent::Control(data) => {
                        let ctx = Ctx {
                            rec_dir: opts.rec_dir.as_deref(),
                            rec_keyring: opts.rec_keyring.as_ref(),
                            rec_max_bytes: opts.rec_max_bytes,
                            rec,
                            cloud,
                            viewers: ViewerCounts::of(peers),
                            recording: rec.is_some(),
                            thumbs,
                            late: late_tx,
                            host_ip,
                            ota: opts.ota.as_ref(),
                            ota_status,
                            active_streams: peers.iter().filter(|p| p.is_streaming()).count(),
                            max_viewers: opts.max_viewers,
                            detection: detection_enabled,
                        };
                        let was_playing = peers[i].playback.is_some();
                        let was_watching = peers[i].watching;
                        let was_private = prefs.prefs.privacy;
                        let was_named = prefs.prefs.name.clone();
                        let was_storage = prefs.prefs.storage.clone();
                        let mut actions = Vec::new();
                        let replies = control(
                            cam,
                            &mut peers[i],
                            night_mode,
                            auto,
                            motion,
                            prefs,
                            &ctx,
                            trust,
                            &mut actions,
                            &mut wake_sig,
                            pose_dirty_at,
                            &data,
                        );
                        for r in replies {
                            peers[i].send_control(&r);
                            replied = true;
                        }
                        if prefs.prefs.privacy != was_private {
                            privacy_changed(prefs.prefs.privacy, cam, *night_mode, auto, motion, peers);
                            // Live viewers and the next segment start on a keyframe.
                            want_idr |= !prefs.prefs.privacy;
                        }
                        if prefs.prefs.name != was_named {
                            if let Some(name) = prefs.prefs.name.clone() {
                                let msg = ControlFrame::new(ControlMsg::Name { name });
                                for p in peers.iter_mut() {
                                    p.send_control(&msg);
                                }
                            }
                        }
                        if prefs.prefs.storage != was_storage {
                            let sc = prefs.prefs.storage.clone();
                            if let Some(r) = rec {
                                r.set_policy(local_retention_policy(&sc));
                                r.set_cloud_active(sc.cloud_enabled && sc.cloud_mode != CloudMode::Off);
                            }
                            if let Some(c) = cloud {
                                c.update_config(sc.clone());
                            }
                            let msg = ControlFrame::new(ControlMsg::StorageConfig { config: sc });
                            for p in peers.iter_mut() {
                                p.send_control(&msg);
                            }
                        }
                        let mut any_revoked = false;
                        let mut any_published = false;
                        for a in &actions {
                            match a {
                                Action::Revoked(id) => {
                                    revoked.push(id.clone());
                                    any_revoked = true;
                                }
                                Action::Publish(_) => any_published = true,
                                _ => {}
                            }
                        }
                        if (any_revoked || any_published) && cloud.is_some() {
                            if let Some(c) = cloud {
                                c.on_devices_changed(any_revoked);
                            }
                        }
                        actions.retain(|a| !matches!(a, Action::Revoked(_) | Action::JoinRequested(_)));
                        if !actions.is_empty() {
                            sig.send(FromMedia::Actions(actions));
                        }
                        // A viewer starting live (from standby or back from playback) needs a
                        // keyframe right away. Only then: forcing one on every control message
                        // (state polls, PTZ clicks) multiplied the bitrate and caused loss under load.
                        want_idr |= (!was_watching && peers[i].watching) || (was_playing && peers[i].playback.is_none());
                    }
                    PeerEvent::TalkAudio(packet) => {
                        if talk_since.is_none() {
                            log::info!("talk: audio from {} started", peers[i].session);
                            *talk_since = Some(now);
                        }
                        *talk_last = now;
                        if let (Some(dec), Some(spk)) = (talk.as_mut(), cam.speaker()) {
                            if let Ok(n) = dec.decode(Some(&packet), pcm_buf) {
                                for &s in &pcm_buf[..n] {
                                    *talk_peak = (*talk_peak).max((s as i32).abs());
                                }
                                // Never block the loop on the speaker; drop if it's full.
                                let _ = spk.write(&pcm_buf[..n], false);
                            }
                        }
                    }
                    PeerEvent::Gone => gone.push(i),
                }
            }
        }
        if wake_sig {
            sig.wake();
        }
        // A viewer can report Gone more than once in one poll (ICE Disconnected,
        // then Closed or an rtc error): removing its index twice panicked.
        // Indices were pushed in ascending order, so duplicates are adjacent.
        gone.dedup();
        for i in gone.into_iter().rev() {
            let p = peers.remove(i);
            log::info!("media: viewer {} left ({} remaining)", p.session, peers.len());
        }
        drop_revoked(peers, &revoked);
        if let Some(c) = cloud {
            c.set_live_busy(peers.iter().any(|p| p.connected && p.is_streaming()));
        }
        if want_idr {
            if let Some(v) = cam.video() {
                let _ = v.request_keyframe();
            }
        }
        if !replied {
            break;
        }
        if pass == 1 {
            more_tx = true;
        }
    }
    (next_wake, more_tx)
}

/// Wall time of a motion transition, from the loop's monotonic offset.
/// `picture`: a picture for the alert will follow (FromMedia::AlertImage).
fn on_motion(
    tr: MotionTransition,
    wall_now: u64,
    labels: Vec<DetectClass>,
    sig: &Signaling,
    rec: &Option<Recorder>,
    peers: &mut [Peer],
    picture: bool,
) {
    match tr {
        MotionTransition::Started { .. } => {
            log::info!("motion: started");
            sig.send(FromMedia::Event(CameraEvent::MotionStarted { at_ms: wall_now }));
            if !picture {
                sig.send(FromMedia::AlertImage { at_ms: wall_now, jpeg: None, labels: Vec::new() });
            }
            for p in peers.iter_mut() {
                p.send_control(&ControlFrame::new(ControlMsg::Motion { active: true }));
            }
        }
        MotionTransition::Ended(ev) => {
            let len_ms = ev.end.saturating_sub(ev.start).as_millis() as u64;
            let (start_ms, end_ms) = (wall_now.saturating_sub(len_ms), wall_now);
            if labels.is_empty() {
                log::info!("motion: ended after {len_ms} ms (peak {}‰)", ev.peak_permille);
            } else {
                log::info!("motion: ended after {len_ms} ms (peak {}‰, detected {:?})", ev.peak_permille, labels);
            }
            if let Some(r) = rec {
                r.bookmark(MotionBookmark {
                    start: start_ms,
                    end: end_ms,
                    peak: ev.peak_permille,
                    labels: labels.iter().map(|c| c.as_str().to_string()).collect(),
                });
            }
            sig.send(FromMedia::Event(CameraEvent::MotionEnded {
                start_ms,
                end_ms,
                peak_permille: ev.peak_permille,
                labels,
            }));
            for p in peers.iter_mut() {
                p.send_control(&ControlFrame::new(ControlMsg::Motion { active: false }));
            }
            // (The motion tick clears the boxes itself once the event is over.)
        }
    }
}

/// After privacy mode turned on or off: night lights, the tracker (the motor
/// just moved), and every viewer told.
fn privacy_changed(on: bool, cam: &mut T31Camera, night_mode: NightMode, auto: &mut AutoDayNight, motion: &mut MotionCtl, peers: &mut [Peer]) {
    if let Some(n) = cam.night() {
        let _ = n.set_mode(if night_mode == NightMode::Night && !on { DayNight::Night } else { DayNight::Day });
    }
    *auto = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
    motion.manual(Instant::now());
    let msg = ControlFrame::new(ControlMsg::Privacy { on });
    for p in peers.iter_mut() {
        p.send_control(&msg);
    }
}

/// End every session of a removed device.
fn drop_revoked(peers: &mut Vec<Peer>, revoked: &[String]) {
    if revoked.is_empty() {
        return;
    }
    peers.retain(|p| {
        let keep = !revoked.contains(&p.device);
        if !keep {
            log::info!("media: ending {} of removed device {}", p.session, p.device);
        }
        keep
    });
}

struct Ctx<'a> {
    rec_dir: Option<&'a std::path::Path>,
    rec_keyring: Option<&'a Arc<Mutex<RecordingKeyring>>>,
    rec_max_bytes: u64,
    rec: Option<&'a Recorder>,
    cloud: Option<&'a CloudSync>,
    viewers: ViewerCounts,
    recording: bool,
    /// Serves thumbnails, when recordings have them.
    thumbs: Option<&'a ThumbServer>,
    /// For results that arrive after the handler returns.
    late: &'a std::sync::mpsc::Sender<Late>,
    /// Cached local IP address of the camera.
    host_ip: IpAddr,
    /// GitHub Releases OTA configuration.
    ota: Option<&'a OtaConfig>,
    /// Last reported OTA status, if any.
    ota_status: Option<&'a OtaStatus>,
    /// Number of peers currently streaming live or recorded media.
    active_streams: usize,
    /// Configured cap on simultaneous streaming viewers.
    max_viewers: usize,
    /// On-camera object detection is active.
    detection: bool,
}

/// Sent back to the media loop by work a control message started elsewhere.
enum Late {
    /// Developer mode took effect: save it.
    DevMode(bool),
    /// A reply for the viewer with this session (if it is still connected).
    Reply { session: String, frame: Box<ControlFrame> },
    /// OTA status changed: store and broadcast to every connected viewer.
    Ota(OtaStatus),
    /// Background DNS resolution of the STUN server completed.
    StunAddr(Option<SocketAddr>),
}

/// Connected viewer streams, by what they are watching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ViewerCounts {
    live: u8,
    playback: u8,
}

impl ViewerCounts {
    fn of(peers: &[Peer]) -> Self {
        let mut c = Self::default();
        for p in peers.iter().filter(|p| p.connected) {
            if p.playback.is_some() {
                c.playback = c.playback.saturating_add(1);
            } else if p.watching {
                c.live = c.live.saturating_add(1);
            }
        }
        c
    }
}

fn build_state(
    cam: &mut T31Camera,
    night_mode: NightMode,
    motion: &MotionCtl,
    prefs: &PrefsFile,
    ctx: &Ctx,
    trust: &SharedTrust,
) -> CameraState {
    let ptz = cam.ptz().and_then(|p| p.position().ok()).map(|p| PtzState {
        pan: p.pan,
        tilt: p.tilt,
        pan_max: p.pan_max,
        tilt_max: p.tilt_max,
    });
    let night = match night_mode {
        NightMode::Auto => Some(NightMode::Auto),
        _ => cam.night().and_then(|n| n.mode()).map(|m| if m == DayNight::Night { NightMode::Night } else { NightMode::Day }),
    };
    CameraState {
        version: format!("whiteboxd {}", env!("CARGO_PKG_VERSION")),
        night,
        ptz,
        recording: ctx.recording,
        talkback: cam.speaker().is_some(),
        viewers: ctx.viewers.live.saturating_add(ctx.viewers.playback),
        playback_viewers: ctx.viewers.playback,
        tracking: (cam.ptz().is_some() && cam.motion().is_some()).then(|| motion.tracking()),
        thumbnails: ctx.thumbs.is_some(),
        privacy: prefs.prefs.privacy,
        dev_mode: prefs.prefs.dev_mode,
        ssh_address: prefs.prefs.dev_mode.then(|| ctx.host_ip.to_string()),
        name: Some(trust.lock().unwrap_or_else(|p| p.into_inner()).name().to_string()),
        firmware: Some(crate::ota::installed_version()),
        ota_repo: ctx.ota.filter(|_| crate::ota::is_supported()).map(|c| c.repo.clone()),
        ota: ctx.ota_status.cloned(),
        standby: true,
        detection: ctx.detection,
        storage: Some(prefs.prefs.storage.clone()),
        storage_stats: ctx.cloud.map(|c| c.combined_stats(ctx.rec, ctx.rec_dir, ctx.rec_max_bytes)),
    }
}

/// Handle one control frame from a device; returns the frames to send back.
/// Device-management commands add registry actions to `actions`.
#[allow(clippy::too_many_arguments)]
fn control(
    cam: &mut T31Camera,
    peer: &mut Peer,
    night_mode: &mut NightMode,
    auto: &mut AutoDayNight,
    motion: &mut MotionCtl,
    prefs: &mut PrefsFile,
    ctx: &Ctx,
    trust: &SharedTrust,
    actions: &mut Vec<Action>,
    wake_sig: &mut bool,
    pose_dirty_at: &mut Option<Instant>,
    data: &[u8],
) -> Vec<ControlFrame> {
    let frame = match ControlFrame::decode(data) {
        Ok(f) if f.v == wb_proto::VERSION => f,
        Ok(f) => return vec![ControlFrame::err(f.id, ErrorCode::UnsupportedVersion, format!("camera speaks v{}", wb_proto::VERSION))],
        Err(e) => return vec![ControlFrame::err(None, ErrorCode::BadRequest, e.to_string())],
    };
    let id = frame.id;
    let ok = || vec![ControlFrame::ok(id)];
    let fail = |code, msg: String| vec![ControlFrame::err(id, code, msg)];
    let private = || fail(ErrorCode::Unavailable, "privacy mode is on".into());
    match frame.msg {
        ControlMsg::Ptz { .. } | ControlMsg::PtzStop if prefs.prefs.privacy => private(),
        ControlMsg::Ptz { pan, tilt } => match cam.ptz() {
            Some(p) => {
                let now = Instant::now();
                motion.manual(now);
                *pose_dirty_at = Some(now);
                p.move_by(pan, tilt).map_or_else(|e| fail(ErrorCode::Internal, e.to_string()), |_| ok())
            }
            None => fail(ErrorCode::Unavailable, "no PTZ".into()),
        },
        ControlMsg::PtzStop => match cam.ptz() {
            Some(p) => {
                let now = Instant::now();
                motion.manual(now);
                *pose_dirty_at = Some(now);
                p.stop().map_or_else(|e| fail(ErrorCode::Internal, e.to_string()), |_| ok())
            }
            None => fail(ErrorCode::Unavailable, "no PTZ".into()),
        },
        ControlMsg::SetTracking { on } => {
            if cam.ptz().is_none() || cam.motion().is_none() {
                return fail(ErrorCode::Unavailable, "this camera can't track motion (no PTZ or motion detection)".into());
            }
            motion.set_tracking(on);
            prefs.prefs.tracking = on;
            prefs.save().map_or_else(|e| fail(ErrorCode::Internal, format!("saving the setting: {e}")), |_| ok())
        }
        ControlMsg::SetPrivacy { on } => {
            *pose_dirty_at = None;
            let home_pose = on
                .then(|| motion.tracking_home().map(|(pan, tilt)| crate::prefs::Pose { pan, tilt }))
                .flatten();
            crate::privacy::set(cam, prefs, on, home_pose).map_or_else(
                |e| fail(ErrorCode::Internal, format!("privacy mode is {}, but saving the setting failed: {e}", if on { "on" } else { "off" })),
                |_| ok(),
            )
        }
        ControlMsg::Night { mode } => {
            let Some(n) = cam.night() else { return fail(ErrorCode::Unavailable, "no night vision".into()) };
            *night_mode = mode;
            let apply = match mode {
                // Restart the policy from Day, as at startup: it only ever leaves the mode it
                // believes it is in, so resuming while a manual Night is applied would stick.
                // If it is dark, the policy goes back to night after its hold time.
                NightMode::Auto => {
                    *auto = AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day);
                    DayNight::Day
                }
                NightMode::Day => DayNight::Day,
                NightMode::Night => DayNight::Night,
            };
            // Privacy mode keeps the lights off; the new mode applies when it ends.
            if prefs.prefs.privacy {
                return ok();
            }
            n.set_mode(apply).map_or_else(|e| fail(ErrorCode::Internal, e.to_string()), |_| ok())
        }
        ControlMsg::GetState => {
            let state = build_state(cam, *night_mode, motion, prefs, ctx, trust);
            vec![ControlFrame::reply_to(id, ControlMsg::State { state })]
        }
        ControlMsg::ListRecordings { from_ms, to_ms } => {
            let Some(dir) = ctx.rec_dir else { return fail(ErrorCode::Unavailable, "recording is off".into()) };
            let (lo, hi) = (from_ms.unwrap_or(0), to_ms.unwrap_or(u64::MAX));
            // Include both SD card and active RAM spool, plus in-progress `.wbrec.part`
            // segments so the timeline extends right up to this second.
            let mut dirs = vec![dir.to_path_buf()];
            if let Some(sp) = ctx.cloud.and_then(|c| c.spool_dir()) {
                if sp != dir {
                    dirs.push(sp.to_path_buf());
                }
            }
            let late = ctx.late.clone();
            let session = peer.session.clone();
            let _ = std::thread::Builder::new().name("list-rec".into()).spawn(move || {
                wb_os::lower_thread_priority();
                let now = now_ms();
                let mut segs = Vec::new();
                let mut events = Vec::new();
                for d in &dirs {
                    segs.extend(wb_media::list_segments_live(d, now));
                    events.extend(wb_media::list_events(d));
                }
                segs.sort_by_key(|s| s.start_ms);
                events.sort_by_key(|e| e.start);
                let spans = merge_spans(segs.iter().filter(|s| s.end_ms >= lo && s.start_ms <= hi).map(|s| (s.start_ms, s.end_ms)));
                let motion = events
                    .into_iter()
                    .filter(|e| e.end >= lo && e.start <= hi)
                    .map(|e| MotionSpan {
                        start_ms: e.start,
                        end_ms: e.end,
                        peak_permille: e.peak,
                        labels: e
                            .labels
                            .iter()
                            .filter_map(|s| DetectClass::parse_known(s))
                            .collect(),
                    })
                    .collect();
                let frame = ControlFrame::reply_to(id, ControlMsg::Recordings { spans, motion, now_ms: now });
                let _ = late.send(Late::Reply { session, frame: Box::new(frame) });
            });
            vec![]
        }
        ControlMsg::Play { start_ms, speed } => {
            let Some(dir) = ctx.rec_dir else { return fail(ErrorCode::Unavailable, "recording is off".into()) };
            if peer.rec_video.is_none() {
                return fail(ErrorCode::BadRequest, "offer has no recorded track pair".into());
            }
            if !peer.is_streaming() && ctx.active_streams >= ctx.max_viewers {
                return fail(
                    ErrorCode::Busy,
                    format!(
                        "The camera is already streaming to {} viewers, its limit. It will connect when someone leaves.",
                        ctx.max_viewers
                    ),
                );
            }
            let mut dirs = vec![dir.to_path_buf()];
            if let Some(sp) = ctx.cloud.and_then(|c| c.spool_dir()) {
                if sp != dir {
                    dirs.push(sp.to_path_buf());
                }
            }
            // Opening and seeking read SD/RAM spool (including live `.wbrec.part`):
            // done on the feed's thread.
            match Feed::start(dirs, ctx.rec_keyring.cloned(), start_ms, speed, id) {
                Ok(feed) => {
                    log::info!("peer {}: playback from {start_ms} at {speed}x", peer.session);
                    peer.playback = Some(feed); // replaces (ends) any previous playback
                    vec![]
                }
                Err(e) => fail(ErrorCode::Internal, e.to_string()),
            }
        }
        ControlMsg::Pause | ControlMsg::Resume | ControlMsg::SetSpeed { .. } => {
            let Some(feed) = peer.playback.as_ref() else { return fail(ErrorCode::BadRequest, "not playing".into()) };
            feed.command(match frame.msg {
                ControlMsg::Pause => Cmd::Pause,
                ControlMsg::Resume => Cmd::Resume,
                ControlMsg::SetSpeed { speed } => Cmd::Speed(speed),
                _ => unreachable!(),
            });
            ok()
        }
        ControlMsg::Live => {
            if !peer.is_streaming() && ctx.active_streams >= ctx.max_viewers {
                log::info!("media: at the {}-viewer limit, refusing live for {}", ctx.max_viewers, peer.session);
                return fail(
                    ErrorCode::Busy,
                    format!(
                        "The camera is already streaming to {} viewers, its limit. It will connect when someone leaves.",
                        ctx.max_viewers
                    ),
                );
            }
            peer.playback = None;
            peer.watching = true;
            ok()
        }
        ControlMsg::Standby => {
            peer.playback = None;
            peer.watching = false;
            ok()
        }
        ControlMsg::Thumbs { req, times_ms, tolerance_ms } => {
            let Some(srv) = ctx.thumbs else { return fail(ErrorCode::Unavailable, "recordings have no thumbnails".into()) };
            if peer.thumbs.is_none() {
                return fail(ErrorCode::BadRequest, "no thumbs data channel".into());
            }
            if times_ms.len() > wb_proto::MAX_THUMBS {
                return fail(ErrorCode::BadRequest, format!("at most {} times", wb_proto::MAX_THUMBS));
            }
            srv.request(ThumbRequest { device: peer.device.clone(), session: peer.session.clone(), req, times_ms, tolerance_ms });
            ok()
        }
        ControlMsg::ListDevices => {
            let mut t = trust.lock().unwrap_or_else(|p| p.into_inner());
            vec![ControlFrame::reply_to(id, t.list(&peer.device, now_ms()))]
        }
        ControlMsg::CreateInvite => {
            let mut t = trust.lock().unwrap_or_else(|p| p.into_inner());
            match t.create_invite(&peer.device, now_ms()) {
                Ok((secret, expires_ms)) => {
                    *wake_sig = true;
                    vec![ControlFrame::reply_to(id, ControlMsg::Invite { secret, expires_ms })]
                }
                Err(e) => fail(ErrorCode::Unauthorized, e.to_string()),
            }
        }
        ControlMsg::ApproveJoin { request_id, owner } => {
            let r = trust.lock().unwrap_or_else(|p| p.into_inner()).approve(&peer.device, &request_id, owner, now_ms());
            registry_result(id, r, actions)
        }
        ControlMsg::DenyJoin { request_id } => {
            let r = trust.lock().unwrap_or_else(|p| p.into_inner()).deny(&peer.device, &request_id, now_ms());
            registry_result(id, r, actions)
        }
        ControlMsg::RevokeDevice { device_id } => {
            let r = trust.lock().unwrap_or_else(|p| p.into_inner()).revoke(&peer.device, &device_id);
            registry_result(id, r, actions)
        }
        ControlMsg::SetName { name } => {
            let mut t = trust.lock().unwrap_or_else(|p| p.into_inner());
            if t.role(&peer.device) != Some(wb_proto::DeviceRole::Owner) {
                return fail(ErrorCode::Unauthorized, "only an owner device can do that".into());
            }
            let name = match wb_proto::check_camera_name(&name) {
                Ok(n) => n,
                Err(e) => return fail(ErrorCode::BadRequest, e),
            };
            log::info!("camera renamed to {name:?} by {}", peer.device);
            t.set_name(name.clone());
            drop(t);
            prefs.prefs.name = Some(name);
            // Every viewer is told after this returns (the name changed).
            prefs.save().map_or_else(|e| fail(ErrorCode::Internal, format!("renamed, but saving the name failed: {e}")), |_| ok())
        }
        ControlMsg::SetDevMode { on, password } => {
            let owner = trust.lock().unwrap_or_else(|p| p.into_inner()).role(&peer.device) == Some(wb_proto::DeviceRole::Owner);
            if !owner {
                return fail(ErrorCode::Unauthorized, "only an owner device can do that".into());
            }
            if on {
                match password.as_deref().map(crate::devmode::check_password) {
                    None => return fail(ErrorCode::BadRequest, "developer mode needs a password".into()),
                    Some(Err(e)) => return fail(ErrorCode::BadRequest, e),
                    Some(Ok(())) => {}
                }
            }
            let (late, session) = (ctx.late.clone(), peer.session.clone());
            crate::devmode::apply(on, password, move |r| {
                let frame = match r {
                    Ok(()) => {
                        let _ = late.send(Late::DevMode(on));
                        ControlFrame::ok(id)
                    }
                    Err(e) => ControlFrame::err(id, ErrorCode::Internal, e),
                };
                let _ = late.send(Late::Reply { session, frame: Box::new(frame) });
            });
            // Answered when it has taken effect (Late::Reply).
            Vec::new()
        }
        ControlMsg::CheckUpdate => {
            let owner = trust.lock().unwrap_or_else(|p| p.into_inner()).role(&peer.device) == Some(wb_proto::DeviceRole::Owner);
            if !owner {
                return fail(ErrorCode::Unauthorized, "only an owner device can do that".into());
            }
            let Some(ota_cfg) = ctx.ota.cloned() else {
                return fail(ErrorCode::Unavailable, "OTA updates are disabled on this camera".into());
            };
            let (late, session) = (ctx.late.clone(), peer.session.clone());
            crate::ota::check_in_background(ota_cfg, move |r| {
                let frame = match r {
                    Ok((current, available, up_to_date)) => {
                        ControlFrame::reply_to(id, ControlMsg::UpdateInfo { current, available, up_to_date })
                    }
                    Err(e) => ControlFrame::err(id, ErrorCode::Internal, e),
                };
                let _ = late.send(Late::Reply { session, frame: Box::new(frame) });
            });
            Vec::new()
        }
        ControlMsg::SetStorageConfig { config } => {
            let owner = trust.lock().unwrap_or_else(|p| p.into_inner()).role(&peer.device) == Some(wb_proto::DeviceRole::Owner);
            if !owner {
                return fail(ErrorCode::Unauthorized, "only an owner device can change storage settings".into());
            }
            if config.hot_reserve_pct > 80 {
                return fail(ErrorCode::BadRequest, "hot_reserve_pct must be <= 80".into());
            }
            if config.cloud_max_mb < 64 {
                return fail(ErrorCode::BadRequest, "cloud_max_mb must be at least 64 MB".into());
            }
            prefs.prefs.storage = config;
            prefs.save().map_or_else(|e| fail(ErrorCode::Internal, format!("saving storage config: {e}")), |_| ok())
        }
        ControlMsg::GetStorageStats => {
            let stats = match ctx.cloud {
                Some(c) => c.combined_stats(ctx.rec, ctx.rec_dir, ctx.rec_max_bytes),
                None => {
                    let local = ctx.rec.map(|r| r.storage_breakdown()).unwrap_or_default();
                    let free = ctx.rec_dir.and_then(|d| wb_os::fs_space(d).ok().map(|s| s.avail));
                    wb_proto::StorageStats {
                        local_used_bytes: local.total_bytes,
                        local_budget_bytes: ctx.rec_max_bytes,
                        local_free_bytes: free,
                        local_segments: local.segments,
                        local_oldest_ms: local.oldest_ms,
                        local_newest_ms: local.newest_ms,
                        local_idle_bytes: local.idle_bytes,
                        local_motion_bytes: local.motion_bytes,
                        local_object_bytes: local.object_bytes,
                        ..Default::default()
                    }
                }
            };
            vec![ControlFrame::reply_to(id, ControlMsg::StorageStats { stats })]
        }
        ControlMsg::PinSegment { start_ms, pinned } => {
            let Some(r) = ctx.rec else { return fail(ErrorCode::Unavailable, "recording is off".into()) };
            r.set_pinned(start_ms, pinned);
            ok()
        }
        ControlMsg::StartUpdate { tag } => {
            let owner = trust.lock().unwrap_or_else(|p| p.into_inner()).role(&peer.device) == Some(wb_proto::DeviceRole::Owner);
            if !owner {
                return fail(ErrorCode::Unauthorized, "only an owner device can do that".into());
            }
            let Some(ota_cfg) = ctx.ota.cloned() else {
                return fail(ErrorCode::Unavailable, "OTA updates are disabled on this camera".into());
            };
            let late = ctx.late.clone();
            match crate::ota::start_in_background(ota_cfg, tag, move |status| {
                let _ = late.send(Late::Ota(status));
            }) {
                Ok(()) => ok(),
                Err(e) => fail(ErrorCode::Busy, e),
            }
        }
        // Camera → viewer messages or newer types: not requests we serve.
        _ => fail(ErrorCode::BadRequest, "not a request".into()),
    }
}

fn registry_result(id: Option<u32>, r: wb_trust::Result<Vec<Action>>, actions: &mut Vec<Action>) -> Vec<ControlFrame> {
    match r {
        Ok(a) => {
            actions.extend(a);
            vec![ControlFrame::ok(id)]
        }
        Err(e) => vec![ControlFrame::err(id, ErrorCode::Unauthorized, e.to_string())],
    }
}

/// Merge segments separated by < 3 s into continuous spans.
fn merge_spans(segs: impl Iterator<Item = (u64, u64)>) -> Vec<RecordingSpan> {
    let mut out: Vec<RecordingSpan> = Vec::new();
    for (s, e) in segs {
        match out.last_mut() {
            Some(last) if s <= last.end_ms + 3_000 => last.end_ms = last.end_ms.max(e),
            _ => out.push(RecordingSpan { start_ms: s, end_ms: e }),
        }
    }
    out
}

/// Source address the kernel would use for the default route (no packets sent).
fn local_ip() -> IpAddr {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("1.1.1.1:53").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

struct Stats {
    since: Instant,
    cpu0: Duration,
    frames: u64,
    tx_bytes: u64,
    rx_bytes: u64,
    /// Longest loop pass (excluding the poll wait) since the last report.
    max_pass: Duration,
    /// UDP sends that failed (packets lost at the camera) since the last report.
    tx_errors: u64,
    /// Keyframe requests (PLI/FIR) received from viewers since the last report.
    plis: u64,
    /// Largest video keyframe size seen since the last report.
    max_kf_bytes: u64,
}

/// Wall time of a loop pass minus what it spent waiting in poll (consumed).
fn busy_since(start: Instant, now: Instant, poll_wait: &mut Duration) -> Duration {
    now.duration_since(start).saturating_sub(std::mem::take(poll_wait))
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            cpu0: wb_os::process_cpu_time(),
            frames: 0,
            tx_bytes: 0,
            rx_bytes: 0,
            max_pass: Duration::ZERO,
            tx_errors: 0,
            plis: 0,
            max_kf_bytes: 0,
        }
    }

    fn note_pass(&mut self, busy: Duration) {
        self.max_pass = self.max_pass.max(busy);
    }

    fn maybe_report(&mut self, now: Instant, peers: &[Peer], rec: Option<&Recorder>) {
        let dt = now.duration_since(self.since);
        if dt < Duration::from_secs(10) {
            return;
        }
        let cpu = wb_os::process_cpu_time();
        let secs = dt.as_secs_f64();
        let rec_line = rec.map_or(String::new(), |r| {
            use std::sync::atomic::Ordering::Relaxed;
            let s = r.stats();
            format!(
                " | rec segs {} {} MB dropped {} errors {} deleted {}",
                s.segments.load(Relaxed),
                s.kib.load(Relaxed) >> 10,
                s.dropped.load(Relaxed),
                s.write_errors.load(Relaxed),
                s.deleted.load(Relaxed)
            )
        });
        let active_viewers = peers.iter().filter(|p| p.connected && p.is_streaming()).count();
        let standby_viewers = peers.iter().filter(|p| p.connected && !p.is_streaming()).count();
        let standby_note = if standby_viewers > 0 { format!(", {standby_viewers} standby") } else { String::new() };
        log::info!(
            "stats: cpu {:.0}% | {:.1} fps | slowest pass {} ms | kf max {} KB | pli {} | viewers {} ({} playing{standby_note}) | tx {:.0} kbps ({} lost) rx {:.0} kbps{rec_line}",
            (cpu - self.cpu0).as_secs_f64() / secs * 100.0,
            self.frames as f64 / secs,
            self.max_pass.as_millis(),
            self.max_kf_bytes / 1024,
            self.plis,
            active_viewers,
            peers.iter().filter(|p| p.playback.is_some()).count(),
            self.tx_bytes as f64 * 8.0 / 1000.0 / secs,
            self.tx_errors,
            self.rx_bytes as f64 * 8.0 / 1000.0 / secs,
        );
        *self = Self {
            since: now,
            cpu0: cpu,
            frames: 0,
            tx_bytes: 0,
            rx_bytes: 0,
            max_pass: Duration::ZERO,
            tx_errors: 0,
            plis: 0,
            max_kf_bytes: 0,
        };
    }
}
