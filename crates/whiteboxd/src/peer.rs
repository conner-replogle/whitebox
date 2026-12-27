//! One viewer: a str0m `Rtc`, the m-lines negotiated for it, and (when the
//! viewer is reviewing recordings) its own playback thread (see playback.rs).
//!
//! Following whitebox-rebirth, the browser offers live video+audio then a
//! recorded video+audio pair. The first m-line of each kind is live, the
//! second carries playback. The live audio m-line is sendrecv so the browser
//! can talk back through the camera speaker.
use std::net::{SocketAddr, UdpSocket};
use std::time::Instant;

use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::Protocol;
use str0m::crypto::dtls::DtlsCert;
use str0m::{Candidate, Event, IceConnectionState, Output, Rtc};
use wb_media::{FrameKind, MediaFrame};

use crate::playback::Feed;

pub struct Peer {
    pub session: String,
    /// The paired device that sealed the offer (its key id).
    pub device: String,
    pub rtc: Rtc,
    pub live_video: Option<(Mid, Pt)>,
    pub live_audio: Option<(Mid, Pt)>,
    pub rec_video: Option<(Mid, Pt)>,
    pub rec_audio: Option<(Mid, Pt)>,
    pub control: Option<ChannelId>,
    /// Recording thumbnails go out here (binary; see thumbs.rs).
    pub thumbs: Option<ChannelId>,
    pub connected: bool,
    /// True while this peer is actively receiving live media (false in standby).
    pub watching: bool,
    pub connected_at: Option<Instant>,
    pub created: Instant,
    /// Set while this viewer reviews a recording (its playback thread).
    pub playback: Option<Feed>,
}

/// Things the media loop must act on.
pub enum PeerEvent {
    KeyframeRequest,
    /// Control data channel just opened; media loop can push initial state immediately.
    ControlOpen,
    Control(Vec<u8>),
    /// An Opus packet the viewer sent on the live audio m-line (talk-back).
    TalkAudio(Vec<u8>),
    Gone,
}

impl Peer {
    /// A fresh `Rtc` for one viewer. Costs ~250 ms of CPU on the camera (str0m's
    /// DTLS instance setup in software), so the media loop takes these from a
    /// pool built ahead of time on a background thread (see media.rs).
    /// `cert` is shared by every viewer of the process.
    pub fn new_rtc(cert: &DtlsCert) -> Rtc {
        Rtc::builder()
            .set_rtp_mode(false)
            .set_dtls_cert(cert.clone())
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            // Camera never receives video; trim unused RX reorder buffer, but
            // keep ~3-4 s of video NACK/RTX history (1024 pkts, ~1.2 MB) so
            // lost keyframe/P-frame packets over 2.4 GHz Wi-Fi are recovered
            // by NACK instead of stalling iOS VideoToolbox at 0 fps until the
            // next IDR (256 pkts evicted a 170-pkt keyframe in ~300 ms).
            .set_reordering_size_video(0)
            .set_send_buffer_video(1024)
            .build(Instant::now())
    }

    pub fn answer(device: String, session: String, offer_sdp: &str, host: SocketAddr, srflx: Option<SocketAddr>, standby: bool, mut rtc: Rtc) -> Result<(Peer, String), String> {
        let now = Instant::now();
        // A pooled Rtc may have been built long ago, and its DTLS clock (dimpl's
        // `last_now`) is the build instant until it sees a timeout. The handshake
        // deadline (40 s) and retransmit timers are armed from that clock, so a
        // spare older than 40 s failed every handshake ("DTLS error: timeout:
        // connect"). Nothing is armed yet, so moving the clock to now is enough.
        let _ = rtc.handle_input(str0m::Input::Timeout(now));
        rtc.add_local_candidate(Candidate::host(host, Protocol::Udp).map_err(|e| format!("host candidate: {e}"))?);
        if let Some(public) = srflx {
            if let Ok(c) = Candidate::server_reflexive(public, host, Protocol::Udp) {
                rtc.add_local_candidate(c);
            }
        }
        let offer = SdpOffer::from_sdp_string(offer_sdp).map_err(|e| format!("bad offer: {e}"))?;
        let answer_sdp = rtc.sdp_api().accept_offer(offer).map_err(|e| format!("accept offer: {e}"))?.to_sdp_string();
        let peer = Peer {
            session,
            device,
            rtc,
            live_video: None,
            live_audio: None,
            rec_video: None,
            rec_audio: None,
            control: None,
            thumbs: None,
            connected: false,
            watching: !standby,
            connected_at: None,
            created: now,
            playback: None,
        };
        Ok((peer, answer_sdp))
    }

    /// Maximum UDP datagrams transmitted per viewer per loop pass.
    /// 24 packets (~6.5 ms SRTP on MIPS32) lets panning P-frames flush in a
    /// single pass while still pacing 100+ packet keyframes across chunks so
    /// RTCP NACKs/PLIs, talkback, and control stay responsive over 2.4 GHz Wi-Fi.
    const MAX_TX_PER_PASS: usize = 24;

    /// Drain str0m: send up to `MAX_TX_PER_PASS` UDP transmits directly (zero
    /// intermediate copies) and collect non-transmit events. Returns
    /// `(next_wake, more_tx)` where `more_tx` means more packets remain queued.
    pub fn poll(&mut self, udp: &UdpSocket, tx_bytes: &mut u64, tx_errors: &mut u64, out: &mut Vec<PeerEvent>) -> (Option<Instant>, bool) {
        let mut sent = 0usize;
        loop {
            if sent >= Self::MAX_TX_PER_PASS {
                return (None, true);
            }
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => return (Some(t), false),
                Ok(Output::Transmit(t)) => {
                    *tx_bytes += t.contents.len() as u64;
                    if udp.send_to(&t.contents, t.destination).is_err() {
                        // Full send buffer (EAGAIN/ENOBUFS): the packet is lost. Counted, never silent.
                        *tx_errors += 1;
                    }
                    sent += 1;
                }
                Ok(Output::Event(e)) => self.on_event(e, out),
                Err(e) => {
                    log::warn!("peer {}: rtc error: {e}", self.session);
                    out.push(PeerEvent::Gone);
                    return (None, false);
                }
            }
        }
    }

    fn on_event(&mut self, e: Event, out: &mut Vec<PeerEvent>) {
        match e {
            Event::Connected => {
                self.connected = true;
                self.connected_at = Some(Instant::now());
                log::info!(
                    "peer {}: connected ({:?} to set up{})",
                    self.session,
                    self.created.elapsed(),
                    if self.watching { "" } else { ", standby" }
                );
                if self.watching {
                    out.push(PeerEvent::KeyframeRequest);
                }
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
                if m.kind == MediaKind::Video && self.watching {
                    out.push(PeerEvent::KeyframeRequest);
                }
            }
            Event::MediaData(d) => {
                if self.watching && Some(d.mid) == self.live_audio.map(|(m, _)| m) {
                    out.push(PeerEvent::TalkAudio(d.data.to_vec()));
                }
            }
            Event::KeyframeRequest(_) => {
                if self.watching {
                    out.push(PeerEvent::KeyframeRequest);
                }
            }
            Event::ChannelOpen(id, label) if label == wb_proto::CONTROL_CHANNEL => {
                self.control = Some(id);
                let since_conn = self.connected_at.map(|t| t.elapsed()).unwrap_or_else(|| self.created.elapsed());
                log::info!(
                    "peer {}: control channel open ({:?} after connect, {:?} total)",
                    self.session,
                    since_conn,
                    self.created.elapsed()
                );
                out.push(PeerEvent::ControlOpen);
            }
            Event::ChannelOpen(id, label) if label == wb_proto::THUMBS_CHANNEL => self.thumbs = Some(id),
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

    /// Whether this viewer is actively receiving live or recorded media
    /// (counts toward `max_viewers`). Standby peers keep only ICE/DTLS/SCTP up.
    pub fn is_streaming(&self) -> bool {
        self.watching || self.playback.is_some()
    }

    /// Live media goes out only while this viewer is watching live (not in
    /// standby and not reviewing a recording).
    pub fn wants_live(&self) -> bool {
        self.connected && self.watching && self.playback.is_none()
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

    /// Send one recorded frame on the recorded track pair. RTP time is the
    /// frame's due time on this viewer's clock: monotonic across seeks, pauses
    /// and speed changes, and independent of when the loop got to it.
    pub fn write_recorded(&mut self, now: Instant, f: &MediaFrame, due: Instant) {
        let since = due.saturating_duration_since(self.created);
        match f.kind {
            FrameKind::Video => {
                let ts = MediaTime::new((since.as_micros() * 9 / 100) as u64, Frequency::NINETY_KHZ);
                self.write(self.rec_video, now, ts, &f.data);
            }
            FrameKind::Audio => {
                let ts = MediaTime::new((since.as_micros() * 48 / 1000) as u64, Frequency::FORTY_EIGHT_KHZ);
                self.write(self.rec_audio, now, ts, &f.data);
            }
        }
    }

    /// Send one thumbnail reply. `false`: not now (the channel is backed up,
    /// keep it and try again); a viewer without the channel drops it.
    pub fn send_thumb(&mut self, data: &[u8]) -> bool {
        /// Queued on the channel before we wait (a few pictures): the control
        /// channel and media share the association.
        const MAX_BUFFERED: usize = 128 * 1024;
        let Some(mut ch) = self.thumbs.and_then(|id| self.rtc.channel(id)) else { return true };
        if ch.buffered_amount() > MAX_BUFFERED {
            return false;
        }
        !matches!(ch.write(true, data), Ok(false))
    }

    pub fn send_control(&mut self, frame: &wb_proto::ControlFrame) {
        if let Some(id) = self.control {
            if let Some(mut ch) = self.rtc.channel(id) {
                let _ = ch.write(false, frame.encode().as_bytes());
            }
        }
    }
}
