//! Signaling: one outbound TLS WebSocket to the cloud hub (subprotocol
//! `whitebox.v2`, frames from `wb-proto`), on its own thread so network/TLS
//! stalls never touch the media loop. Messages to the media loop go over a
//! channel plus a wake pipe the loop polls.
//!
//! Everything between the camera and a device is a sealed box
//! (docs/security.md). This thread opens and seals them, so the P-256 work
//! (tens of ms on the camera's core) never stalls video. It also runs the
//! pairing and join policy (`wb_trust::Trust`, shared with the media loop for
//! the owner commands on the control channel).
use std::io::{ErrorKind, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::Message;
use wb_proto::{CameraEvent, ErrorCode, HubFrame, HubMsg, PendingJoin, Role, SealedMsg};
use wb_trust::{Action, Incoming, PairSecret, Trust};

/// Where `whiteboxd pair` finds the one-time pairing secret.
pub const PAIR_FILE: &str = "/run/whitebox/pair.json";
/// Written on `welcome`: the hub URL and our id there, for `whiteboxd pair`.
pub const HUB_FILE: &str = "/run/whitebox/hub.json";

pub type SharedTrust = Arc<Mutex<Trust>>;

#[derive(Debug)]
pub enum ToMedia {
    /// From an authenticated, registered device.
    Offer { device: String, session: String, sdp: String },
    Hangup { device: String, session: String },
    /// Tell owners on an open control channel.
    JoinRequested(PendingJoin),
    /// End this device's sessions.
    Revoked(String),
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
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct PairFile {
    pub secret: String,
    #[serde(default)]
    pub reset: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct HubFile {
    pub server: String,
    pub hub_id: String,
}

/// The media loop's end of signaling.
pub struct Signaling {
    pub rx: Receiver<ToMedia>,
    pub tx: Sender<FromMedia>,
    wake: UnixStream,
}

impl Signaling {
    /// Poll this for readability; then call [`Signaling::drain_wake`].
    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    pub fn drain_wake(&self) {
        let mut buf = [0u8; 64];
        while let Ok(n) = std::io::Read::read(&mut &self.wake, &mut buf) {
            if n == 0 {
                break;
            }
        }
    }
}

pub fn spawn(server: &str, token: String, capabilities: Vec<String>, trust: SharedTrust) -> std::io::Result<Signaling> {
    let (to_media_tx, to_media_rx) = mpsc::channel();
    let (from_media_tx, from_media_rx) = mpsc::channel();
    let (wake_rx, wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    let url = format!(
        "{}/api/ws",
        server.trim_end_matches('/').replacen("https://", "wss://", 1).replacen("http://", "ws://", 1)
    );
    let server_owned = server.trim_end_matches('/').to_string();
    thread::Builder::new().name("signaling".into()).spawn(move || {
        let mut s = Worker {
            server: server_owned,
            trust,
            url,
            tls: tls_config(),
            build: None,
            token,
            capabilities,
            to_media: to_media_tx,
            from_media: from_media_rx,
            wake: wake_tx,
        };
        s.run();
    })?;
    Ok(Signaling { rx: to_media_rx, tx: from_media_tx, wake: wake_rx })
}

struct Worker {
    /// The hub's https origin (for the pairing link).
    server: String,
    trust: SharedTrust,
    url: String,
    tls: Arc<rustls::ClientConfig>,
    /// `welcome.build` of the current socket (for logs).
    build: Option<String>,
    token: String,
    capabilities: Vec<String>,
    to_media: Sender<ToMedia>,
    from_media: Receiver<FromMedia>,
    wake: UnixStream,
}

type Ws = tungstenite::WebSocket<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>;

impl Worker {
    fn run(&mut self) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let started = Instant::now();
            match self.connect().and_then(|ws| self.session(ws)) {
                Ok(()) => log::warn!("signaling: hub closed the connection"),
                Err(e) => log::warn!("signaling: {e}"),
            }
            if started.elapsed() > Duration::from_secs(60) {
                backoff = Duration::from_secs(1);
            }
            log::info!("signaling: reconnecting in {backoff:?}");
            thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }

    fn connect(&self) -> Result<Ws, String> {
        let mut req = self.url.as_str().into_client_request().map_err(|e| format!("url: {e}"))?;
        let host = req.uri().host().ok_or("url: no host")?.to_string();
        let port = req.uri().port_u16().unwrap_or(443);
        let h = req.headers_mut();
        h.insert("Authorization", format!("Bearer {}", self.token).parse().map_err(|_| "bad token header")?);
        h.insert("Sec-WebSocket-Protocol", wb_proto::SUBPROTOCOL.parse().expect("static header"));

        let tcp = TcpStream::connect((host.as_str(), port)).map_err(|e| format!("connect {host}:{port}: {e}"))?;
        tcp.set_nodelay(true).ok();
        let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| format!("tls name: {e}"))?;
        let conn = rustls::ClientConnection::new(self.tls.clone(), name).map_err(|e| format!("tls: {e}"))?;
        let (mut ws, resp) = tungstenite::client::client(req, rustls::StreamOwned::new(conn, tcp))
            .map_err(|e| format!("websocket: {e}"))?;
        log::info!("signaling: connected to {} ({})", self.url, resp.status());
        // Short read timeout: lets one thread interleave reads with outbound sends.
        ws.get_ref().sock.set_read_timeout(Some(Duration::from_millis(100))).ok();
        let hello = HubFrame::new(HubMsg::Hello {
            role: Role::Camera,
            client: format!("whiteboxd/{}", env!("CARGO_PKG_VERSION")),
            capabilities: self.capabilities.clone(),
        });
        ws.send(Message::text(hello.encode())).map_err(|e| format!("hello: {e}"))?;
        Ok(ws)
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
        let mut last_ping = Instant::now();
        let mut last_rx = Instant::now();
        let mut last_deep = Instant::now();
        let mut deep_id: u32 = 0;
        let mut deep_pending: Option<(u32, Instant)> = None;
        self.build = None;
        loop {
            loop {
                let actions = match self.from_media.try_recv() {
                    Ok(FromMedia::Answer { device, session, sdp }) => vec![self.to_device(&device, SealedMsg::Answer { session, sdp })],
                    Ok(FromMedia::Error { device, session, code, message }) => {
                        vec![self.to_device(&device, SealedMsg::Error { session: Some(session), code, message })]
                    }
                    Ok(FromMedia::Event(event)) => {
                        let ids: Vec<String> = self.trust().hub_devices().into_iter().map(|d| d.id).collect();
                        ids.iter().map(|id| self.to_device(id, SealedMsg::Event { event: event.clone() })).collect()
                    }
                    Ok(FromMedia::Actions(a)) => a,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                };
                for a in actions {
                    self.act(&mut ws, a)?;
                }
            }
            if last_rx.elapsed() > DEAD_AFTER {
                return Err(format!("no traffic from the hub for {:?}; reconnecting", last_rx.elapsed()));
            }
            if let Some((_, sent)) = deep_pending {
                if sent.elapsed() > DEEP_TIMEOUT {
                    return Err("hub object stopped answering (orphaned socket?); reconnecting".into());
                }
            } else if last_deep.elapsed() > DEEP_EVERY {
                deep_id = deep_id.wrapping_add(1);
                let mut f = HubFrame::new(HubMsg::Ping);
                f.id = Some(deep_id);
                ws.send(Message::text(f.encode())).map_err(|e| format!("deep ping: {e}"))?;
                deep_pending = Some((deep_id, Instant::now()));
                last_deep = Instant::now();
            }
            if last_ping.elapsed() > PING_EVERY {
                // Exact text: the hub answers it at the edge without waking.
                ws.send(Message::text(wb_proto::PING_TEXT)).map_err(|e| format!("ping: {e}"))?;
                last_ping = Instant::now();
            }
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
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(format!("read: {e}")),
            }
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
                let sealed = wb_trust::sealed::seal_msg(self.trust().identity(), &to_id, &to_kem_pub, msg, wb_media::now_ms());
                match sealed {
                    Ok(m) => HubFrame::new(m).to(hub_id),
                    Err(e) => {
                        log::warn!("signaling: sealing for {to_id}: {e}");
                        return Ok(());
                    }
                }
            }
            Action::Publish(devices) => HubFrame::new(HubMsg::Devices { devices }),
            Action::JoinRequested(r) => {
                self.to_media(ToMedia::JoinRequested(r));
                return Ok(());
            }
            Action::Revoked(id) => {
                self.to_media(ToMedia::Revoked(id));
                return Ok(());
            }
            Action::ConsumePairSecret => {
                let _ = std::fs::remove_file(PAIR_FILE);
                return Ok(());
            }
        };
        ws.send(Message::text(frame.encode())).map_err(|e| format!("send: {e}"))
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
                let incoming = self.trust().receive(&from, &enc, &ct, wb_media::now_ms(), read_pair_secret);
                log::debug!("signaling: sealed box from {from} opened in {:?}", t.elapsed());
                match incoming {
                    Ok(Incoming::Device { device_id, msg }) => match msg {
                        SealedMsg::Offer { session, sdp } => self.to_media(ToMedia::Offer { device: device_id, session, sdp }),
                        SealedMsg::Hangup { session } => self.to_media(ToMedia::Hangup { device: device_id, session }),
                        other => log::debug!("signaling: ignoring {} from {device_id}", kind(&other)),
                    },
                    Ok(Incoming::Handled(actions)) => return actions,
                    Err(e) => log::warn!("signaling: sealed box from {from} refused: {e}"),
                }
            }
            HubMsg::Welcome { peer_id, server, build } => {
                log::info!("signaling: welcome from {server} as {peer_id} (build {})", build.as_deref().unwrap_or("?"));
                self.build = build;
                let mut t = self.trust();
                t.set_hub_id(peer_id.clone());
                let hub = HubFile { server: self.server.clone(), hub_id: peer_id };
                if let Err(e) = std::fs::create_dir_all("/run/whitebox")
                    .and_then(|_| std::fs::write(HUB_FILE, serde_json::to_vec(&hub).expect("serializes")))
                {
                    log::warn!("signaling: {HUB_FILE}: {e}");
                }
                // The hub forgets nothing across our reconnects, but may be a new deployment.
                return vec![Action::Publish(t.hub_devices())];
            }
            HubMsg::Error { code, message, .. } => log::warn!("signaling: hub error {code:?}: {message}"),
            HubMsg::Pong | HubMsg::Ping | HubMsg::Cameras { .. } => {}
            other => log::debug!("signaling: ignoring {other:?}"),
        }
        vec![]
    }
}

/// The pending pairing secret, if `whiteboxd pair` made one. Its age comes
/// from the file's mtime (camera clock).
fn read_pair_secret() -> Option<PairSecret> {
    let meta = std::fs::metadata(PAIR_FILE).ok()?;
    let f: PairFile = serde_json::from_slice(&std::fs::read(PAIR_FILE).ok()?).ok()?;
    let created_ms = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
    Some(PairSecret { secret: wb_trust::from_b64u(&f.secret).ok()?, created_ms, reset: f.reset })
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
