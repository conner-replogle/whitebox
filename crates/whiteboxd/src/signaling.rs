//! Signaling: one outbound TLS WebSocket to the cloud hub (subprotocol
//! `whitebox.v2`, frames from `wb-proto`), on its own thread so network/TLS
//! stalls never touch the media loop. Messages to the media loop go over a
//! channel plus a wake pipe the loop polls.
//!
//! Everything between the camera and a device is a sealed box
//! (docs/security.md). This thread opens and seals them, so the P-256 work
//! (tens of ms on the camera's core) never stalls video. It also runs the
//! pairing and join policy (`wb_trust::Trust`, shared with the media loop for
//! the owner commands on the control channel), and decides which phones get
//! a push alert when motion starts (notify.rs).
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::Message;
use wb_os::PollFd;
use wb_proto::{CameraEvent, DetectClass, ErrorCode, HubFrame, HubMsg, PendingJoin, PushKind, PushNote, Role, SealedMsg};
use wb_trust::{Action, Incoming, Trust};

use crate::notify::Notify;

pub type SharedTrust = Arc<Mutex<Trust>>;

/// Signed in to the hub right now (welcomed, socket up). Setup reads it to
/// say whether the camera reached the server.
pub static ONLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The largest hub frame we accept. Sealed SDP is a few KiB; anything near
/// this is hostile (a guest's box is relayed as is), and holding several
/// copies of a huge one would exhaust the camera's memory.
const MAX_FRAME: usize = 256 * 1024;

/// Boxes from senders that aren't paired devices (guests asking to join or
/// claiming the camera) cost the camera an ECDH to open and more to answer.
/// A token bucket bounds that work: a burst of `GUEST_BURST`, then one box
/// every `GUEST_REFILL`. A real join or claim needs one or two.
const GUEST_BURST: f64 = 6.0;
const GUEST_REFILL: Duration = Duration::from_secs(2);
/// The same for boxes the hub says come from paired devices. The hub stamps
/// `from`, and a hostile hub could stamp a paired id on junk to make us open
/// it; this bounds that too. Phones send an offer and a hangup per view, far
/// below it.
const PAIRED_BURST: f64 = 20.0;
const PAIRED_REFILL: Duration = Duration::from_secs(1);

struct Bucket {
    tokens: f64,
    at: Instant,
    burst: f64,
    refill: Duration,
}

impl Bucket {
    fn new(burst: f64, refill: Duration) -> Self {
        Self { tokens: burst, at: Instant::now(), burst, refill }
    }

    fn take(&mut self) -> bool {
        let now = Instant::now();
        let refill = now.duration_since(self.at).as_secs_f64() / self.refill.as_secs_f64();
        self.tokens = (self.tokens + refill).min(self.burst);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
pub enum ToMedia {
    /// From an authenticated, registered device.
    Offer { device: String, session: String, sdp: String, standby: bool },
    Hangup { device: String, session: String },
    /// Tell owners on an open control channel.
    JoinRequested(PendingJoin),
    /// End this device's sessions.
    Revoked(String),
    /// Paired device registry changed (claim/approve/revoke): refresh cloud keyring.
    DevicesPublished,
}

#[derive(Debug)]
pub enum FromMedia {
    Answer { device: String, session: String, sdp: String },
    Error { device: String, session: String, code: ErrorCode, message: String },
    /// To every paired device.
    Event(CameraEvent),
    /// Results of an owner command on the control channel (`Revoked` and
    /// `JoinRequested` already handled by the media loop).
    Actions(Vec<Action>),
    /// The picture for the alerts about the motion that started at `at_ms`
    /// (`None`: there won't be one). Alerts wait for it, briefly.
    AlertImage { at_ms: u64, jpeg: Option<Vec<u8>>, labels: Vec<DetectClass> },
    /// Object classes confirmed during the motion event that started at `at_ms`.
    Detected { at_ms: u64, labels: Vec<DetectClass> },
}

/// Alerts held back for their picture: the media loop takes it a moment
/// after motion starts (so whatever moved is in view).
struct PendingAlert {
    at_ms: u64,
    due: Vec<(String, crate::notify::Entry)>,
    labels: Vec<DetectClass>,
    deadline: Instant,
}

/// Alerts go out without a picture if none came by then (also covers waiting
/// for on-camera object classification of the alert frame).
const ALERT_IMAGE_WAIT: Duration = Duration::from_secs(5);

fn merge_labels(dst: &mut Vec<DetectClass>, src: &[DetectClass]) {
    for &c in src {
        if c != DetectClass::Unknown && !dst.contains(&c) {
            dst.push(c);
        }
    }
    dst.sort();
}

/// The media loop's end of signaling.
pub struct Signaling {
    pub rx: Receiver<ToMedia>,
    tx: Sender<FromMedia>,
    wake: UnixStream,
    /// Signals the signaling thread's poll() immediately on outbound messages.
    sig_wake: UnixStream,
}

impl Signaling {
    /// Queue a message for the signaling thread and wake its poll() immediately
    /// (zero 100 ms read-timeout delay on SDP answers and alerts).
    pub fn send(&self, msg: FromMedia) {
        if self.tx.send(msg).is_ok() {
            self.wake();
        }
    }

    /// Wake the signaling thread's poll() (e.g. after `Trust` state changed on
    /// the media loop: a new invite or setup code).
    pub fn wake(&self) {
        let _ = (&self.sig_wake).write(&[1]);
    }

    /// Poll this for readability; then call [`Signaling::drain_wake`].
    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    pub fn drain_wake(&self) {
        let mut buf = [0u8; 64];
        while let Ok(n) = Read::read(&mut &self.wake, &mut buf) {
            if n == 0 {
                break;
            }
        }
    }
}

pub fn spawn(server: &str, token: Option<String>, capabilities: Vec<String>, trust: SharedTrust, notify: PathBuf) -> std::io::Result<Signaling> {
    let (to_media_tx, to_media_rx) = mpsc::channel();
    let (from_media_tx, from_media_rx) = mpsc::channel();
    let (wake_rx, wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    let (sig_wake_rx, sig_wake_tx) = UnixStream::pair()?;
    sig_wake_rx.set_nonblocking(true)?;
    sig_wake_tx.set_nonblocking(true)?;
    let url = format!(
        "{}/api/ws",
        server.trim_end_matches('/').replacen("https://", "wss://", 1).replacen("http://", "ws://", 1)
    );
    thread::Builder::new().name("signaling".into()).spawn(move || {
        wb_os::set_thread_nice(5);
        let mut s = Worker {
            trust,
            url,
            tls: tls_config(),
            build: None,
            token,
            capabilities,
            to_media: to_media_tx,
            from_media: from_media_rx,
            wake: wake_tx,
            sig_wake: sig_wake_rx,
            guests: Bucket::new(GUEST_BURST, GUEST_REFILL),
            paired: Bucket::new(PAIRED_BURST, PAIRED_REFILL),
            guests_open: None,
            notify: Notify::load(Some(notify)),
            pending_presence: BTreeMap::new(),
            pending_alert: None,
        };
        s.run();
    })?;
    Ok(Signaling { rx: to_media_rx, tx: from_media_tx, wake: wake_rx, sig_wake: sig_wake_tx })
}

struct Worker {
    trust: SharedTrust,
    url: String,
    tls: Arc<rustls::ClientConfig>,
    /// `welcome.build` of the current socket (for logs).
    build: Option<String>,
    /// Legacy bearer token; `None`: a fresh identity-signed token per connect.
    token: Option<String>,
    capabilities: Vec<String>,
    to_media: Sender<ToMedia>,
    from_media: Receiver<FromMedia>,
    wake: UnixStream,
    sig_wake: UnixStream,
    /// Budget for boxes from senders that aren't paired devices.
    guests: Bucket,
    /// Budget for boxes from (what the hub says are) paired devices.
    paired: Bucket,
    /// What the hub was last told about guests (`None`: nothing yet on this socket).
    guests_open: Option<bool>,
    /// Phones' push settings and presence.
    notify: Notify,
    /// Presence blobs that arrived before we learned a device's push key (replayed on `on_notify`).
    pending_presence: BTreeMap<String, String>,
    pending_alert: Option<PendingAlert>,
}

type Ws = tungstenite::WebSocket<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>;

impl Worker {
    fn run(&mut self) {
        // Wait for NTP (/run/sync_success) before hammering DNS/TLS on boot:
        // without real time, TLS cert checks and relay timestamp auth fail and
        // would push reconnect backoff up to 30 s right as Wi-Fi comes up.
        let sync_file = std::path::Path::new("/run/sync_success");
        if !sync_file.exists() {
            log::info!("signaling: waiting for network time (/run/sync_success)");
            let deadline = Instant::now() + Duration::from_secs(180);
            while !sync_file.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_secs(1));
            }
            if sync_file.exists() {
                log::info!("signaling: clock synced; connecting");
            } else {
                log::warn!("signaling: clock still unsynced after 180 s; trying anyway");
            }
        }
        let mut backoff = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            match self.connect().and_then(|ws| self.session(ws)) {
                Ok(()) => log::warn!("signaling: hub closed the connection"),
                Err(e) => log::warn!("signaling: {e}"),
            }
            ONLINE.store(false, std::sync::atomic::Ordering::Relaxed);
            if started.elapsed() > Duration::from_secs(60) {
                backoff = Duration::from_secs(1);
            }
            log::info!("signaling: reconnecting in {backoff:?}");
            if self.sleep_or_wake(backoff) {
                log::info!("signaling: woken for setup; reconnecting now");
                backoff = Duration::from_secs(1);
                continue;
            }
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }

    /// Sleep up to `dur`, waking early if `sig_wake` fires while a setup code
    /// is pending (so a 30 s offline backoff never stalls pairing).
    fn sleep_or_wake(&self, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        let wake_fd = self.sig_wake.as_raw_fd();
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return false;
            }
            let mut fds = [PollFd::new(wake_fd)];
            let ms = rem.as_millis().min(i32::MAX as u128) as i32;
            if wb_os::poll_readable(&mut fds, ms).is_ok() && fds[0].readable {
                self.drain_sig_wake();
                if self.trust().setup_pending() {
                    return true;
                }
            }
        }
    }

    fn connect(&self) -> Result<Ws, String> {
        let mut req = self.url.as_str().into_client_request().map_err(|e| format!("url: {e}"))?;
        let host = req.uri().host().ok_or("url: no host")?.to_string();
        let port = req.uri().port_u16().unwrap_or(443);
        let h = req.headers_mut();
        let auth = match &self.token {
            Some(t) => format!("Bearer {t}"),
            None => format!("WhiteboxCamera {}", wb_trust::hubauth::make_camera_token(&self.trust().identity(), wb_media::now_ms())),
        };
        h.insert("Authorization", auth.parse().map_err(|_| "bad token header")?);
        h.insert("Sec-WebSocket-Protocol", wb_proto::SUBPROTOCOL.parse().expect("static header"));

        let addrs: Vec<_> = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| format!("resolve {host}:{port}: {e}"))?
            .collect();
        let mut last_err = None;
        let mut connected = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
                Ok(s) => {
                    connected = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = connected.ok_or_else(|| format!("connect {host}:{port}: {}", last_err.map(|e| e.to_string()).unwrap_or_else(|| "no addresses".into())))?;
        tcp.set_nodelay(true).ok();
        tcp.set_read_timeout(Some(Duration::from_secs(15))).ok();
        tcp.set_write_timeout(Some(Duration::from_secs(10))).ok();
        let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| format!("tls name: {e}"))?;
        let conn = rustls::ClientConnection::new(self.tls.clone(), name).map_err(|e| format!("tls: {e}"))?;
        let config = tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME))
            .max_frame_size(Some(MAX_FRAME));
        let (mut ws, resp) = tungstenite::client::client_with_config(req, rustls::StreamOwned::new(conn, tcp), Some(config))
            .map_err(|e| format!("websocket: {e}"))?;
        log::info!("signaling: connected to {} ({})", self.url, resp.status());
        let hello = HubFrame::new(HubMsg::Hello {
            role: Role::Camera,
            client: format!("whiteboxd/{}", env!("CARGO_PKG_VERSION")),
            capabilities: self.capabilities.clone(),
        });
        ws.send(Message::text(hello.encode())).map_err(|e| format!("hello: {e}"))?;
        Ok(ws)
    }

    /// Send a WebSocket text message in blocking mode (with write timeout),
    /// then restore non-blocking mode for the event-driven poll loop.
    fn send_text(ws: &mut Ws, text: String) -> Result<(), String> {
        let _ = ws.get_ref().sock.set_nonblocking(false);
        let r = ws.send(Message::text(text)).map_err(|e| format!("send: {e}"));
        let _ = ws.get_ref().sock.set_nonblocking(true);
        r
    }

    fn drain_sig_wake(&self) {
        let mut buf = [0u8; 64];
        while let Ok(n) = Read::read(&mut &self.sig_wake, &mut buf) {
            if n == 0 {
                break;
            }
        }
    }

    fn session(&mut self, mut ws: Ws) -> Result<(), String> {
        // Liveness: a server restart (e.g. a Worker deploy) can leave this TCP
        // connection half-open with no close frame. Ping every 20 s (answered
        // at the edge by the hub's auto-response) and reconnect if nothing at
        // all has arrived for 45 s.
        const PING_EVERY: Duration = Duration::from_secs(20);
        const DEAD_AFTER: Duration = Duration::from_secs(45);
        // Deep ping: carries an id, so the edge auto-response doesn't match it
        // and it wakes the hub object. After a deploy that wake-up is when an
        // old-version object notices it was superseded and closes our socket
        // (1012), so we reconnect to the new version. No answer at all within
        // DEEP_TIMEOUT also means reconnect.
        const DEEP_EVERY: Duration = Duration::from_secs(60);
        const DEEP_TIMEOUT: Duration = Duration::from_secs(15);
        const GUEST_CHECK_EVERY: Duration = Duration::from_secs(5);
        ws.get_ref().sock.set_nonblocking(true).map_err(|e| format!("nonblocking: {e}"))?;
        let tcp_fd = ws.get_ref().sock.as_raw_fd();
        let wake_fd = self.sig_wake.as_raw_fd();
        let mut last_ping = Instant::now();
        let mut last_rx = Instant::now();
        let mut last_deep = Instant::now();
        let mut deep_id: u32 = 0;
        let mut deep_pending: Option<(u32, Instant)> = None;
        let mut last_announce = Instant::now();
        self.build = None;
        self.guests_open = None;
        loop {
            // Tell the hub when guests become (un)welcome, so it can turn
            // strangers away before their boxes reach us.
            let (open, setup_pending) = {
                let mut t = self.trust();
                (t.accepting_guests(wb_media::now_ms()), t.setup_pending())
            };
            if self.guests_open != Some(open) {
                Self::send_text(&mut ws, HubFrame::new(HubMsg::Guests { open }).encode())?;
                self.guests_open = Some(open);
            }
            // After reading a setup code: hello at its rendezvous until the phone claims us.
            if setup_pending && last_announce.elapsed() >= Duration::from_secs(2) {
                last_announce = Instant::now();
                let hello = self.trust().setup_hello();
                if let Some((to, hello)) = hello {
                    let f = HubFrame::new(HubMsg::SetupHello { hello }).to(to);
                    Self::send_text(&mut ws, f.encode())?;
                }
            }
            loop {
                let actions = match self.from_media.try_recv() {
                    Ok(FromMedia::Answer { device, session, sdp }) => vec![self.to_device(&device, SealedMsg::Answer { session, sdp })],
                    Ok(FromMedia::Error { device, session, code, message }) => {
                        vec![self.to_device(&device, SealedMsg::Error { session: Some(session), code, message })]
                    }
                    Ok(FromMedia::Event(event)) => {
                        let ids: Vec<String> = self.trust().hub_devices().into_iter().map(|d| d.id).collect();
                        if let CameraEvent::MotionStarted { at_ms } = event {
                            // An earlier alert still waiting for its picture goes now.
                            if let Some(old) = self.pending_alert.take() {
                                self.send_alerts(&mut ws, old, None)?;
                            }
                            self.pending_alert = self.alerts_due(&ids, at_ms);
                        }
                        ids.iter().map(|id| self.to_device(id, SealedMsg::Event { event: event.clone() })).collect()
                    }
                    Ok(FromMedia::AlertImage { at_ms, jpeg, labels }) => {
                        if let Some(mut p) = self.pending_alert.take_if(|p| p.at_ms == at_ms) {
                            merge_labels(&mut p.labels, &labels);
                            self.send_alerts(&mut ws, p, jpeg)?;
                        }
                        vec![]
                    }
                    Ok(FromMedia::Detected { at_ms, labels }) => {
                        let ids: Vec<String> = self.trust().hub_devices().into_iter().map(|d| d.id).collect();
                        if let Some(p) = self.pending_alert.as_mut().filter(|p| p.at_ms == at_ms) {
                            merge_labels(&mut p.labels, &labels);
                        }
                        let due = self.notify.detected(Instant::now(), &labels, |id| ids.iter().any(|p| p == id));
                        if due.is_empty() {
                            if self.notify.anyone_home(&|id: &str| ids.iter().any(|p| p == id)) {
                                log::info!("notify: someone is home; no alerts for {:?}", labels);
                            }
                        } else {
                            if let Some(p) = self.pending_alert.as_mut().filter(|p| p.at_ms == at_ms) {
                                p.due.extend(due);
                            } else {
                                if let Some(old) = self.pending_alert.take() {
                                    self.send_alerts(&mut ws, old, None)?;
                                }
                                self.pending_alert = Some(PendingAlert {
                                    at_ms,
                                    due,
                                    labels,
                                    deadline: Instant::now() + ALERT_IMAGE_WAIT,
                                });
                            }
                        }
                        vec![]
                    }
                    Ok(FromMedia::Actions(a)) => a,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                };
                for a in actions {
                    self.act(&mut ws, a)?;
                }
            }
            let now = Instant::now();
            if let Some(p) = self.pending_alert.take_if(|p| now >= p.deadline) {
                log::info!("notify: no picture in time; alerting without one");
                self.send_alerts(&mut ws, p, None)?;
            }
            if now.duration_since(last_rx) > DEAD_AFTER {
                return Err(format!("no traffic from the hub for {:?}; reconnecting", now.duration_since(last_rx)));
            }
            if let Some((_, sent)) = deep_pending {
                if now.duration_since(sent) > DEEP_TIMEOUT {
                    return Err("hub object stopped answering (orphaned socket?); reconnecting".into());
                }
            } else if now.duration_since(last_deep) >= DEEP_EVERY {
                deep_id = deep_id.wrapping_add(1);
                let mut f = HubFrame::new(HubMsg::Ping);
                f.id = Some(deep_id);
                Self::send_text(&mut ws, f.encode()).map_err(|e| format!("deep {e}"))?;
                deep_pending = Some((deep_id, now));
                last_deep = now;
            }
            if now.duration_since(last_ping) >= PING_EVERY {
                // Exact text: the hub answers it at the edge without waking.
                Self::send_text(&mut ws, wb_proto::PING_TEXT.to_string()).map_err(|e| format!("ping {e}"))?;
                last_ping = now;
            }
            // Drain every frame already buffered in TLS/WebSocket or the kernel socket
            // before sleeping in poll().
            loop {
                match ws.read() {
                    Ok(Message::Text(t)) => {
                        last_rx = Instant::now();
                        if let (Some((want, _)), Ok(f)) = (deep_pending, HubFrame::decode(t.as_str())) {
                            if f.msg == HubMsg::Pong && f.id == Some(want) {
                                deep_pending = None;
                                continue;
                            }
                        }
                        for a in self.handle(t.as_str()) {
                            self.act(&mut ws, a)?;
                        }
                    }
                    Ok(Message::Close(_)) => return Ok(()),
                    Ok(_) => last_rx = Instant::now(),
                    Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
                    Err(e) => return Err(format!("read: {e}")),
                }
            }
            // Compute the earliest timer deadline so poll() sleeps cleanly at 0% CPU
            // while still waking instantly on TCP data or an outbound message.
            let now = Instant::now();
            let mut wake_at = (last_ping + PING_EVERY)
                .min(last_rx + DEAD_AFTER)
                .min(deep_pending.map(|(_, s)| s + DEEP_TIMEOUT).unwrap_or(last_deep + DEEP_EVERY));
            if let Some(p) = &self.pending_alert {
                wake_at = wake_at.min(p.deadline);
            }
            if setup_pending {
                wake_at = wake_at.min(last_announce + Duration::from_secs(2));
            } else if open {
                wake_at = wake_at.min(now + GUEST_CHECK_EVERY);
            }
            let wait_dur = wake_at.saturating_duration_since(now);
            let wait_ms = if wait_dur.is_zero() { 0 } else { wait_dur.as_millis().clamp(1, 20_000) as i32 };
            let mut fds = [PollFd::new(tcp_fd), PollFd::new(wake_fd)];
            wb_os::poll_readable(&mut fds, wait_ms).map_err(|e| format!("poll: {e}"))?;
            if fds[1].readable {
                self.drain_sig_wake();
            }
        }
    }

    /// Motion started: the phones that want an alert now (they wait for the picture).
    fn alerts_due(&mut self, paired: &[String], at_ms: u64) -> Option<PendingAlert> {
        let due = self.notify.motion(Instant::now(), |id| paired.iter().any(|p| p == id));
        if due.is_empty() {
            if self.notify.anyone_home(&|id: &str| paired.iter().any(|p| p == id)) {
                log::info!("notify: someone is home; no alerts");
            }
            return None;
        }
        Some(PendingAlert { at_ms, due, labels: Vec::new(), deadline: Instant::now() + ALERT_IMAGE_WAIT })
    }

    fn send_alerts(&mut self, ws: &mut Ws, p: PendingAlert, jpeg: Option<Vec<u8>>) -> Result<(), String> {
        for f in self.alert_frames(p, jpeg) {
            Self::send_text(ws, f.encode())?;
        }
        Ok(())
    }

    /// Push frames for `p`'s phones, after the sealed picture for the relay
    /// (if there is one and any of them wants pictures).
    fn alert_frames(&mut self, p: PendingAlert, jpeg: Option<Vec<u8>>) -> Vec<HubFrame> {
        let (camera, name) = {
            let t = self.trust();
            let info = t.camera_info();
            (info.id, info.name)
        };
        let mut frames = Vec::new();
        let img = match jpeg.filter(|_| p.due.iter().any(|(_, e)| e.settings.images)) {
            Some(jpeg) => match wb_trust::push::seal_alert_image(&camera, p.at_ms, &jpeg) {
                Ok((r, blob)) => {
                    frames.push(HubFrame::new(HubMsg::AlertImage { image: r.id.clone(), blob: wb_trust::b64u(&blob) }));
                    Some(r)
                }
                Err(e) => {
                    log::warn!("notify: picture ({} bytes): {e}", jpeg.len());
                    None
                }
            },
            None => None,
        };
        for (device, e) in p.due {
            let img = img.clone().filter(|_| e.settings.images);
            let with = if img.is_some() { " with a picture" } else { "" };
            let note = PushNote {
                camera: camera.clone(),
                name: name.clone(),
                kind: PushKind::Motion,
                at_ms: p.at_ms,
                img,
                labels: p.labels.clone(),
            };
            match wb_trust::push::seal_note(&e.settings.key, &note) {
                Ok(payload) => {
                    if p.labels.is_empty() {
                        log::info!("notify: alerting {device}{with}");
                    } else {
                        log::info!("notify: alerting {device}{with} ({:?})", p.labels);
                    }
                    frames.push(
                        HubFrame::new(HubMsg::Push { token: e.settings.token, env: e.settings.env, camera: camera.clone(), payload }).to(device),
                    )
                }
                Err(err) => log::warn!("notify: sealing for {device}: {err}"),
            }
        }
        frames
    }

    /// Alert settings from a paired device.
    fn on_notify(&mut self, device: &str, settings: wb_proto::NotifySettings) {
        match crate::notify::check(&settings) {
            Ok(()) => {
                log::info!("notify: {device}: {:?}{}", settings.mode, if settings.token.is_empty() { " (no token)" } else { "" });
                self.notify.set(device, settings);
                if let Some(blob) = self.pending_presence.remove(device) {
                    match self.notify.presence(device, &blob) {
                        Ok(Some(home)) => log::info!("notify: {device} is {} (replayed)", if home { "home" } else { "away" }),
                        Ok(None) => {}
                        Err(e) => log::warn!("notify: replayed presence from {device} refused: {e}"),
                    }
                }
            }
            Err(why) => log::warn!("notify: {device}: refusing settings: {why}"),
        }
    }

    fn trust(&self) -> std::sync::MutexGuard<'_, Trust> {
        self.trust.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A sealed message for a registered device (dropped if it isn't one).
    fn to_device(&self, device: &str, msg: SealedMsg) -> Action {
        let t = self.trust();
        let kem = t.device(device).and_then(|d| wb_trust::from_b64u(&d.kem_pub).ok()).unwrap_or_default();
        Action::Send { hub_id: device.to_string(), to_id: device.to_string(), to_kem_pub: kem, msg }
    }

    fn to_media(&self, msg: ToMedia) {
        if self.to_media.send(msg).is_ok() {
            let _ = (&self.wake).write(&[1]);
        }
    }

    /// Carry out one trust action on the hub socket.
    fn act(&mut self, ws: &mut Ws, action: Action) -> Result<(), String> {
        let frame = match action {
            Action::Send { hub_id, to_id, to_kem_pub, msg } => {
                if to_kem_pub.is_empty() {
                    log::warn!("signaling: no key for {to_id}; dropping {}", kind(&msg));
                    return Ok(());
                }
                // Seal without holding the Trust lock (the media loop takes it too).
                let identity = self.trust().identity();
                let sealed = wb_trust::sealed::seal_msg(&identity, &to_id, &to_kem_pub, msg, wb_media::now_ms());
                match sealed {
                    Ok(m) => HubFrame::new(m).to(hub_id),
                    Err(e) => {
                        log::warn!("signaling: sealing for {to_id}: {e}");
                        return Ok(());
                    }
                }
            }
            Action::Publish(devices) => {
                self.to_media(ToMedia::DevicesPublished);
                HubFrame::new(HubMsg::Devices { devices })
            }
            Action::JoinRequested(r) => {
                self.to_media(ToMedia::JoinRequested(r));
                return Ok(());
            }
            Action::Revoked(id) => {
                let paired: Vec<String> = self.trust().hub_devices().into_iter().map(|d| d.id).collect();
                self.notify.retain(|d| d != id && paired.iter().any(|p| p == d));
                self.pending_presence.remove(&id);
                self.to_media(ToMedia::Revoked(id));
                return Ok(());
            }
        };
        Self::send_text(ws, frame.encode())
    }

    fn handle(&mut self, text: &str) -> Vec<Action> {
        let frame = match HubFrame::decode(text) {
            Ok(f) => f,
            Err(e) => {
                log::warn!("signaling: undecodable frame: {e}");
                return vec![];
            }
        };
        if frame.v != wb_proto::VERSION {
            log::warn!("signaling: ignoring v{} frame", frame.v);
            return vec![];
        }
        let from = frame.from.unwrap_or_default();
        match frame.msg {
            HubMsg::Sealed { enc, ct } => {
                let t = Instant::now();
                let (paired, accepting, identity) = {
                    let mut t = self.trust();
                    (t.device(&from).is_some(), t.accepting_guests(wb_media::now_ms()), t.identity())
                };
                // The hub stamps `from`: a paired device's socket is its key id.
                // Anything else is a guest (or a spoof the signature check
                // will refuse anyway): open it only if we expect one, and
                // within the guest budget.
                if paired {
                    if !self.paired.take() {
                        log::warn!("signaling: dropping a box from {from}: too many from paired devices");
                        return vec![];
                    }
                } else {
                    if !accepting {
                        log::debug!("signaling: dropping a box from {from}: not expecting a guest");
                        return vec![];
                    }
                    if !self.guests.take() {
                        log::warn!("signaling: dropping a box from {from}: too many from guests");
                        return vec![];
                    }
                }
                // Decrypt outside the lock: it is the slow part.
                let incoming = wb_trust::sealed::open_msg(&identity, &enc, &ct)
                    .and_then(|(opened, body)| self.trust().receive_opened(&from, opened, body, wb_media::now_ms()));
                log::debug!("signaling: sealed box from {from} opened in {:?}", t.elapsed());
                match incoming {
                    Ok(Incoming::Device { device_id, msg }) => match msg {
                        SealedMsg::Offer { session, sdp, standby } => self.to_media(ToMedia::Offer { device: device_id, session, sdp, standby }),
                        SealedMsg::Hangup { session } => self.to_media(ToMedia::Hangup { device: device_id, session }),
                        SealedMsg::Notify { settings } => self.on_notify(&device_id, settings),
                        other => log::debug!("signaling: ignoring {} from {device_id}", kind(&other)),
                    },
                    Ok(Incoming::Handled(actions)) => return actions,
                    Err(e) => log::warn!("signaling: sealed box from {from} refused: {e}"),
                }
            }
            HubMsg::Welcome { peer_id, server, build } => {
                log::info!("signaling: welcome from {server} as {peer_id} (build {})", build.as_deref().unwrap_or("?"));
                self.build = build;
                ONLINE.store(true, std::sync::atomic::Ordering::Relaxed);
                let mut t = self.trust();
                t.set_hub_id(peer_id);
                // The hub keeps the registry, but this may be a new deployment.
                return vec![Action::Publish(t.hub_devices())];
            }
            HubMsg::Error { code, message, .. } => log::warn!("signaling: hub error {code:?}: {message}"),
            HubMsg::Presence { device, blob } => {
                // Only from paired devices; the blob itself is authenticated.
                if self.trust().device(&device).is_none() {
                    return vec![];
                }
                match self.notify.presence(&device, &blob) {
                    Ok(Some(home)) => log::info!("notify: {device} is {}", if home { "home" } else { "away" }),
                    Ok(None) => log::debug!("notify: presence from {device} unchanged/stale"),
                    Err(e) if e == "no push key from this device" => {
                        log::debug!("notify: buffering presence from {device} until push key arrives");
                        self.pending_presence.insert(device, blob);
                    }
                    Err(e) => log::warn!("notify: presence from {device} refused: {e}"),
                }
            }
            HubMsg::PushFailed { device, status, reason, gone } => {
                log::warn!("notify: push to {device} failed: {status} {reason}");
                if gone {
                    self.notify.token_gone(&device);
                }
            }
            HubMsg::Pong | HubMsg::Ping | HubMsg::Cameras { .. } => {}
            other => log::debug!("signaling: ignoring {other:?}"),
        }
        vec![]
    }
}

fn kind(m: &SealedMsg) -> String {
    serde_json::to_value(m).ok().and_then(|v| v.get("type").and_then(|t| t.as_str()).map(String::from)).unwrap_or_default()
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}
