//! Signaling: one outbound TLS WebSocket to the cloud hub, on its own thread
//! so network/TLS stalls can never touch the media loop. Messages to the
//! media loop go over a channel plus a wake pipe the loop polls.
//!
//! Wire format (through the hub, which routes by `to` and stamps `from`):
//!   browser → camera  {to: <camera>, data_type: "Offer",  data: {session, sdp}}
//!   camera  → browser {to: <viewer>, data_type: "Answer", data: {session, sdp}}
//!   camera  → browser {to: <viewer>, data_type: "Error",  data: {session, message}}
//!   browser → camera  {to: <camera>, data_type: "Hangup", data: {session}}
//! Non-trickle: offers and answers carry all candidates.
use std::io::{ErrorKind, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tungstenite::client::IntoClientRequest;
use tungstenite::Message;

#[derive(Debug)]
pub enum ToMedia {
    Offer {
        from: String,
        session: String,
        sdp: String,
    },
    Hangup {
        session: String,
    },
}

#[derive(Debug)]
pub enum FromMedia {
    Answer {
        to: String,
        session: String,
        sdp: String,
    },
    Error {
        to: String,
        session: String,
        message: String,
    },
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    #[serde(default)]
    to: String,
    #[serde(default)]
    from: String,
    data_type: String,
    #[serde(default)]
    data: serde_json::Value,
}

#[derive(Deserialize)]
struct OfferData {
    session: String,
    sdp: String,
}

#[derive(Deserialize)]
struct HangupData {
    session: String,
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

pub fn spawn(server: &str, token: String) -> std::io::Result<Signaling> {
    let (to_media_tx, to_media_rx) = mpsc::channel();
    let (from_media_tx, from_media_rx) = mpsc::channel();
    let (wake_rx, wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    let url = format!(
        "{}/api/ws",
        server
            .trim_end_matches('/')
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1)
    );
    thread::Builder::new()
        .name("signaling".into())
        .spawn(move || {
            let mut s = Worker {
                url,
                token,
                to_media: to_media_tx,
                from_media: from_media_rx,
                wake: wake_tx,
            };
            s.run();
        })?;
    Ok(Signaling {
        rx: to_media_rx,
        tx: from_media_tx,
        wake: wake_rx,
    })
}

struct Worker {
    url: String,
    token: String,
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
        let mut req = self
            .url
            .as_str()
            .into_client_request()
            .map_err(|e| format!("url: {e}"))?;
        let host = req.uri().host().ok_or("url: no host")?.to_string();
        let port = req.uri().port_u16().unwrap_or(443);
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", self.token)
                .parse()
                .map_err(|_| "bad token header".to_string())?,
        );

        let tcp = TcpStream::connect((host.as_str(), port))
            .map_err(|e| format!("connect {host}:{port}: {e}"))?;
        tcp.set_nodelay(true).ok();
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("tls: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|e| format!("tls name: {e}"))?;
        let conn =
            rustls::ClientConnection::new(Arc::new(cfg), name).map_err(|e| format!("tls: {e}"))?;
        let tls = rustls::StreamOwned::new(conn, tcp);
        let (ws, resp) =
            tungstenite::client::client(req, tls).map_err(|e| format!("websocket: {e}"))?;
        log::info!("signaling: connected to {} ({})", self.url, resp.status());
        // Short read timeout: lets one thread interleave reads with outbound sends.
        ws.get_ref()
            .sock
            .set_read_timeout(Some(Duration::from_millis(100)))
            .ok();
        Ok(ws)
    }

    fn session(&mut self, mut ws: Ws) -> Result<(), String> {
        let mut last_ping = Instant::now();
        loop {
            // Outbound: answers/errors from the media loop.
            loop {
                match self.from_media.try_recv() {
                    Ok(msg) => {
                        let env = match msg {
                            FromMedia::Answer { to, session, sdp } => Envelope {
                                to,
                                from: String::new(),
                                data_type: "Answer".into(),
                                data: serde_json::json!({ "session": session, "sdp": sdp }),
                            },
                            FromMedia::Error {
                                to,
                                session,
                                message,
                            } => Envelope {
                                to,
                                from: String::new(),
                                data_type: "Error".into(),
                                data: serde_json::json!({ "session": session, "message": message }),
                            },
                        };
                        let text = serde_json::to_string(&env).map_err(|e| e.to_string())?;
                        ws.send(Message::text(text))
                            .map_err(|e| format!("send: {e}"))?;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            if last_ping.elapsed() > Duration::from_secs(30) {
                let ping = r#"{"to":"server","data_type":"Ping","data":{}}"#;
                ws.send(Message::text(ping))
                    .map_err(|e| format!("ping: {e}"))?;
                last_ping = Instant::now();
            }
            match ws.read() {
                Ok(Message::Text(t)) => self.handle(t.as_str()),
                Ok(Message::Close(_)) => return Ok(()),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(format!("read: {e}")),
            }
        }
    }

    fn handle(&self, text: &str) {
        let Ok(env) = serde_json::from_str::<Envelope>(text) else {
            log::debug!("signaling: bad message");
            return;
        };
        let msg = match env.data_type.as_str() {
            "Offer" => match serde_json::from_value::<OfferData>(env.data) {
                Ok(o) => ToMedia::Offer {
                    from: env.from,
                    session: o.session,
                    sdp: o.sdp,
                },
                Err(e) => return log::warn!("signaling: bad offer: {e}"),
            },
            "Hangup" => match serde_json::from_value::<HangupData>(env.data) {
                Ok(h) => ToMedia::Hangup { session: h.session },
                Err(_) => return,
            },
            "Pong" | "CameraList" => return,
            other => return log::debug!("signaling: ignoring {other}"),
        };
        if self.to_media.send(msg).is_ok() {
            let _ = (&self.wake).write(&[1]);
        }
    }
}
