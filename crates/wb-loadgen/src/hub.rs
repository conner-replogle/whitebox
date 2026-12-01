//! The hub, as a device sees it: one `whitebox.v2` WebSocket per viewer
//! (device token, or guest while pairing), run on its own thread.
use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::Message;
use wb_proto::{HubFrame, HubMsg, Role};

type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

#[derive(Clone)]
pub struct Server {
    host: String,
    tls: Arc<rustls::ClientConfig>,
}

impl Server {
    /// `url` like `https://dash.whitebox.sh`.
    pub fn new(url: &str) -> Result<Self, String> {
        let host = url
            .strip_prefix("https://")
            .ok_or("server must be an https:// URL")?
            .trim_end_matches('/')
            .to_string();
        Ok(Self { host, tls: tls_config() })
    }

    fn connect(&self) -> Result<Tls, String> {
        let tcp = TcpStream::connect((self.host.as_str(), 443)).map_err(|e| format!("connect {}: {e}", self.host))?;
        tcp.set_nodelay(true).ok();
        let name = rustls::pki_types::ServerName::try_from(self.host.clone()).map_err(|e| format!("tls name: {e}"))?;
        let conn = rustls::ClientConnection::new(self.tls.clone(), name).map_err(|e| format!("tls: {e}"))?;
        Ok(rustls::StreamOwned::new(conn, tcp))
    }

    /// Open a hub WebSocket (as a paired device with a signed token, or as a
    /// guest when `token` is `None`) and run it on a thread.
    pub fn open(&self, camera: &str, token: Option<&str>, client: &str) -> Result<HubLink, String> {
        let guest = if token.is_none() { "&guest=1" } else { "" };
        let mut req = format!("wss://{}/api/ws?camera={camera}{guest}", self.host).into_client_request().map_err(|e| format!("url: {e}"))?;
        let h = req.headers_mut();
        if let Some(t) = token {
            h.insert("Authorization", format!("Whitebox {t}").parse().map_err(|_| "bad token")?);
        }
        h.insert("Sec-WebSocket-Protocol", wb_proto::SUBPROTOCOL.parse().expect("static header"));
        let (mut ws, _) = tungstenite::client::client(req, self.connect()?).map_err(|e| format!("websocket: {e}"))?;
        ws.get_ref().sock.set_read_timeout(Some(Duration::from_millis(20))).ok();
        let role = if token.is_some() { Role::Device } else { Role::Guest };
        let hello = HubFrame::new(HubMsg::Hello { role, client: client.to_string(), capabilities: vec![] });
        ws.send(Message::text(hello.encode())).map_err(|e| format!("hello: {e}"))?;

        let (to_hub, outbox) = mpsc::channel::<HubFrame>();
        let (inbox, from_hub) = mpsc::channel::<HubFrame>();
        thread::Builder::new()
            .name("hub".into())
            .spawn(move || {
                let mut last_ping = Instant::now();
                loop {
                    loop {
                        match outbox.try_recv() {
                            Ok(f) => {
                                if ws.send(Message::text(f.encode())).is_err() {
                                    return;
                                }
                            }
                            Err(TryRecvError::Empty) => break,
                            // The viewer is gone: close politely and stop.
                            Err(TryRecvError::Disconnected) => {
                                let _ = ws.close(None);
                                let _ = ws.flush();
                                return;
                            }
                        }
                    }
                    if last_ping.elapsed() > Duration::from_secs(20) {
                        let _ = ws.send(Message::text(wb_proto::PING_TEXT));
                        last_ping = Instant::now();
                    }
                    match ws.read() {
                        Ok(Message::Text(t)) => {
                            if let Ok(f) = HubFrame::decode(t.as_str()) {
                                if inbox.send(f).is_err() {
                                    return;
                                }
                            }
                        }
                        Ok(Message::Close(_)) => return,
                        Ok(_) => {}
                        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                        Err(_) => return,
                    }
                }
            })
            .map_err(|e| format!("spawn: {e}"))?;
        Ok(HubLink { tx: to_hub, rx: from_hub })
    }
}

/// One viewer's hub connection. Dropping it closes the socket.
pub struct HubLink {
    pub tx: Sender<HubFrame>,
    pub rx: Receiver<HubFrame>,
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
