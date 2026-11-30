//! Signaling: one outbound TLS WebSocket to the cloud hub (subprotocol
//! `whitebox.v1`, frames from `wb-proto`), on its own thread so network/TLS
//! stalls never touch the media loop. Messages to the media loop go over a
//! channel plus a wake pipe the loop polls.
use std::io::{ErrorKind, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::Message;
use wb_proto::{CameraEvent, ErrorCode, HubFrame, HubMsg, Role};

#[derive(Debug)]
pub enum ToMedia {
    Offer { from: String, session: String, sdp: String },
    Hangup { session: String },
}

#[derive(Debug)]
pub enum FromMedia {
    Answer { to: String, session: String, sdp: String },
    Error { to: String, session: String, code: ErrorCode, message: String },
    /// Broadcast to every viewer.
    Event(CameraEvent),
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

pub fn spawn(server: &str, token: String, capabilities: Vec<String>) -> std::io::Result<Signaling> {
    let (to_media_tx, to_media_rx) = mpsc::channel();
    let (from_media_tx, from_media_rx) = mpsc::channel();
    let (wake_rx, wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    let url = format!(
        "{}/api/ws",
        server.trim_end_matches('/').replacen("https://", "wss://", 1).replacen("http://", "ws://", 1)
    );
    thread::Builder::new().name("signaling".into()).spawn(move || {
        let mut s = Worker {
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
                let frame = match self.from_media.try_recv() {
                    Ok(FromMedia::Answer { to, session, sdp }) => HubFrame::new(HubMsg::Answer { session, sdp }).to(to),
                    Ok(FromMedia::Error { to, session, code, message }) => {
                        HubFrame::new(HubMsg::Error { session: Some(session), code, message }).to(to)
                    }
                    Ok(FromMedia::Event(event)) => HubFrame::new(HubMsg::Event { event }).to("*"),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                };
                ws.send(Message::text(frame.encode())).map_err(|e| format!("send: {e}"))?;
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
                    self.handle(t.as_str());
                }
                Ok(Message::Close(_)) => return Ok(()),
                Ok(_) => last_rx = Instant::now(),
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(format!("read: {e}")),
            }
        }
    }

    fn handle(&mut self, text: &str) {
        let frame = match HubFrame::decode(text) {
            Ok(f) => f,
            Err(e) => return log::warn!("signaling: undecodable frame: {e}"),
        };
        if frame.v != wb_proto::VERSION {
            return log::warn!("signaling: ignoring v{} frame", frame.v);
        }
        let from = frame.from.unwrap_or_default();
        let msg = match frame.msg {
            HubMsg::Offer { session, sdp } => ToMedia::Offer { from, session, sdp },
            HubMsg::Hangup { session } => ToMedia::Hangup { session },
            HubMsg::Welcome { peer_id, server, build } => {
                log::info!("signaling: welcome from {server} as {peer_id} (build {})", build.as_deref().unwrap_or("?"));
                self.build = build;
                return;
            }
            HubMsg::Error { code, message, .. } => return log::warn!("signaling: hub error {code:?}: {message}"),
            HubMsg::Pong | HubMsg::Ping | HubMsg::Cameras { .. } => return,
            other => return log::debug!("signaling: ignoring {other:?}"),
        };
        if self.to_media.send(msg).is_ok() {
            let _ = (&self.wake).write(&[1]);
        }
    }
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
