//! Recording thumbnails: `<start_ms>.wbthm` beside each segment (same hour
//! bucket, same start), holding small JPEGs of the scene taken while that
//! segment was being written. A segment and its thumbnails are retired
//! together, so they never outlive the video.
//!
//! Header, 32 bytes: `WBT1` | ver u8 (1) | flags u8 (bit1 = sealed) | pad |
//! file id (bytes 20..32, random). Records: flags u8 (bit0 = taken when
//! motion started) | reserved u8 | wall_ms u64 | len u32 | data. Little-endian,
//! append-only; a torn tail just ends the list.
//!
//! Sealed like segments (container.rs), with its own key per file:
//! `HKDF-SHA256(recording key, salt = file id, info "whitebox.v1 thumbnail")`,
//! ChaCha20-Poly1305, nonce = the record's file offset, AAD = the record
//! header. A card on its own shows when thumbnails were taken and their
//! sizes, never the pictures.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::ChaCha20Poly1305;

use crate::container::{nonce, RecordingKey, RecordingKeyring};
use crate::store::{bucket_dir, BUCKET_MS};

pub const MAGIC: &[u8; 4] = b"WBT1";
const HEADER_LEN: u64 = 32;
const REC_LEN: u64 = 14;
const FLAG_SEALED: u8 = 2;
const FILE_ID: std::ops::Range<usize> = 20..32;
const TAG_LEN: usize = 16;
const INFO: &[u8] = b"whitebox.v1 thumbnail";
/// Larger records are refused (a 640x360 JPEG is ~15-40 KB).
pub const MAX_THUMB: u32 = 256 * 1024;

/// Record flag: taken when motion started (the event's picture).
pub const MOTION: u8 = 1;

/// The thumbnails file of the segment that starts at `start_ms` in `seg_dir`.
pub fn thumbs_path(seg_dir: &Path, start_ms: u64) -> PathBuf {
    seg_dir.join(format!("{start_ms}.wbthm"))
}

/// Appends thumbnails to one file. Each record is written whole and flushed:
/// a few a minute, so no buffering.
pub struct ThumbWriter {
    file: File,
    bytes: u64,
    cipher: Option<ChaCha20Poly1305>,
}

impl ThumbWriter {
    pub fn create(path: &Path, key: Option<&RecordingKey>) -> io::Result<Self> {
        Self::create_epoch(path, key.map(|k| (0, k)))
    }

    /// Create a thumbnails file sealed with `(epoch, key)`. The 4-byte LE
    /// `epoch` is stored in header bytes `6..10` (0 in legacy files).
    pub fn create_epoch(path: &Path, key: Option<(u32, &RecordingKey)>) -> io::Result<Self> {
        let mut hdr = [0u8; HEADER_LEN as usize];
        hdr[0..4].copy_from_slice(MAGIC);
        hdr[4] = 1;
        let cipher = key.map(|(epoch, k)| {
            hdr[6..10].copy_from_slice(&epoch.to_le_bytes());
            getrandom::fill(&mut hdr[FILE_ID]).expect("OS random source");
            hdr[5] |= FLAG_SEALED;
            k.file_cipher(&hdr[FILE_ID], INFO)
        });
        let mut file = File::create(path)?;
        file.write_all(&hdr)?;
        Ok(Self { file, bytes: HEADER_LEN, cipher })
    }

    pub fn append(&mut self, wall_ms: u64, flags: u8, jpeg: &[u8]) -> io::Result<()> {
        let len = jpeg.len() + if self.cipher.is_some() { TAG_LEN } else { 0 };
        if len > MAX_THUMB as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "thumbnail too large"));
        }
        let mut rec = Vec::with_capacity(REC_LEN as usize + len);
        rec.push(flags);
        rec.push(0);
        rec.extend_from_slice(&wall_ms.to_le_bytes());
        rec.extend_from_slice(&(len as u32).to_le_bytes());
        rec.extend_from_slice(jpeg);
        if let Some(c) = &self.cipher {
            let (head, body) = rec.split_at_mut(REC_LEN as usize);
            let tag = c
                .encrypt_inout_detached(&nonce(self.bytes), head, body.into())
                .map_err(|_| io::Error::other("sealing a thumbnail"))?;
            rec.extend_from_slice(&tag);
        }
        self.file.write_all(&rec)?;
        self.bytes += rec.len() as u64;
        Ok(())
    }
}

/// One thumbnail in a file (found by reading record headers only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub wall_ms: u64,
    pub flags: u8,
    offset: u64,
    len: u32,
}

/// Every thumbnail in a file, in file order (= time order). A torn or
/// malformed tail ends the list.
pub fn list(path: &Path) -> io::Result<Vec<Entry>> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; HEADER_LEN as usize];
    f.read_exact(&mut hdr)?;
    if &hdr[0..4] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a .wbthm file"));
    }
    let size = f.metadata()?.len();
    let mut out = Vec::new();
    let mut pos = HEADER_LEN;
    let mut rec = [0u8; REC_LEN as usize];
    while pos + REC_LEN <= size {
        f.seek(SeekFrom::Start(pos))?;
        if f.read_exact(&mut rec).is_err() {
            break;
        }
        let len = u32::from_le_bytes(rec[10..14].try_into().expect("4 bytes"));
        if len > MAX_THUMB || pos + REC_LEN + len as u64 > size {
            break;
        }
        out.push(Entry { wall_ms: u64::from_le_bytes(rec[2..10].try_into().expect("8 bytes")), flags: rec[0], offset: pos, len });
        pos += REC_LEN + len as u64;
    }
    Ok(out)
}

/// The JPEG of one entry of `path` using a single key (epoch 0).
pub fn read(path: &Path, key: Option<&RecordingKey>, e: &Entry) -> io::Result<Vec<u8>> {
    let ring = key.cloned().map(RecordingKeyring::single);
    read_keyring(path, ring.as_ref(), e)
}

/// The JPEG of one entry of `path` using an epoch keyring.
pub fn read_keyring(path: &Path, keyring: Option<&RecordingKeyring>, e: &Entry) -> io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; HEADER_LEN as usize];
    f.read_exact(&mut hdr)?;
    if &hdr[0..4] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a .wbthm file"));
    }
    let mut rec = vec![0u8; REC_LEN as usize + e.len as usize];
    f.seek(SeekFrom::Start(e.offset))?;
    f.read_exact(&mut rec)?;
    let mut data = rec.split_off(REC_LEN as usize);
    if hdr[5] & FLAG_SEALED == 0 {
        return Ok(data);
    }
    let epoch = u32::from_le_bytes(hdr[6..10].try_into().expect("4 bytes"));
    let key = keyring
        .and_then(|kr| kr.get(epoch))
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "sealed thumbnail and no matching epoch key"))?;
    let body = data.len().checked_sub(TAG_LEN).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short record"))?;
    let tag: [u8; TAG_LEN] = data[body..].try_into().expect("16 bytes");
    data.truncate(body);
    key.file_cipher(&hdr[FILE_ID], INFO)
        .decrypt_inout_detached(&nonce(e.offset), &rec, data.as_mut_slice().into(), &tag.into())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "thumbnail does not open"))?;
    Ok(data)
}

/// A thumbnail found near a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub entry: Entry,
}

/// Finds thumbnails by time across the store, caching what it learns of each
/// hour bucket (one directory read plus a header scan per file). The bucket
/// still being written is re-read after `fresh`; older ones are kept until
/// retention takes a file away (a read then fails and the bucket is reloaded).
pub struct ThumbIndex {
    dir: PathBuf,
    buckets: HashMap<u64, (Instant, Vec<(PathBuf, Entry)>)>,
    fresh: Duration,
}

/// Buckets kept in memory (each is up to ~400 entries: an hour at one a 10 s).
const MAX_BUCKETS: usize = 48;

impl ThumbIndex {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, buckets: HashMap::new(), fresh: Duration::from_secs(10) }
    }

    fn bucket(&mut self, b: u64, now_bucket: u64) -> &[(PathBuf, Entry)] {
        let stale = match self.buckets.get(&b) {
            None => true,
            Some((at, _)) => b >= now_bucket && at.elapsed() >= self.fresh,
        };
        if stale {
            if self.buckets.len() >= MAX_BUCKETS {
                self.buckets.clear();
            }
            self.buckets.insert(b, (Instant::now(), load_bucket(&bucket_dir(&self.dir, b * BUCKET_MS))));
        }
        &self.buckets[&b].1
    }

    /// Forget a bucket (a file in it was retired).
    pub fn invalidate(&mut self, wall_ms: u64) {
        self.buckets.remove(&(wall_ms / BUCKET_MS));
    }

    /// The thumbnail nearest `t_ms`, if one is within `tolerance_ms`. Prefers
    /// a motion picture when two are equally near.
    pub fn nearest(&mut self, t_ms: u64, tolerance_ms: u64, now_ms: u64) -> Option<Found> {
        let now_bucket = now_ms / BUCKET_MS;
        let lo = t_ms.saturating_sub(tolerance_ms) / BUCKET_MS;
        let hi = t_ms.saturating_add(tolerance_ms) / BUCKET_MS;
        let mut best: Option<(u64, bool, Found)> = None;
        for b in lo..=hi.min(lo + 2) {
            for (path, e) in self.bucket(b, now_bucket) {
                let d = e.wall_ms.abs_diff(t_ms);
                if d > tolerance_ms {
                    continue;
                }
                let motion = e.flags & MOTION != 0;
                let better = match &best {
                    None => true,
                    Some((bd, bm, _)) => d < *bd || (d == *bd && motion && !bm),
                };
                if better {
                    best = Some((d, motion, Found { path: path.clone(), entry: *e }));
                }
            }
        }
        best.map(|(_, _, f)| f)
    }
}

fn load_bucket(dir: &Path) -> Vec<(PathBuf, Entry)> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "wbthm"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for p in files {
        if let Ok(entries) = list(&p) {
            out.extend(entries.into_iter().map(|e| (p.clone(), e)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wb-thumbs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sealed_round_trip_and_tamper() {
        let d = tmp("seal");
        let key = RecordingKey::generate();
        let p = d.join("1000.wbthm");
        let mut w = ThumbWriter::create(&p, Some(&key)).unwrap();
        w.append(1_000, 0, b"first jpeg").unwrap();
        w.append(11_000, MOTION, b"second").unwrap();
        drop(w);
        let entries = list(&p).unwrap();
        assert_eq!(entries.iter().map(|e| (e.wall_ms, e.flags)).collect::<Vec<_>>(), [(1_000, 0), (11_000, MOTION)]);
        assert_eq!(read(&p, Some(&key), &entries[1]).unwrap(), b"second");
        // The plaintext isn't on the card.
        let raw = fs::read(&p).unwrap();
        assert!(!raw.windows(6).any(|w| w == b"second"));
        // Wrong key, no key, or a re-timed record: refused.
        assert!(read(&p, Some(&RecordingKey::generate()), &entries[0]).is_err());
        assert!(read(&p, None, &entries[0]).is_err());
        let mut bad = raw.clone();
        bad[entries[0].offset as usize + 2] ^= 1; // its time
        fs::write(&p, &bad).unwrap();
        assert!(read(&p, Some(&key), &entries[0]).is_err());
        // A torn tail ends the list.
        fs::write(&p, &raw[..raw.len() - 3]).unwrap();
        assert_eq!(list(&p).unwrap().len(), 1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn plain_files_read_without_a_key() {
        let d = tmp("plain");
        let p = d.join("5.wbthm");
        let mut w = ThumbWriter::create(&p, None).unwrap();
        w.append(5, 0, b"jpeg").unwrap();
        let e = list(&p).unwrap()[0];
        assert_eq!(read(&p, None, &e).unwrap(), b"jpeg");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nearest_across_buckets() {
        let d = tmp("near");
        let key = RecordingKey::generate();
        let hour = BUCKET_MS;
        // A segment at the end of hour 10, and one in hour 11.
        for (start, times) in [(10 * hour + hour - 30_000, vec![(10 * hour + hour - 30_000, 0), (10 * hour + hour - 20_000, MOTION)]), (11 * hour, vec![(11 * hour + 5_000, 0)])] {
            let b = bucket_dir(&d, start);
            fs::create_dir_all(&b).unwrap();
            let mut w = ThumbWriter::create(&thumbs_path(&b, start), Some(&key)).unwrap();
            for (t, f) in times {
                w.append(t, f, format!("at {t}").as_bytes()).unwrap();
            }
        }
        let mut ix = ThumbIndex::new(d.clone());
        let now = 12 * hour;
        let f = ix.nearest(11 * hour - 1_000, 30_000, now).unwrap();
        assert_eq!(f.entry.wall_ms, 11 * hour + 5_000);
        assert_eq!(read(&f.path, Some(&key), &f.entry).unwrap(), format!("at {}", 11 * hour + 5_000).as_bytes());
        // Equally near: the motion picture wins.
        let f = ix.nearest(10 * hour + hour - 25_000, 30_000, now).unwrap();
        assert_eq!(f.entry.flags, MOTION);
        // Nothing within the tolerance.
        assert!(ix.nearest(9 * hour, 60_000, now).is_none());
        fs::remove_dir_all(&d).unwrap();
    }
}
