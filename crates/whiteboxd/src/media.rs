//! The media loop: one thread, one poll() over the UDP socket, the encoder
//! fd and the signaling wake pipe. str0m is sans-IO, so this loop owns all
//! I/O and time. Frames go from encoder memory straight into str0m's
//! packetizer (the only copy is str0m's own).
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use str0m::media::{Frequency, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::Input;
use wb_core::{
    AudioSource, AutoDayNight, AutoDayNightConfig, DayNight, EncodedFrame, NightVision, PcmFrame,
    Ptz, Result, VideoSource,
};
use wb_device_t31::PanV3;
use wb_os::PollFd;

use crate::peer::{Peer, PeerEvent};
use crate::signaling::{FromMedia, Signaling, ToMedia};
use crate::stun::Stun;

#[derive(Debug, Clone)]
pub struct Options {
    pub audio: bool,
    pub opus_complexity: u8,
    pub max_viewers: usize,
    pub night: NightMode,
    pub stun_server: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NightMode {
    Auto,
    Day,
    Night,
}

/// Commands on the "control" data channel (JSON).
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    /// Relative pan/tilt in motor steps.
    Ptz {
        pan: i32,
        tilt: i32,
    },
    PtzStop,
    Night {
        mode: String,
    },
    State,
}

pub fn run(mut cam: PanV3, sig: Signaling, opts: Options, stop: &AtomicBool) -> Result<()> {
    let udp = UdpSocket::bind("0.0.0.0:0")?;
    udp.set_nonblocking(true)?;
    let host = SocketAddr::new(local_ip(), udp.local_addr()?.port());
    log::info!(
        "media: udp {host}, up to {} viewers, audio {}",
        opts.max_viewers,
        opts.audio
    );

    let mut stun = Stun::new();
    let mut stun_addr: Option<SocketAddr> = None;
    let mut next_stun = Instant::now();

    let mut opus = if opts.audio {
        Some(
            opus::Encoder::new(&opus::EncoderConfig::voice_16k(opts.opus_complexity)).map_err(
                |e| {
                    log::error!("opus: {e}");
                    wb_core::Error::Invalid("opus encoder init failed")
                },
            )?,
        )
    } else {
        None
    };
    let mut opus_buf = vec![0u8; 1500];

    let started = Instant::now();
    let mut auto = (opts.night == NightMode::Auto)
        .then(|| AutoDayNight::new(AutoDayNightConfig::default(), DayNight::Day));
    if let Some(n) = cam.night() {
        let initial = if opts.night == NightMode::Night {
            DayNight::Night
        } else {
            DayNight::Day
        };
        n.set_mode(initial)?;
    }
    let mut next_light = Instant::now() + Duration::from_secs(2);

    let mut peers: Vec<Peer> = Vec::new();
    let mut events = Vec::new();
    let mut buf = vec![0u8; 2048];
    let mut stats = Stats::new();

    while !stop.load(Ordering::SeqCst) {
        let now = Instant::now();

        // 1. Drain every peer: transmits, events, next timeout.
        let mut next_wake = now + Duration::from_millis(500);
        let mut gone = Vec::new();
        let mut want_idr = false;
        for (i, p) in peers.iter_mut().enumerate() {
            events.clear();
            if let Some(t) = p.poll(&mut events) {
                next_wake = next_wake.min(t);
            }
            for ev in events.drain(..) {
                match ev {
                    PeerEvent::Transmit { dest, data } => {
                        stats.tx_bytes += data.len() as u64;
                        let _ = udp.send_to(&data, dest);
                    }
                    PeerEvent::KeyframeRequest => want_idr = true,
                    PeerEvent::Control(data) => {
                        let reply = control(&mut cam, &data);
                        p.send_control(&reply);
                    }
                    PeerEvent::Gone => gone.push(i),
                }
            }
        }
        for i in gone.into_iter().rev() {
            let p = peers.remove(i);
            log::info!(
                "media: viewer {} left ({} remaining)",
                p.session,
                peers.len()
            );
        }
        if want_idr {
            if let Some(v) = cam.video() {
                let _ = v.request_keyframe();
            }
        }

        // 2. Wait for I/O. The mic has no fd, so cap the wait while audio is live.
        let video_fd = cam.video().and_then(|v| v.ready_fd()).unwrap_or(-1);
        let mut fds = [
            PollFd::new(udp.as_raw_fd()),
            PollFd::new(video_fd),
            PollFd::new(sig.wake_fd()),
        ];
        let mut wait = next_wake
            .saturating_duration_since(Instant::now())
            .as_millis() as i32;
        if opus.is_some() {
            wait = wait.min(10);
        }
        wb_os::poll_readable(&mut fds, wait.max(0))?;
        let now = Instant::now();

        // 3. Signaling.
        if fds[2].readable {
            sig.drain_wake();
        }
        while let Ok(msg) = sig.rx.try_recv() {
            match msg {
                ToMedia::Offer { from, session, sdp } => {
                    peers.retain(|p| p.session != session);
                    if peers.len() >= opts.max_viewers {
                        let oldest = peers.remove(0);
                        log::info!("media: viewer cap reached, dropping {}", oldest.session);
                    }
                    match Peer::answer(session.clone(), from.clone(), &sdp, host, stun.mapped) {
                        Ok((peer, answer)) => {
                            log::info!("media: answering viewer {session}");
                            peers.push(peer);
                            let _ = sig.tx.send(FromMedia::Answer {
                                to: from,
                                session,
                                sdp: answer,
                            });
                        }
                        Err(message) => {
                            log::warn!("media: offer {session} rejected: {message}");
                            let _ = sig.tx.send(FromMedia::Error {
                                to: from,
                                session,
                                message,
                            });
                        }
                    }
                }
                ToMedia::Hangup { session } => peers.retain(|p| p.session != session),
            }
        }

        // 4. Network input → STUN client or the owning peer.
        if fds[0].readable {
            while let Ok((n, source)) = udp.recv_from(&mut buf) {
                stats.rx_bytes += n as u64;
                if stun.handle(&buf[..n]) {
                    continue;
                }
                let Ok(contents) = (&buf[..n]).try_into() else {
                    continue;
                };
                let input = Input::Receive(
                    now,
                    Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: host,
                        contents,
                    },
                );
                if let Some(p) = peers.iter_mut().find(|p| p.rtc.accepts(&input)) {
                    let _ = p.rtc.handle_input(input);
                }
            }
        }

        // 5. Video: always drain the encoder (a full stream buffer stalls it),
        //    and fan each frame out to connected viewers, zero-copy until str0m.
        if let Some(video) = cam.video() {
            let mut scratch = Vec::new();
            // Bounded drain: no source may starve the loop (network, signaling, stop).
            for _ in 0..8 {
                let Some(frame) = video.next_frame(false)? else {
                    break;
                };
                stats.frames += 1;
                if !peers.iter().any(|p| p.connected) {
                    continue;
                }
                let pts = MediaTime::new(
                    (frame.pts_us().max(0) as u64) * 9 / 100,
                    Frequency::NINETY_KHZ,
                );
                let data: &[u8] = match frame.as_contiguous() {
                    Some(d) => d,
                    None => {
                        scratch.clear();
                        frame.copy_to(&mut scratch);
                        &scratch
                    }
                };
                for p in peers.iter_mut() {
                    p.write_video(now, pts, data);
                }
            }
        }

        // 6. Audio: drain the mic ring every pass; encode only if someone listens.
        if let (Some(mic), Some(enc)) = (cam.mic(), opus.as_mut()) {
            for _ in 0..16 {
                let Some(f) = mic.read(0)? else { break };
                if !peers.iter().any(|p| p.wants_audio()) {
                    continue;
                }
                match enc.encode(f.samples(), &mut opus_buf) {
                    Ok(len) => {
                        let pts = MediaTime::new(
                            (f.pts_us().max(0) as u64) * 48 / 1000,
                            Frequency::FORTY_EIGHT_KHZ,
                        );
                        for p in peers.iter_mut() {
                            p.write_audio(now, pts, &opus_buf[..len]);
                        }
                    }
                    Err(e) => log::debug!("opus: {e}"),
                }
            }
        }

        // 7. Advance str0m's clocks.
        for p in peers.iter_mut() {
            let _ = p.rtc.handle_input(Input::Timeout(now));
        }

        // 8. Housekeeping: STUN refresh, auto day/night, stats.
        if now >= next_stun {
            next_stun = now + Duration::from_secs(if stun.mapped.is_some() { 60 } else { 10 });
            if stun_addr.is_none() {
                stun_addr = opts
                    .stun_server
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut a| a.find(|a| a.is_ipv4()));
            }
            if let Some(a) = stun_addr {
                let _ = udp.send_to(&stun.request(), a);
            }
        }
        if let Some(policy) = auto.as_mut() {
            if now >= next_light {
                next_light = now + Duration::from_secs(1);
                if let Some(n) = cam.night() {
                    if let Ok(level) = n.light_level() {
                        if let Some(mode) = policy.update(now - started, level) {
                            log::info!(
                                "night: switching to {mode:?} (luma {}, gain {})",
                                level.luma,
                                level.gain
                            );
                            let _ = n.set_mode(mode);
                        }
                    }
                }
            }
        }
        stats.maybe_report(now, peers.iter().filter(|p| p.connected).count());
    }
    log::info!(
        "media: stopping; tearing down {} viewers and the camera",
        peers.len()
    );
    drop(peers);
    let t = Instant::now();
    drop(cam);
    log::info!("media: camera closed in {:?}", t.elapsed());
    Ok(())
}

fn control(cam: &mut PanV3, data: &[u8]) -> String {
    let reply = |ok: bool, msg: &str| format!(r#"{{"type":"ack","ok":{ok},"message":{:?}}}"#, msg);
    let cmd: Control = match serde_json::from_slice(data) {
        Ok(c) => c,
        Err(e) => return reply(false, &format!("bad command: {e}")),
    };
    match cmd {
        Control::Ptz { pan, tilt } => match cam.ptz() {
            Some(p) => match p.move_by(pan, tilt) {
                Ok(()) => reply(true, "moving"),
                Err(e) => reply(false, &e.to_string()),
            },
            None => reply(false, "ptz not available"),
        },
        Control::PtzStop => match cam.ptz() {
            Some(p) => reply(p.stop().is_ok(), "stopped"),
            None => reply(false, "ptz not available"),
        },
        Control::Night { mode } => {
            let m = match mode.as_str() {
                "day" => DayNight::Day,
                "night" => DayNight::Night,
                _ => return reply(false, "mode must be day|night"),
            };
            match cam.night() {
                Some(n) => match n.set_mode(m) {
                    Ok(()) => reply(true, &mode),
                    Err(e) => reply(false, &e.to_string()),
                },
                None => reply(false, "night vision not available"),
            }
        }
        Control::State => {
            let ptz = cam.ptz().and_then(|p| p.position().ok());
            let night = cam.night().and_then(|n| n.mode());
            format!(
                r#"{{"type":"state","night":{},"ptz":{}}}"#,
                night.map_or("null".into(), |m| format!(
                    "{:?}",
                    format!("{m:?}").to_lowercase()
                )),
                ptz.map_or("null".into(), |p| format!(
                    r#"{{"pan":{},"tilt":{},"pan_max":{},"tilt_max":{}}}"#,
                    p.pan, p.tilt, p.pan_max, p.tilt_max
                ))
            )
        }
    }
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
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            cpu0: wb_os::process_cpu_time(),
            frames: 0,
            tx_bytes: 0,
            rx_bytes: 0,
        }
    }

    fn maybe_report(&mut self, now: Instant, viewers: usize) {
        let dt = now.duration_since(self.since);
        if dt < Duration::from_secs(10) {
            return;
        }
        let cpu = wb_os::process_cpu_time();
        let secs = dt.as_secs_f64();
        log::info!(
            "stats: cpu {:.0}% | {:.1} fps encoded | viewers {} | tx {:.0} kbps rx {:.0} kbps",
            (cpu - self.cpu0).as_secs_f64() / secs * 100.0,
            self.frames as f64 / secs,
            viewers,
            self.tx_bytes as f64 * 8.0 / 1000.0 / secs,
            self.rx_bytes as f64 * 8.0 / 1000.0 / secs
        );
        *self = Self {
            since: now,
            cpu0: cpu,
            frames: 0,
            tx_bytes: 0,
            rx_bytes: 0,
        };
    }
}
