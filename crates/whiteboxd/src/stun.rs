//! Minimal STUN client (RFC 5389 Binding) run on the media socket, so viewers
//! outside the LAN get a server-reflexive candidate for the same port str0m
//! uses. Responses are recognised by our transaction id and never reach str0m.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

const MAGIC: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;
const MAPPED_ADDRESS: u16 = 0x0001;

pub struct Stun {
    txid: [u8; 12],
    pub mapped: Option<SocketAddr>,
}

impl Stun {
    pub fn new() -> Self {
        let mut txid = [0u8; 12];
        getrandom_fill(&mut txid);
        Self { txid, mapped: None }
    }

    /// A fresh Binding request (new transaction id each time).
    pub fn request(&mut self) -> [u8; 20] {
        getrandom_fill(&mut self.txid);
        let mut b = [0u8; 20];
        b[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
        // length 0
        b[4..8].copy_from_slice(&MAGIC.to_be_bytes());
        b[8..20].copy_from_slice(&self.txid);
        b
    }

    /// If `pkt` is the response to our request, record the mapped address and
    /// return true (caller must not pass it to str0m).
    pub fn handle(&mut self, pkt: &[u8]) -> bool {
        if pkt.len() < 20
            || u16::from_be_bytes([pkt[0], pkt[1]]) != BINDING_SUCCESS
            || u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]) != MAGIC
            || pkt[8..20] != self.txid
        {
            return false;
        }
        let len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
        let mut attrs = &pkt[20..(20 + len).min(pkt.len())];
        while attrs.len() >= 4 {
            let ty = u16::from_be_bytes([attrs[0], attrs[1]]);
            let alen = u16::from_be_bytes([attrs[2], attrs[3]]) as usize;
            let Some(v) = attrs.get(4..4 + alen) else {
                break;
            };
            if (ty == XOR_MAPPED_ADDRESS || ty == MAPPED_ADDRESS) && v.len() >= 8 && v[1] == 0x01 {
                let xor = ty == XOR_MAPPED_ADDRESS;
                let mut port = u16::from_be_bytes([v[2], v[3]]);
                let mut ip = u32::from_be_bytes([v[4], v[5], v[6], v[7]]);
                if xor {
                    port ^= (MAGIC >> 16) as u16;
                    ip ^= MAGIC;
                }
                let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port);
                if self.mapped != Some(addr) {
                    log::info!("stun: public address {addr}");
                }
                self.mapped = Some(addr);
                if xor {
                    break;
                }
            }
            attrs = &attrs[(4 + alen + 3) & !3..];
        }
        true
    }
}

fn getrandom_fill(buf: &mut [u8]) {
    // Not security-critical (transaction ids), but use the OS RNG anyway.
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, buf))
        .is_err()
    {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (t >> ((i % 16) * 8)) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xor_mapped_address() {
        let mut s = Stun::new();
        let req = s.request();
        // Build a success response for 203.0.113.7:54321.
        let (ip, port) = (u32::from(Ipv4Addr::new(203, 0, 113, 7)), 54321u16);
        let mut resp = vec![0x01, 0x01, 0x00, 0x0C];
        resp.extend_from_slice(&req[4..20]);
        resp.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
        resp.extend_from_slice(&(port ^ (MAGIC >> 16) as u16).to_be_bytes());
        resp.extend_from_slice(&(ip ^ MAGIC).to_be_bytes());
        assert!(s.handle(&resp));
        assert_eq!(s.mapped, Some("203.0.113.7:54321".parse().unwrap()));
    }

    #[test]
    fn ignores_foreign_transactions() {
        let mut s = Stun::new();
        let _ = s.request();
        let mut other = [0u8; 20];
        other[0] = 0x01;
        other[1] = 0x01;
        other[4..8].copy_from_slice(&MAGIC.to_be_bytes());
        assert!(!s.handle(&other));
    }
}
