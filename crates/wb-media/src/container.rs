//! `.wbrec` (format v1, byte-compatible with whitebox-rebirth).
//!
//! Header, 32 bytes: `WBR1` | ver u8 | flags u8 | vcodec u8 (1=H264, 2=H265) |
//! acodec u8 (1=Opus) | width u16 | height u16 | start_wall_ms u64 | pad.
//! Records: type u8 (0=video, 1=audio) | flags u8 (bit0=keyframe) | pts_us u64 |
//! len u32 | data. Little-endian. Append-only and crash-tolerant: a truncated
//! tail just ends the stream.
//!
//! Sealed segments (header flags bit1) keep that layout, but every record's
//! data is ChaCha20-Poly1305 ciphertext + tag (`len` counts both; ChaCha,
//! not AES: the T31 has no AES hardware and software AES-GCM cost the camera
//! a third more CPU while recording), so a card taken
//! from the camera shows only timing and sizes. Header bytes 20..32 are a
//! random file id; the segment key is `HKDF-SHA256(camera key, salt = file id,
//! info "whitebox.v1 recording")`, the nonce is the record's file offset
//! (u64 LE, zero-padded: unique within the segment), and the record header is
//! the AAD (so records can't be moved, re-timed or re-flagged). Record
//! headers stay readable: indexing and seeking work without the key.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use serde::{Deserialize, Serialize};

use crate::{FrameKind, MediaFrame};

pub const MAGIC: &[u8; 4] = b"WBR1";
pub const HEADER_LEN: u64 = 32;
/// Version 2 header appends a 4-byte little-endian `key_epoch` after the 32-byte v1 header.
pub const HEADER_LEN_V2: u64 = 36;
pub const REC_HEADER_LEN: u64 = 14;
/// Sanity cap on one record (a 1080p I-frame is ~200-400 KB).
const MAX_RECORD: u32 = 8 << 20;
/// Header flags: sealed with ChaCha20-Poly1305. (1 marked AES-GCM segments
/// from a build that ran for a few minutes on 2026-12-01: unreadable now.)
const FLAG_SEALED: u8 = 2;
const FLAG_SEALED_ANY: u8 = 3;
const TAG_LEN: usize = 16;
const FILE_ID: std::ops::Range<usize> = 20..32;

/// The camera's recording key (32 bytes, kept on its flash, never on the card).
#[derive(Clone)]
pub struct RecordingKey([u8; 32]);

impl std::fmt::Debug for RecordingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecordingKey(..)")
    }
}

impl RecordingKey {
    pub fn generate() -> Self {
        let mut k = [0u8; 32];
        getrandom::fill(&mut k).expect("OS random source");
        Self(k)
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Read the key from `path`, or make one and write it there (mode 0600).
    pub fn load_or_create(path: &Path) -> io::Result<(Self, bool)> {
        match std::fs::read(path) {
            Ok(b) => {
                let k: [u8; 32] = b.try_into().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "recording key is not 32 bytes"))?;
                Ok((Self(k), false))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                use std::os::unix::fs::OpenOptionsExt;
                let key = Self::generate();
                let tmp = path.with_extension("tmp");
                let _ = std::fs::remove_file(&tmp);
                let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
                f.write_all(&key.0)?;
                f.sync_all()?;
                std::fs::rename(&tmp, path)?;
                Ok((key, true))
            }
            Err(e) => Err(e),
        }
    }

    fn segment(&self, file_id: &[u8]) -> ChaCha20Poly1305 {
        self.file_cipher(file_id, b"whitebox.v1 recording")
    }

    /// The cipher of one file: `HKDF-SHA256(key, salt = file id, info)`.
    pub(crate) fn file_cipher(&self, file_id: &[u8], info: &[u8]) -> ChaCha20Poly1305 {
        let mut k = [0u8; 32];
        hkdf::Hkdf::<sha2::Sha256>::new(Some(file_id), &self.0).expand(info, &mut k).expect("32 bytes");
        ChaCha20Poly1305::new(&k.into())
    }
}

/// Epoch-indexed keyring for sealed recordings and cloud sync.
///
/// Rotating the epoch on device revocation guarantees revoked devices cannot
/// decrypt any future local or Cloudflare R2 recordings, while existing epochs
/// remain readable for older footage.
#[derive(Clone, Debug)]
pub struct RecordingKeyring {
    current_epoch: u32,
    keys: BTreeMap<u32, RecordingKey>,
}

#[derive(Serialize, Deserialize)]
struct StoredKeyring {
    current_epoch: u32,
    keys: BTreeMap<u32, String>,
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

fn decode_hex_32(s: &str) -> io::Result<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "key hex is not 64 chars"));
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = val(b[i * 2]).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad hex"))?;
        let lo = val(b[i * 2 + 1]).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad hex"))?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

impl RecordingKeyring {
    pub fn single(key: RecordingKey) -> Self {
        let mut keys = BTreeMap::new();
        keys.insert(0, key);
        Self { current_epoch: 0, keys }
    }

    pub fn from_entries(current_epoch: u32, entries: impl IntoIterator<Item = (u32, RecordingKey)>) -> Self {
        let keys: BTreeMap<u32, RecordingKey> = entries.into_iter().collect();
        Self { current_epoch, keys }
    }

    /// Load an epoch keyring from `path`, migrating `legacy_key_path` (if
    /// present) into epoch 0 or generating a fresh epoch 0 key.
    pub fn load_or_create(path: &Path, legacy_key_path: Option<&Path>) -> io::Result<(Self, bool)> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let stored: StoredKeyring = serde_json::from_slice(&bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("keyring: {e}")))?;
                let mut keys = BTreeMap::new();
                for (epoch, hex) in stored.keys {
                    keys.insert(epoch, RecordingKey::from_bytes(decode_hex_32(&hex)?));
                }
                if !keys.contains_key(&stored.current_epoch) {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "keyring missing current_epoch"));
                }
                Ok((Self { current_epoch: stored.current_epoch, keys }, false))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let key = match legacy_key_path.and_then(|p| std::fs::read(p).ok()) {
                    Some(b) if b.len() == 32 => {
                        let arr: [u8; 32] = b.try_into().expect("32 bytes");
                        RecordingKey::from_bytes(arr)
                    }
                    _ => RecordingKey::generate(),
                };
                let ring = Self::single(key);
                ring.save(path)?;
                Ok((ring, true))
            }
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stored = StoredKeyring {
            current_epoch: self.current_epoch,
            keys: self.keys.iter().map(|(&e, k)| (e, encode_hex(k.as_bytes()))).collect(),
        };
        let data = serde_json::to_vec(&stored).map_err(io::Error::other)?;
        let tmp = path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(&data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    }

    pub fn current_epoch(&self) -> u32 {
        self.current_epoch
    }

    pub fn current(&self) -> (u32, &RecordingKey) {
        let k = self.keys.get(&self.current_epoch).expect("current epoch present");
        (self.current_epoch, k)
    }

    pub fn get(&self, epoch: u32) -> Option<&RecordingKey> {
        self.keys.get(&epoch)
    }

    pub fn entries(&self) -> impl Iterator<Item = (u32, &RecordingKey)> {
        self.keys.iter().map(|(&e, k)| (e, k))
    }

    /// Generate a fresh key for the next epoch and persist if `path` is given.
    pub fn rotate(&mut self, path: Option<&Path>) -> io::Result<u32> {
        let next = self.current_epoch.saturating_add(1);
        self.keys.insert(next, RecordingKey::generate());
        self.current_epoch = next;
        if let Some(p) = path {
            self.save(p)?;
        }
        Ok(next)
    }
}

pub(crate) fn nonce(offset: u64) -> chacha20poly1305::Nonce {
    let mut n = [0u8; 12];
    n[..8].copy_from_slice(&offset.to_le_bytes());
    n.into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub h265: bool,
    pub width: u16,
    pub height: u16,
    pub start_wall_ms: u64,
}

pub struct Writer<W: Write> {
    out: BufWriter<W>,
    rec: [u8; REC_HEADER_LEN as usize],
    pub bytes: u64,
    /// (pts_us, file offset) of every video keyframe written, for the index.
    keyframes: Vec<(u64, u64)>,
    /// Sealed segments: the segment's cipher, and a buffer for ciphertext.
    seal: Option<(ChaCha20Poly1305, Vec<u8>)>,
}

impl<W: Write> Writer<W> {
    /// An unsealed segment (readable by anyone holding the file).
    pub fn new(inner: W, h: &Header) -> io::Result<Self> {
        Self::new_sealed(inner, h, None)
    }

    /// A segment sealed with `key` (epoch 0, v1 header, if given).
    pub fn new_sealed(inner: W, h: &Header, key: Option<&RecordingKey>) -> io::Result<Self> {
        Self::new_sealed_epoch(inner, h, key.map(|k| (0, k)))
    }

    /// A segment sealed with `(epoch, key)`. Uses v1 (32 B) for epoch 0 and
    /// v2 (36 B, appending `epoch: u32 LE`) for epochs > 0.
    pub fn new_sealed_epoch(inner: W, h: &Header, key: Option<(u32, &RecordingKey)>) -> io::Result<Self> {
        let mut out = BufWriter::with_capacity(128 * 1024, inner);
        let epoch = key.map_or(0, |(e, _)| e);
        let v2 = epoch > 0;
        let mut hdr = [0u8; HEADER_LEN as usize];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4] = if v2 { 2 } else { 1 };
        let seal = key.map(|(_, k)| {
            getrandom::fill(&mut hdr[FILE_ID]).expect("OS random source");
            hdr[5] |= FLAG_SEALED;
            (k.segment(&hdr[FILE_ID]), Vec::new())
        });
        hdr[6] = if h.h265 { 2 } else { 1 };
        hdr[7] = 1;
        hdr[8..10].copy_from_slice(&h.width.to_le_bytes());
        hdr[10..12].copy_from_slice(&h.height.to_le_bytes());
        hdr[12..20].copy_from_slice(&h.start_wall_ms.to_le_bytes());
        out.write_all(&hdr)?;
        let header_len = if v2 {
            out.write_all(&epoch.to_le_bytes())?;
            HEADER_LEN_V2
        } else {
            HEADER_LEN
        };
        Ok(Self { out, rec: [0; REC_HEADER_LEN as usize], bytes: header_len, keyframes: Vec::new(), seal })
    }

    pub fn write(&mut self, f: &MediaFrame) -> io::Result<()> {
        if f.kind == FrameKind::Video && f.keyframe {
            self.keyframes.push((f.pts_us, self.bytes));
        }
        let len = f.data.len() + if self.seal.is_some() { TAG_LEN } else { 0 };
        self.rec[0] = (f.kind == FrameKind::Audio) as u8;
        self.rec[1] = f.keyframe as u8;
        self.rec[2..10].copy_from_slice(&f.pts_us.to_le_bytes());
        self.rec[10..14].copy_from_slice(&(len as u32).to_le_bytes());
        self.out.write_all(&self.rec)?;
        match &mut self.seal {
            Some((cipher, buf)) => {
                buf.clear();
                buf.extend_from_slice(&f.data);
                let tag = cipher
                    .encrypt_inout_detached(&nonce(self.bytes), &self.rec, buf.as_mut_slice().into())
                    .map_err(|_| io::Error::other("sealing a record"))?;
                self.out.write_all(buf)?;
                self.out.write_all(&tag)?;
            }
            None => self.out.write_all(&f.data)?,
        }
        self.bytes += REC_HEADER_LEN + len as u64;
        Ok(())
    }

    /// Write an owned frame, sealing `f.data` in place with zero extra copy or
    /// scratch buffer allocation. Returns the backing buffer so callers can recycle it.
    pub fn write_owned(&mut self, mut f: MediaFrame) -> io::Result<Vec<u8>> {
        if f.kind == FrameKind::Video && f.keyframe {
            self.keyframes.push((f.pts_us, self.bytes));
        }
        let len = f.data.len() + if self.seal.is_some() { TAG_LEN } else { 0 };
        self.rec[0] = (f.kind == FrameKind::Audio) as u8;
        self.rec[1] = f.keyframe as u8;
        self.rec[2..10].copy_from_slice(&f.pts_us.to_le_bytes());
        self.rec[10..14].copy_from_slice(&(len as u32).to_le_bytes());
        self.out.write_all(&self.rec)?;
        match &mut self.seal {
            Some((cipher, _)) => {
                let tag = cipher
                    .encrypt_inout_detached(&nonce(self.bytes), &self.rec, f.data.as_mut_slice().into())
                    .map_err(|_| io::Error::other("sealing a record"))?;
                self.out.write_all(&f.data)?;
                self.out.write_all(&tag)?;
            }
            None => self.out.write_all(&f.data)?,
        }
        self.bytes += REC_HEADER_LEN + len as u64;
        // Flush on every video keyframe (~2s) so in-progress `.wbrec.part` files
        // are immediately readable for instant alert playback without waiting
        // 20-60s for the segment to close.
        if f.kind == FrameKind::Video && f.keyframe {
            self.out.flush()?;
        }
        Ok(f.data)
    }

    /// Keyframes written so far: (pts_us, file offset).
    pub fn keyframes(&self) -> &[(u64, u64)] {
        &self.keyframes
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.out.flush()?;
        self.out.into_inner().map_err(|e| e.into_error())
    }
}

pub struct Reader {
    rdr: BufReader<File>,
    pub header: Header,
    header_len: u64,
    key_epoch: u32,
    /// Sealed segments: the segment's cipher (`None` here and sealed: frames
    /// can't be read, only record headers).
    sealed: bool,
    cipher: Option<ChaCha20Poly1305>,
}

impl Reader {
    /// Open a segment; frames of a sealed one can't be read (headers can).
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_sealed_keyring(path, None)
    }

    /// Open a segment with a single key (used for epoch 0 or any epoch if matched).
    pub fn open_sealed(path: &Path, key: Option<&RecordingKey>) -> io::Result<Self> {
        let ring = key.cloned().map(RecordingKeyring::single);
        Self::open_sealed_keyring(path, ring.as_ref())
    }

    /// Open a segment with an epoch keyring.
    pub fn open_sealed_keyring(path: &Path, keyring: Option<&RecordingKeyring>) -> io::Result<Self> {
        let mut rdr = BufReader::with_capacity(64 * 1024, File::open(path)?);
        let mut h = [0u8; HEADER_LEN as usize];
        rdr.read_exact(&mut h)?;
        if &h[0..4] != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a .wbrec file"));
        }
        let ver = h[4];
        let (header_len, key_epoch) = match ver {
            1 => (HEADER_LEN, 0),
            2 => {
                let mut ep = [0u8; 4];
                rdr.read_exact(&mut ep)?;
                (HEADER_LEN_V2, u32::from_le_bytes(ep))
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("unsupported .wbrec version {ver}"))),
        };
        let header = Header {
            h265: h[6] == 2,
            width: u16::from_le_bytes([h[8], h[9]]),
            height: u16::from_le_bytes([h[10], h[11]]),
            start_wall_ms: u64::from_le_bytes(h[12..20].try_into().expect("8 bytes")),
        };
        let sealed = h[5] & FLAG_SEALED_ANY != 0;
        let cipher = if h[5] & FLAG_SEALED != 0 {
            keyring.and_then(|kr| kr.get(key_epoch)).map(|k| k.segment(&h[FILE_ID]))
        } else {
            None
        };
        Ok(Self { rdr, header, header_len, key_epoch, sealed, cipher })
    }

    /// Whether the segment's frames are encrypted.
    pub fn is_sealed(&self) -> bool {
        self.sealed
    }

    /// Key epoch stored in this segment's header (`0` for v1 segments).
    pub fn key_epoch(&self) -> u32 {
        self.key_epoch
    }

    /// Header byte length (`32` for v1, `36` for v2).
    pub fn header_len(&self) -> u64 {
        self.header_len
    }

    fn read_rec_header_raw(&mut self) -> Option<[u8; REC_HEADER_LEN as usize]> {
        let mut r = [0u8; REC_HEADER_LEN as usize];
        self.rdr.read_exact(&mut r).ok()?;
        Some(r)
    }

    fn read_rec_header(&mut self) -> Option<(FrameKind, bool, u64, u32)> {
        let r = self.read_rec_header_raw()?;
        parse_rec_header(&r)
    }

    /// First and last frame pts (µs) by scanning record headers only; `None`
    /// if the file holds no complete record header. Used to salvage segments
    /// cut short by a crash or power loss.
    pub fn pts_span(&mut self) -> io::Result<Option<(u64, u64)>> {
        self.rdr.seek(SeekFrom::Start(self.header_len))?;
        let mut span: Option<(u64, u64)> = None;
        while let Some((_, _, pts, len)) = self.read_rec_header() {
            span = Some(span.map_or((pts, pts), |(a, b)| (a.min(pts), b.max(pts))));
            if self.rdr.seek_relative(len as i64).is_err() {
                break;
            }
        }
        Ok(span)
    }

    /// (pts_us, offset) of every video keyframe, scanning record headers only:
    /// rebuilds the index of a segment that has none (older or salvaged ones).
    pub fn keyframe_offsets(&mut self) -> io::Result<Vec<(u64, u64)>> {
        self.rdr.seek(SeekFrom::Start(self.header_len))?;
        let mut out = Vec::new();
        loop {
            let pos = self.rdr.stream_position()?;
            let Some((kind, key, pts, len)) = self.read_rec_header() else { break };
            if kind == FrameKind::Video && key {
                out.push((pts, pos));
            }
            if self.rdr.seek_relative(len as i64).is_err() {
                break;
            }
        }
        Ok(out)
    }

    /// Next frame; `None` at end of file, at a truncated/corrupt tail, or
    /// (sealed segments) without the key or at a record that fails to open.
    pub fn next_frame(&mut self) -> Option<MediaFrame> {
        if self.sealed && self.cipher.is_none() {
            return None;
        }
        let offset = self.rdr.stream_position().ok()?;
        let r = self.read_rec_header_raw()?;
        let (kind, keyframe, pts_us, len) = parse_rec_header(&r)?;
        let mut data = vec![0u8; len as usize];
        self.rdr.read_exact(&mut data).ok()?;
        if let Some(cipher) = &self.cipher {
            let body = data.len().checked_sub(TAG_LEN)?;
            let tag: [u8; TAG_LEN] = data[body..].try_into().ok()?;
            data.truncate(body);
            cipher.decrypt_inout_detached(&nonce(offset), &r, data.as_mut_slice().into(), &tag.into()).ok()?;
        }
        Some(MediaFrame { pts_us, kind, keyframe, data })
    }

    /// Position at a record boundary (an offset from the segment's index).
    pub fn seek_to(&mut self, offset: u64) -> io::Result<()> {
        self.rdr.seek(SeekFrom::Start(offset.max(self.header_len))).map(|_| ())
    }

    /// Position at the last video keyframe whose offset from the segment's
    /// first frame is ≤ `offset_us` (or the first keyframe). Scans headers only.
    /// Returns that keyframe's pts.
    pub fn seek_keyframe(&mut self, offset_us: u64) -> io::Result<Option<u64>> {
        self.rdr.seek(SeekFrom::Start(self.header_len))?;
        let mut first_pts = None;
        let mut best: Option<(u64, u64)> = None; // (file pos, pts)
        loop {
            let pos = self.rdr.stream_position()?;
            let Some((kind, key, pts, len)) = self.read_rec_header() else { break };
            let base = *first_pts.get_or_insert(pts);
            if kind == FrameKind::Video && key {
                if pts.saturating_sub(base) <= offset_us || best.is_none() {
                    best = Some((pos, pts));
                } else {
                    break;
                }
            }
            if self.rdr.seek_relative(len as i64).is_err() {
                break;
            }
        }
        match best {
            Some((pos, pts)) => {
                self.rdr.seek(SeekFrom::Start(pos))?;
                Ok(Some(pts))
            }
            None => Ok(None),
        }
    }
}

fn parse_rec_header(r: &[u8; REC_HEADER_LEN as usize]) -> Option<(FrameKind, bool, u64, u32)> {
    let kind = if r[0] == 0 { FrameKind::Video } else { FrameKind::Audio };
    let pts = u64::from_le_bytes(r[2..10].try_into().expect("8 bytes"));
    let len = u32::from_le_bytes(r[10..14].try_into().expect("4 bytes"));
    (len <= MAX_RECORD).then_some((kind, r[1] & 1 != 0, pts, len))
}

/// Keyframe index sidecar (`<start_ms>.wbidx`): `WBI1` | count u32 | count ×
/// (pts_us u64, offset u64), little-endian. Lets a seek jump straight to a
/// keyframe instead of scanning every record header of a ~20 MB segment
/// (~1-2 s on the camera's SD card, on the media loop thread).
pub const INDEX_MAGIC: &[u8; 4] = b"WBI1";

pub fn write_index(path: &Path, keyframes: &[(u64, u64)]) -> io::Result<()> {
    let mut b = Vec::with_capacity(8 + keyframes.len() * 16);
    b.extend_from_slice(INDEX_MAGIC);
    b.extend_from_slice(&(keyframes.len() as u32).to_le_bytes());
    for (pts, off) in keyframes {
        b.extend_from_slice(&pts.to_le_bytes());
        b.extend_from_slice(&off.to_le_bytes());
    }
    std::fs::write(path, b)
}

/// Read only the `key_epoch` stored in a `.wbrec` file header (`0` for v1).
pub fn header_epoch(path: &Path) -> io::Result<u32> {
    let mut f = File::open(path)?;
    let mut h = [0u8; HEADER_LEN as usize];
    f.read_exact(&mut h)?;
    if &h[0..4] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a .wbrec file"));
    }
    match h[4] {
        1 => Ok(0),
        2 => {
            let mut ep = [0u8; 4];
            f.read_exact(&mut ep)?;
            Ok(u32::from_le_bytes(ep))
        }
        v => Err(io::Error::new(io::ErrorKind::InvalidData, format!("unsupported .wbrec version {v}"))),
    }
}

/// `None` if missing or malformed (callers fall back to scanning).
pub fn read_index(path: &Path) -> Option<Vec<(u64, u64)>> {
    let b = std::fs::read(path).ok()?;
    if b.len() < 8 || &b[0..4] != INDEX_MAGIC {
        return None;
    }
    let n = u32::from_le_bytes(b[4..8].try_into().ok()?) as usize;
    if b.len() != 8 + n * 16 {
        return None;
    }
    Some(
        b[8..]
            .as_chunks::<16>()
            .0
            .iter()
            .map(|c| (u64::from_le_bytes(c[0..8].try_into().expect("8")), u64::from_le_bytes(c[8..16].try_into().expect("8"))))
            .collect(),
    )
}
