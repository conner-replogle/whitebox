//! One viewer: a str0m `Rtc`, the m-lines negotiated for it, and (when the
//! viewer is reviewing recordings) its own playback player.
//!
//! Following whitebox-rebirth, the browser offers live video+audio then a
//! recorded video+audio pair. The first m-line of each kind is live, the
//! second carries playback. The live audio m-line is sendrecv so the browser
//! can talk back through the camera speaker.
use std::net::SocketAddr;
use std::time::Instant;

use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::Protocol;
use str0m::crypto::dtls::DtlsCert;
use str0m::{Candidate, Event, IceConnectionState, Output, Rtc};
use wb_media::{FrameKind, MediaFrame, Player};

pub struct Peer {
    pub session: String,
    pub rtc: Rtc,
    pub live_video: Option<(Mid, Pt)>,
    pub live_audio: Option<(Mid, Pt)>,
    pub rec_video: Option<(Mid, Pt)>,
    pub rec_audio: Option<(Mid, Pt)>,
    pub control: Option<ChannelId>,
    pub connected: bool,
    pub created: Instant,
    pub playback: Option<Playback>,
}

/// Per-viewer playback: the player plus monotonic RTP clocks for the
/// recorded track pair (never reset within the session, as in rebirth).
pub struct Playback {
    pub player: Player,
    video_ts: u64,
    audio_ts: u64,
    last_video_pts: Option<u64>,
    pub last_report: Instant,
}

impl Playback {
    pub fn new(player: Player, now: Instant) -> Self {
        Self { player, video_ts: 0, audio_ts: 0, last_video_pts: None, last_report: now }
    }
}

/// Things the media loop must act on.
pub enum PeerEvent {
    Transmit { dest: SocketAddr, data: Vec<u8> },
    KeyframeRequest,
    Control(Vec<u8>),
    /// An Opus packet the viewer sent on the live audio m-line (talk-back).
    TalkAudio(Vec<u8>),
    Gone,
}

impl Peer {
    /// `cert` is generated once per process: creating one per viewer (ECDSA in
    /// software on this core) was part of a 0.4-2 s connection setup.
    pub fn answer(session: String, offer_sdp: &str, host: SocketAddr, srflx: Option<SocketAddr>, cert: &DtlsCert) -> Result<(Peer, String), String> {
        let now = Instant::now();
        let mut rtc = Rtc::builder().set_rtp_mode(false).set_dtls_cert(cert.clone()).build(now);
        rtc.add_local_candidate(Candidate::host(host, Protocol::Udp).map_err(|e| format!("host candidate: {e}"))?);
        if let Some(public) = srflx {
            if let Ok(c) = Candidate::server_reflexive(public, host, Protocol::Udp) {
                rtc.add_local_candidate(c);
            }
        }
        let offer = SdpOffer::from_sdp_string(offer_sdp).map_err(|e| format!("bad offer: {e}"))?;
        let answer = rtc.sdp_api().accept_offer(offer).map_err(|e| format!("accept offer: {e}"))?;
        let peer = Peer {
            session,
            rtc,
            live_video: None,
            live_audio: None,
            rec_video: None,
            rec_audio: None,
            control: None,
            connected: false,
            created: now,
            playback: None,
        };
        Ok((peer, answer.to_sdp_string()))
    }

    /// Drain str0m: collect transmits and events. Returns the next wakeup.
    pub fn poll(&mut self, out: &mut Vec<PeerEvent>) -> Option<Instant> {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => return Some(t),
                Ok(Output::Transmit(t)) => out.push(PeerEvent::Transmit { dest: t.destination, data: t.contents.into() }),
                Ok(Output::Event(e)) => self.on_event(e, out),
                Err(e) => {
                    log::warn!("peer {}: rtc error: {e}", self.session);
                    out.push(PeerEvent::Gone);
                    return None;
                }
            }
        }
    }

    fn on_event(&mut self, e: Event, out: &mut Vec<PeerEvent>) {
        match e {
            Event::Connected => {
                self.connected = true;
                log::info!("peer {}: connected ({:?} to set up)", self.session, self.created.elapsed());
                out.push(PeerEvent::KeyframeRequest);
            }
            Event::MediaAdded(m) => {
                let want = if m.kind == MediaKind::Video { "H264" } else { "Opus" };
                let pt = self.rtc.writer(m.mid).and_then(|w| {
                    w.payload_params().find(|p| format!("{:?}", p.spec().codec).contains(want)).map(|p| p.pt())
                });
                let Some(pt) = pt else {
                    log::warn!("peer {}: no {want} in m-line {}", self.session, m.mid);
                    return;
                };
                let slot = match m.kind {
                    MediaKind::Video if self.live_video.is_none() => &mut self.live_video,
                    MediaKind::Video => &mut self.rec_video,
                    MediaKind::Audio if self.live_audio.is_none() => &mut self.live_audio,
                    MediaKind::Audio => &mut self.rec_audio,
                };
                *slot = Some((m.mid, pt));
                if m.kind == MediaKind::Video {
                    out.push(PeerEvent::KeyframeRequest);
                }
            }
            Event::MediaData(d) => {
                if Some(d.mid) == self.live_audio.map(|(m, _)| m) {
                    out.push(PeerEvent::TalkAudio(d.data.to_vec()));
                }
            }
            Event::KeyframeRequest(_) => out.push(PeerEvent::KeyframeRequest),
            Event::ChannelOpen(id, label) if label == wb_proto::CONTROL_CHANNEL => self.control = Some(id),
            Event::ChannelData(d) if Some(d.id) == self.control => out.push(PeerEvent::Control(d.data)),
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) | Event::Closed => {
                log::info!("peer {}: disconnected", self.session);
                out.push(PeerEvent::Gone);
            }
            _ => {}
        }
    }

    fn write(&mut self, track: Option<(Mid, Pt)>, now: Instant, ts: MediaTime, data: &[u8]) {
        if let Some((mid, pt)) = track {
            if let Some(w) = self.rtc.writer(mid) {
                let _ = w.write(pt, now, ts, data.to_vec());
            }
        }
    }

    /// Live media goes out only while this viewer isn't reviewing a recording
    /// (NVR-style switch: keeps the uplink for one stream at a time).
    pub fn wants_live(&self) -> bool {
        self.connected && self.playback.is_none()
    }

    pub fn wants_live_audio(&self) -> bool {
        self.wants_live() && self.live_audio.is_some()
    }

    pub fn write_live_video(&mut self, now: Instant, pts: MediaTime, data: &[u8]) {
        if self.wants_live() {
            self.write(self.live_video, now, pts, data);
        }
    }

    pub fn write_live_audio(&mut self, now: Instant, pts: MediaTime, data: &[u8]) {
        if self.wants_live() {
            self.write(self.live_audio, now, pts, data);
        }
    }

    /// Push every recorded frame that is due into the recorded track pair.
    /// Returns false when playback has finished.
    pub fn pump_playback(&mut self, now: Instant) -> bool {
        let Some(mut pb) = self.playback.take() else { return true };
        let mut emitted = 0;
        while let Some(f) = pb.player.poll(now) {
            self.write_recorded(&mut pb, now, &f);
            emitted += 1;
            if emitted >= 300 {
                break;
            }
        }
        let done = pb.player.is_done();
        self.playback = Some(pb);
        !done
    }

    fn write_recorded(&mut self, pb: &mut Playback, now: Instant, f: &MediaFrame) {
        match f.kind {
            FrameKind::Video => {
                if let Some(last) = pb.last_video_pts {
                    pb.video_ts += f.pts_us.saturating_sub(last) * 90 / 1000;
                }
                pb.last_video_pts = Some(f.pts_us);
                let ts = MediaTime::new(pb.video_ts, Frequency::NINETY_KHZ);
                self.write(self.rec_video, now, ts, &f.data);
            }
            FrameKind::Audio => {
                let ts = MediaTime::new(pb.audio_ts, Frequency::FORTY_EIGHT_KHZ);
                pb.audio_ts += 960;
                self.write(self.rec_audio, now, ts, &f.data);
            }
        }
    }

    pub fn send_control(&mut self, frame: &wb_proto::ControlFrame) {
        if let Some(id) = self.control {
            if let Some(mut ch) = self.rtc.channel(id) {
                let _ = ch.write(false, frame.encode().as_bytes());
            }
        }
    }
}
