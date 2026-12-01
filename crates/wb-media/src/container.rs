//! `.wbrec` (format v1, byte-compatible with whitebox-rebirth).
//!
//! Header, 32 bytes: `WBR1` | ver u8 | flags u8 | vcodec u8 (1=H264, 2=H265) |
//! acodec u8 (1=Opus) | width u16 | height u16 | start_wall_ms u64 | pad.
//! Records: type u8 (0=video, 1=audio) | flags u8 (bit0=keyframe) | pts_us u64 |
//! len u32 | data. Little-endian. Append-only and crash-tolerant: a truncated
//! tail just ends the stream.
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::{FrameKind, MediaFrame};

pub const MAGIC: &[u8; 4] = b"WBR1";
pub const HEADER_LEN: u64 = 32;
pub const REC_HEADER_LEN: u64 = 14;
/// Sanity cap on one record (a 1080p I-frame is ~200-400 KB).
const MAX_RECORD: u32 = 8 << 20;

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
}

impl<W: Write> Writer<W> {
    pub fn new(inner: W, h: &Header) -> io::Result<Self> {
        let mut out = BufWriter::with_capacity(64 * 1024, inner);
        let mut hdr = [0u8; HEADER_LEN as usize];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4] = 1;
        hdr[6] = if h.h265 { 2 } else { 1 };
        hdr[7] = 1;
        hdr[8..10].copy_from_slice(&h.width.to_le_bytes());
        hdr[10..12].copy_from_slice(&h.height.to_le_bytes());
        hdr[12..20].copy_from_slice(&h.start_wall_ms.to_le_bytes());
        out.write_all(&hdr)?;
        Ok(Self { out, rec: [0; REC_HEADER_LEN as usize], bytes: HEADER_LEN, keyframes: Vec::new() })
    }

    pub fn write(&mut self, f: &MediaFrame) -> io::Result<()> {
        if f.kind == FrameKind::Video && f.keyframe {
            self.keyframes.push((f.pts_us, self.bytes));
        }
        self.rec[0] = (f.kind == FrameKind::Audio) as u8;
        self.rec[1] = f.keyframe as u8;
        self.rec[2..10].copy_from_slice(&f.pts_us.to_le_bytes());
        self.rec[10..14].copy_from_slice(&(f.data.len() as u32).to_le_bytes());
        self.out.write_all(&self.rec)?;
        self.out.write_all(&f.data)?;
        self.bytes += REC_HEADER_LEN + f.data.len() as u64;
        Ok(())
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
}

impl Reader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut rdr = BufReader::with_capacity(64 * 1024, File::open(path)?);
        let mut h = [0u8; HEADER_LEN as usize];
        rdr.read_exact(&mut h)?;
        if &h[0..4] != MAGIC {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a .wbrec file"));
        }
        let header = Header {
            h265: h[6] == 2,
            width: u16::from_le_bytes([h[8], h[9]]),
            height: u16::from_le_bytes([h[10], h[11]]),
            start_wall_ms: u64::from_le_bytes(h[12..20].try_into().expect("8 bytes")),
        };
        Ok(Self { rdr, header })
    }

    fn read_rec_header(&mut self) -> Option<(FrameKind, bool, u64, u32)> {
        let mut r = [0u8; REC_HEADER_LEN as usize];
        self.rdr.read_exact(&mut r).ok()?;
        let kind = if r[0] == 0 { FrameKind::Video } else { FrameKind::Audio };
        let pts = u64::from_le_bytes(r[2..10].try_into().expect("8 bytes"));
        let len = u32::from_le_bytes(r[10..14].try_into().expect("4 bytes"));
        (len <= MAX_RECORD).then_some((kind, r[1] & 1 != 0, pts, len))
    }

    /// First and last frame pts (µs) by scanning record headers only; `None`
    /// if the file holds no complete record header. Used to salvage segments
    /// cut short by a crash or power loss.
    pub fn pts_span(&mut self) -> io::Result<Option<(u64, u64)>> {
        self.rdr.seek(SeekFrom::Start(HEADER_LEN))?;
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
        self.rdr.seek(SeekFrom::Start(HEADER_LEN))?;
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

    /// Next frame; `None` at end of file or at a truncated/corrupt tail.
    pub fn next_frame(&mut self) -> Option<MediaFrame> {
        let (kind, keyframe, pts_us, len) = self.read_rec_header()?;
        let mut data = vec![0u8; len as usize];
        self.rdr.read_exact(&mut data).ok()?;
        Some(MediaFrame { pts_us, kind, keyframe, data })
    }

    /// Position at a record boundary (an offset from the segment's index).
    pub fn seek_to(&mut self, offset: u64) -> io::Result<()> {
        self.rdr.seek(SeekFrom::Start(offset.max(HEADER_LEN))).map(|_| ())
    }

    /// Position at the last video keyframe whose offset from the segment's
    /// first frame is ≤ `offset_us` (or the first keyframe). Scans headers only.
    /// Returns that keyframe's pts.
    pub fn seek_keyframe(&mut self, offset_us: u64) -> io::Result<Option<u64>> {
        self.rdr.seek(SeekFrom::Start(HEADER_LEN))?;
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
