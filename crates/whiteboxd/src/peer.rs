//! One viewer: a str0m `Rtc` plus the track/channel ids negotiated for it.
//!
//! Following whitebox-rebirth: the browser offers live video+audio and a
//! second (recorded/playback) video+audio pair; the first m-line of each kind
//! is live, the second is reserved for playback.
use std::net::SocketAddr;
use std::time::Instant;

use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::media::{MediaKind, MediaTime, Mid, Pt};
use str0m::net::Protocol;
use str0m::{Candidate, Event, IceConnectionState, Output, Rtc};

pub struct Peer {
    pub session: String,
    /// Hub id of the browser connection (for future server-push to this viewer).
    #[allow(dead_code)]
    pub viewer: String,
    pub rtc: Rtc,
    pub live_video: Option<(Mid, Pt)>,
    pub live_audio: Option<(Mid, Pt)>,
    pub rec_video: Option<(Mid, Pt)>,
    pub rec_audio: Option<(Mid, Pt)>,
    pub control: Option<ChannelId>,
    pub connected: bool,
    pub created: Instant,
}

/// Things the media loop must act on.
pub enum PeerEvent {
    Transmit { dest: SocketAddr, data: Vec<u8> },
    KeyframeRequest,
    Control(Vec<u8>),
    Gone,
}

impl Peer {
    /// Build a peer and the SDP answer for a browser offer.
    pub fn answer(
        session: String,
        viewer: String,
        offer_sdp: &str,
        host: SocketAddr,
        srflx: Option<SocketAddr>,
    ) -> Result<(Peer, String), String> {
        let now = Instant::now();
        let mut rtc = Rtc::builder().set_rtp_mode(false).build(now);
        rtc.add_local_candidate(
            Candidate::host(host, Protocol::Udp).map_err(|e| format!("host candidate: {e}"))?,
        );
        if let Some(public) = srflx {
            if let Ok(c) = Candidate::server_reflexive(public, host, Protocol::Udp) {
                rtc.add_local_candidate(c);
            }
        }
        let offer = SdpOffer::from_sdp_string(offer_sdp).map_err(|e| format!("bad offer: {e}"))?;
        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| format!("accept offer: {e}"))?;
        let peer = Peer {
            session,
            viewer,
            rtc,
            live_video: None,
            live_audio: None,
            rec_video: None,
            rec_audio: None,
            control: None,
            connected: false,
            created: now,
        };
        Ok((peer, answer.to_sdp_string()))
    }

    /// Drain str0m: collect transmits and events. Returns the next wakeup.
    pub fn poll(&mut self, out: &mut Vec<PeerEvent>) -> Option<Instant> {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => return Some(t),
                Ok(Output::Transmit(t)) => out.push(PeerEvent::Transmit {
                    dest: t.destination,
                    data: t.contents.into(),
                }),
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
                log::info!(
                    "peer {}: connected ({:?} to set up)",
                    self.session,
                    self.created.elapsed()
                );
                out.push(PeerEvent::KeyframeRequest);
            }
            Event::MediaAdded(m) => {
                let want = if m.kind == MediaKind::Video {
                    "H264"
                } else {
                    "Opus"
                };
                let pt = self.rtc.writer(m.mid).and_then(|w| {
                    w.payload_params()
                        .find(|p| format!("{:?}", p.spec().codec).contains(want))
                        .map(|p| p.pt())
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
            Event::KeyframeRequest(_) => out.push(PeerEvent::KeyframeRequest),
            Event::ChannelOpen(id, label) => {
                if label == "control" {
                    self.control = Some(id);
                }
            }
            Event::ChannelData(d) => {
                if Some(d.id) == self.control {
                    out.push(PeerEvent::Control(d.data));
                }
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) | Event::Closed => {
                log::info!("peer {}: disconnected", self.session);
                out.push(PeerEvent::Gone);
            }
            _ => {}
        }
    }

    pub fn write_video(&mut self, now: Instant, pts: MediaTime, data: &[u8]) {
        if !self.connected {
            return;
        }
        if let Some((mid, pt)) = self.live_video {
            if let Some(w) = self.rtc.writer(mid) {
                let _ = w.write(pt, now, pts, data.to_vec());
            }
        }
    }

    pub fn wants_audio(&self) -> bool {
        self.connected && self.live_audio.is_some()
    }

    pub fn write_audio(&mut self, now: Instant, pts: MediaTime, data: &[u8]) {
        if let Some((mid, pt)) = self.live_audio.filter(|_| self.connected) {
            if let Some(w) = self.rtc.writer(mid) {
                let _ = w.write(pt, now, pts, data.to_vec());
            }
        }
    }

    pub fn send_control(&mut self, json: &str) {
        if let Some(id) = self.control {
            if let Some(mut ch) = self.rtc.channel(id) {
                let _ = ch.write(false, json.as_bytes());
            }
        }
    }
}
