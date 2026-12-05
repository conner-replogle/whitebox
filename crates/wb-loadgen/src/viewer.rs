//! One headless viewer: the same offer as the iPhone app (live video, live
//! audio sendrecv for talk-back, recorded video, recorded audio, `control`
//! data channel), sealed through the real hub as a paired device, measuring
//! what a user would see.
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::media::{Direction, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use wb_proto::{ControlFrame, ControlMsg, HubMsg, SealedMsg};

use crate::device::Device;
use crate::hub::HubLink;

#[derive(Debug, Clone, Copy, Serialize)]
pub enum Mode {
    Live,
    /// Play recordings at `speed`, seeking to a random point every `seek_every`.
    Playback { speed: f32, seek_every: Option<Duration> },
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub mode: Mode,
    /// How long to stay after connecting (ignored with `leave_after_first_frame`).
    pub duration: Duration,
    /// Send `get_state` this often and record the round trip.
    pub ping_every: Option<Duration>,
    /// Churn: hang up as soon as the first live frame arrives.
    pub leave_after_first_frame: bool,
    /// Give up if not connected by then.
    pub connect_timeout: Duration,
    /// Send this once the control channel opens, print the reply and leave.
    pub admin: Option<ControlMsg>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Track {
    pub frames: u64,
    pub bytes: u64,
    /// Received frames per second over the time this track was flowing.
    pub fps: f64,
    pub kbps: f64,
    /// Largest gap between consecutive frames (ms): stutter.
    pub max_gap_ms: f64,
    #[serde(skip)]
    first: Option<Instant>,
    #[serde(skip)]
    last: Option<Instant>,
}

impl Track {
    fn note(&mut self, now: Instant, bytes: usize) {
        if let Some(last) = self.last {
            self.max_gap_ms = self.max_gap_ms.max(now.duration_since(last).as_secs_f64() * 1000.0);
        }
        self.first.get_or_insert(now);
        self.last = Some(now);
        self.frames += 1;
        self.bytes += bytes as u64;
    }
    fn finish(&mut self) {
        if let (Some(a), Some(b)) = (self.first, self.last) {
            let secs = b.duration_since(a).as_secs_f64();
            if secs > 0.5 {
                self.fps = (self.frames.saturating_sub(1)) as f64 / secs;
                self.kbps = self.bytes as f64 * 8.0 / 1000.0 / secs;
            }
        }
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct Report {
    pub name: String,
    pub mode: String,
    pub error: Option<String>,
    /// Offer sent → answer received.
    pub answer_ms: Option<f64>,
    /// Offer sent → ICE/DTLS connected.
    pub connect_ms: Option<f64>,
    /// Offer sent → first live video frame.
    pub first_frame_ms: Option<f64>,
    pub live_video: Track,
    pub live_audio: Track,
    pub rec_video: Track,
    pub rec_audio: Track,
    /// Recording position advanced / wall time per seek interval, from the camera's position reports (should equal the speed).
    pub playback_speed: Vec<f64>,
    /// `play` sent → first recorded frame after the ack (ms), per seek.
    pub seek_ms: Vec<f64>,
    /// Control request round trips (ms).
    pub rtt_ms: Vec<f64>,
    pub control_errors: Vec<String>,
    /// Worst loss fraction str0m reported on any incoming track (0..1).
    pub max_loss: f32,
    pub nacks: u64,
    pub plis: u64,
    /// `viewers` pushes received: (live, playback).
    pub viewer_pushes: Vec<(u8, u8)>,
    /// The camera ended this session (ICE disconnect / close) before we left.
    pub dropped_by_camera: bool,
    pub seconds: f64,
}

struct Pending {
    sent: Instant,
    what: &'static str,
}

pub fn run(device: &Device, name: &str, plan: &Plan, stop: &Arc<AtomicBool>) -> Report {
    let mut r = Report { name: name.into(), mode: format!("{:?}", plan.mode), ..Default::default() };
    let started = Instant::now();
    if let Err(e) = session(device, plan, stop, &mut r) {
        r.error = Some(e);
    }
    r.seconds = started.elapsed().as_secs_f64();
    for t in [&mut r.live_video, &mut r.live_audio, &mut r.rec_video, &mut r.rec_audio] {
        t.finish();
    }
    r
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn session(device: &Device, plan: &Plan, stop: &Arc<AtomicBool>, r: &mut Report) -> Result<(), String> {
    let hub: HubLink = device.open_hub("wb-loadgen/0.2")?;
    let sock = UdpSocket::bind((local_ip(), 0)).map_err(|e| format!("udp: {e}"))?;
    let local = sock.local_addr().map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_millis(5))).ok();

    let now = Instant::now();
    let mut rtc = Rtc::builder().set_rtp_mode(false).set_stats_interval(Some(Duration::from_secs(1))).build(now);
    rtc.add_local_candidate(Candidate::host(local, Protocol::Udp).map_err(|e| format!("candidate: {e}"))?);
    let mut api = rtc.sdp_api();
    // Same order as the web app: live pair, then recorded pair.
    let live_v = api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    let live_a = api.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
    let rec_v = api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    let rec_a = api.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
    api.add_channel(wb_proto::CONTROL_CHANNEL.into());
    let (offer, pending) = api.apply().ok_or("nothing to offer")?;
    let mut pending: Option<SdpPendingOffer> = Some(pending);

    let session = format!("s-bench-{}-{}", std::process::id(), now.elapsed().as_nanos() ^ (r.name.len() as u128 * 7919));
    let offer_at = Instant::now();
    let trace = std::env::var_os("WB_LOADGEN_TRACE").is_some();
    hub.tx.send(device.seal(SealedMsg::Offer { session: session.clone(), sdp: offer.to_sdp_string(), standby: false })?).map_err(|_| "hub closed")?;

    let mut buf = vec![0u8; 2048];
    let mut control: Option<ChannelId> = None;
    let mut next_id: u32 = 1;
    let mut waiting: HashMap<u32, Pending> = HashMap::new();
    let mut connected_at: Option<Instant> = None;
    let mut deadline: Option<Instant> = None;
    let mut next_ping: Option<Instant> = None;
    let mut next_seek: Option<Instant> = None;
    let mut spans: Vec<(u64, u64)> = Vec::new();
    let mut seek_sent: Option<Instant> = None;
    let mut seek_acked = false;
    // Playback speed window: (wall start, media start, wall last, media last).
    let mut window: Option<(Instant, f64, Instant, f64)> = None;
    let mut pseudo: u64 = 0x9e37_79b9_7f4a_7c15 ^ (r.name.len() as u64);


    loop {
        let now = Instant::now();
        if stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| now >= d) {
            break;
        }
        if connected_at.is_none() && now.duration_since(offer_at) > plan.connect_timeout {
            return Err(format!("not connected after {:?}", plan.connect_timeout));
        }

        // Signaling.
        while let Ok(f) = hub.rx.try_recv() {
            let msg = match f.msg {
                HubMsg::Sealed { enc, ct } => device.open(&enc, &ct)?.msg,
                HubMsg::Error { code, message, .. } => return Err(format!("hub error {code:?}: {message}")),
                _ => continue,
            };
            match msg {
                SealedMsg::Answer { session: s, sdp } if s == session => {
                    r.answer_ms = Some(ms(offer_at.elapsed()));
                    if trace {
                        let cands: Vec<&str> = sdp.lines().filter(|l| l.starts_with("a=candidate") || l.starts_with("a=setup")).collect();
                        eprintln!("    [{}] +{:>5.0} ms answer, candidates {cands:?}", r.name, r.answer_ms.unwrap_or(0.0));
                    }
                    let answer = SdpAnswer::from_sdp_string(&sdp).map_err(|e| format!("bad answer: {e}"))?;
                    if let Some(p) = pending.take() {
                        rtc.sdp_api().accept_answer(p, answer).map_err(|e| format!("accept answer: {e}"))?;
                    }
                }
                SealedMsg::Error { session: s, code, message } if s.as_deref().is_none_or(|s| s == session) => {
                    return Err(format!("camera error {code:?}: {message}"));
                }
                SealedMsg::Revoked => return Err("this device was removed from the camera".into()),
                _ => {}
            }
        }

        // Timed actions.
        if control.is_some() {
            if next_ping.is_some_and(|t| now >= t) {
                send_ctl(&mut rtc, control, &mut waiting, &mut next_id, ControlMsg::GetState, "get_state");
                next_ping = plan.ping_every.map(|p| now + p);
            }
            if next_seek.is_some_and(|t| now >= t) && !spans.is_empty() {
                if let Mode::Playback { speed, seek_every } = plan.mode {
                    pseudo ^= pseudo << 13;
                    pseudo ^= pseudo >> 7;
                    pseudo ^= pseudo << 17;
                    let start = pick_start(&spans, pseudo);
                    if let Some((w0, m0, w1, m1)) = window.take() {
                        let wall = w1.duration_since(w0).as_secs_f64();
                        if wall > 1.5 {
                            r.playback_speed.push((m1 - m0) / wall);
                        }
                    }
                    send_ctl(&mut rtc, control, &mut waiting, &mut next_id, ControlMsg::Play { start_ms: start, speed }, "play");
                    seek_sent = Some(now);
                    seek_acked = false;
                    next_seek = seek_every.map(|e| now + e);
                }
            }
        }

        // Drive str0m.
        let timeout = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(t)) => break t,
                Ok(Output::Transmit(t)) => {
                    let _ = sock.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(e)) => {
                    let now = Instant::now();
                    if trace && !matches!(e, Event::MediaData(_) | Event::MediaIngressStats(_) | Event::PeerStats(_) | Event::MediaEgressStats(_) | Event::ChannelData(_)) {
                        eprintln!("    [{}] +{:>5.0} ms {e:?}", r.name, ms(now.duration_since(offer_at)));
                    }
                    match e {
                        Event::Connected => {
                            connected_at = Some(now);
                            r.connect_ms = Some(ms(now.duration_since(offer_at)));
                            if !plan.leave_after_first_frame {
                                deadline = Some(now + plan.duration);
                            }
                        }
                        Event::IceConnectionStateChange(IceConnectionState::Disconnected) | Event::Closed => {
                            if connected_at.is_some() {
                                r.dropped_by_camera = true;
                                return Ok(());
                            }
                        }
                        Event::ChannelOpen(cid, _) => {
                            control = Some(cid);
                            if let Some(msg) = plan.admin.clone() {
                                send_ctl(&mut rtc, control, &mut waiting, &mut next_id, msg, "admin");
                                continue;
                            }
                            send_ctl(&mut rtc, control, &mut waiting, &mut next_id, ControlMsg::GetState, "get_state");
                            next_ping = plan.ping_every.map(|p| now + p);
                            if matches!(plan.mode, Mode::Playback { .. }) {
                                send_ctl(&mut rtc, control, &mut waiting, &mut next_id, ControlMsg::ListRecordings { from_ms: None, to_ms: None }, "list_recordings");
                            }
                        }
                        Event::ChannelData(d) if Some(d.id) == control => {
                            let Ok(f) = ControlFrame::decode(&d.data) else { continue };
                            if let Some(p) = f.id.and_then(|id| waiting.remove(&id)) {
                                r.rtt_ms.push(ms(now.duration_since(p.sent)));
                                if p.what == "admin" {
                                    println!("{}", serde_json::to_string_pretty(&f).unwrap_or_default());
                                    deadline = Some(now);
                                    continue;
                                }
                                match f.msg {
                                    ControlMsg::Ack { ok: false, code, message } => {
                                        r.control_errors.push(format!("{}: {code:?} {}", p.what, message.unwrap_or_default()));
                                    }
                                    ControlMsg::Ack { ok: true, .. } if p.what == "play" => seek_acked = true,
                                    ControlMsg::Recordings { spans: s, .. } => {
                                        spans = s.iter().map(|s| (s.start_ms, s.end_ms)).collect();
                                        next_seek = Some(now); // start playing right away
                                    }
                                    _ => {}
                                }
                            } else if let ControlMsg::Viewers { live, playback } = f.msg {
                                r.viewer_pushes.push((live, playback));
                            } else if let ControlMsg::Playback { position_ms, paused: false, .. } = f.msg {
                                // Speed = recording position advanced / wall time, per seek interval.
                                let pos = position_ms as f64 / 1000.0;
                                window = Some(match window {
                                    None => (now, pos, now, pos),
                                    Some((w0, p0, _, _)) => (w0, p0, now, pos),
                                });
                            }
                        }
                        Event::MediaData(m) => {
                            let bytes = m.data.len();
                            if m.mid == live_v {
                                r.live_video.note(now, bytes);
                                if r.first_frame_ms.is_none() {
                                    r.first_frame_ms = Some(ms(now.duration_since(offer_at)));
                                    if plan.leave_after_first_frame {
                                        deadline = Some(now);
                                    }
                                }
                            } else if m.mid == live_a {
                                r.live_audio.note(now, bytes);
                            } else if m.mid == rec_v {
                                r.rec_video.note(now, bytes);
                                if seek_acked {
                                    if let Some(t) = seek_sent.take() {
                                        r.seek_ms.push(ms(now.duration_since(t)));
                                    }
                                }
                            } else if m.mid == rec_a {
                                r.rec_audio.note(now, bytes);
                            }
                        }
                        Event::MediaIngressStats(s) => {
                            r.max_loss = r.max_loss.max(s.loss.unwrap_or(0.0));
                            if s.mid == live_v || s.mid == rec_v {
                                r.nacks = r.nacks.max(s.nacks);
                                r.plis = r.plis.max(s.plis);
                            }
                        }
                        _ => {}
                    }
                }
                Err(e) => return Err(format!("rtc: {e}")),
            }
        };

        // Network input (or a timeout tick).
        let wait = timeout.saturating_duration_since(Instant::now()).clamp(Duration::from_millis(1), Duration::from_millis(5));
        sock.set_read_timeout(Some(wait)).ok();
        match sock.recv_from(&mut buf) {
            Ok((n, source)) => {
                if let Ok(contents) = buf[..n].try_into() {
                    let _ = rtc.handle_input(Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: local, contents }));
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                let _ = rtc.handle_input(Input::Timeout(Instant::now()));
            }
            Err(e) => return Err(format!("udp: {e}")),
        }
    }
    if let Some((w0, m0, w1, m1)) = window {
        let wall = w1.duration_since(w0).as_secs_f64();
        if wall > 1.5 {
            r.playback_speed.push((m1 - m0) / wall);
        }
    }
    if let Ok(f) = device.seal(SealedMsg::Hangup { session }) {
        let _ = hub.tx.send(f);
    }
    rtc.disconnect();
    // Give the hub thread a moment to deliver the hangup before the link drops.
    std::thread::sleep(Duration::from_millis(100));
    Ok(())
}

fn send_ctl(rtc: &mut Rtc, control: Option<ChannelId>, waiting: &mut HashMap<u32, Pending>, next_id: &mut u32, msg: ControlMsg, what: &'static str) {
    let Some(cid) = control else { return };
    let id = *next_id;
    *next_id += 1;
    let frame = ControlFrame { id: Some(id), ..ControlFrame::new(msg) };
    if let Some(mut ch) = rtc.channel(cid) {
        if ch.write(false, frame.encode().as_bytes()).is_ok() {
            waiting.insert(id, Pending { sent: Instant::now(), what });
        }
    }
}

/// A start time inside the recordings, at least a minute before the end.
fn pick_start(spans: &[(u64, u64)], rnd: u64) -> u64 {
    let total: u64 = spans.iter().map(|(a, b)| b.saturating_sub(*a)).sum();
    let mut at = rnd % total.max(1);
    for (a, b) in spans {
        let len = b.saturating_sub(*a);
        if at < len {
            return (a + at).min(b.saturating_sub(60_000).max(*a));
        }
        at -= len;
    }
    spans[0].0
}

fn local_ip() -> IpAddr {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("1.1.1.1:53").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a: SocketAddr| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}
