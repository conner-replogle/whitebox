//! The hub, as a viewer sees it: password login (session cookie) and one
//! `whitebox.v1` WebSocket per viewer, run on its own thread.
use std::io::{ErrorKind, Read, Write};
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

    /// `POST /api/login`; returns the `name=value` session cookie.
    pub fn login(&self, password: &str) -> Result<String, String> {
        let body = serde_json::json!({ "password": password }).to_string();
        let mut s = self.connect()?;
        write!(
            s,
            "POST /api/login HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nUser-Agent: wb-loadgen\r\nConnection: close\r\n\r\n{body}",
            self.host,
            body.len()
        )
        .map_err(|e| format!("login: {e}"))?;
        // Read just the headers (the server may close without TLS close_notify).
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(format!("login: {e}")),
            }
        }
        let head = String::from_utf8_lossy(&buf);
        let status = head.lines().next().unwrap_or_default();
        if !status.contains(" 200") {
            return Err(format!("login failed: {status}"));
        }
        head.lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("set-cookie").then(|| v.trim().split(';').next().unwrap_or_default().to_string())
            })
            .ok_or_else(|| "login: no session cookie in the response".into())
    }

    /// Open a viewer WebSocket and run it on a thread.
    pub fn open_viewer(&self, cookie: &str, client: &str) -> Result<HubLink, String> {
        let mut req = format!("wss://{}/api/ws", self.host).into_client_request().map_err(|e| format!("url: {e}"))?;
        let h = req.headers_mut();
        h.insert("Cookie", cookie.parse().map_err(|_| "bad cookie")?);
        h.insert("Sec-WebSocket-Protocol", wb_proto::SUBPROTOCOL.parse().expect("static header"));
        let (mut ws, _) = tungstenite::client::client(req, self.connect()?).map_err(|e| format!("websocket: {e}"))?;
        ws.get_ref().sock.set_read_timeout(Some(Duration::from_millis(20))).ok();
        let hello = HubFrame::new(HubMsg::Hello { role: Role::Viewer, client: client.to_string(), capabilities: vec![] });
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
