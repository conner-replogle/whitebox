//! Background E2E encrypted Cloudflare R2 cloud sync and retention engine.
//!
//! Runs on a single low-priority thread so live 30 fps WebRTC streaming is
//! never disturbed:
//! - Streams already-sealed `.wbrec` / `.wbidx` / `.wbthm` files directly from
//!   the SD card to R2 over TLS (`rustls`), with zero re-encryption CPU.
//! - Publishes an HPKE-wrapped, camera-signed `keyring.json` to R2 whenever
//!   devices are paired or revoked (rotating the recording epoch on revocation
//!   for forward secrecy).
//! - Publishes sealed, camera-signed hourly manifests (`manifests/<bucket>.wbman`)
//!   so paired devices can browse and play back cloud history even when the
//!   camera is offline.
//! - Supports 24/7 continuous (`CloudMode::Continuous`) and events-only
//!   (`CloudMode::Events`) modes, always uploading highest-importance segments
//!   (`person` > `pet`/`vehicle` > motion > idle) newest-first.
//! - Enforces the configured cloud storage cap and retention days using the
//!   same smart retention engine (`wb_media::retention::pick_evictions`), and
//!   feeds `CloudState::Uploaded` back into local SD retention.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use wb_media::container::{header_epoch, read_index};
use wb_media::retention::{classify_segments, pick_evictions, CloudState, RetentionPolicy, SegmentClass, TrackedSegment};
use wb_media::store::{self, BUCKET_MS};
use wb_media::thumbs::thumbs_path;
use wb_media::{now_ms, Recorder, RecordingKeyring, Segment};
use wb_proto::{CloudMode, StorageConfig, StorageStats};
use wb_trust::cloud::{seal_keyring, seal_manifest, CloudManifest, CloudMotionMeta, CloudSegmentMeta};

use crate::signaling::SharedTrust;

/// Live snapshot of cloud sync state and authoritative R2 usage.
#[derive(Debug, Clone, Default)]
pub struct CloudSnapshot {
    pub used_bytes: u64,
    pub quota_bytes: u64,
    pub segments: u32,
    pub pending_uploads: u32,
    pub oldest_ms: Option<u64>,
    pub newest_ms: Option<u64>,
    pub uploading: bool,
    pub last_error: Option<String>,
}

enum Cmd {
    ConfigChanged(StorageConfig),
    DevicesChanged,
}

/// Handle held by the media loop to coordinate with the cloud sync thread.
pub struct CloudSync {
    tx: Sender<Cmd>,
    live_busy: Arc<AtomicBool>,
    snapshot: Arc<Mutex<CloudSnapshot>>,
    keyring: Arc<Mutex<RecordingKeyring>>,
    keyring_path: PathBuf,
    spool_dir: Option<PathBuf>,
    spool_max_bytes: u64,
    uploaded_rx: Receiver<u64>,
}

impl CloudSync {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        server: String,
        token: Option<String>,
        rec_dir: PathBuf,
        spool_dir: Option<(PathBuf, u64)>,
        trust: SharedTrust,
        keyring: Arc<Mutex<RecordingKeyring>>,
        keyring_path: PathBuf,
        initial_cfg: StorageConfig,
    ) -> io::Result<(Self, SyncSender<Segment>)> {
        let (tx, rx) = mpsc::channel();
        let (seg_tx, seg_rx) = mpsc::sync_channel::<Segment>(64);
        let (uploaded_tx, uploaded_rx) = mpsc::channel::<u64>();
        let live_busy = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(CloudSnapshot {
            quota_bytes: initial_cfg.cloud_max_mb.saturating_mul(1024 * 1024),
            ..Default::default()
        }));

        let (sp_path, sp_max) = match spool_dir {
            Some((p, m)) => (Some(p), m),
            None => (None, 0),
        };
        let worker_live = live_busy.clone();
        let worker_snap = snapshot.clone();
        let worker_kr = keyring.clone();
        let worker_kr_path = keyring_path.clone();
        let worker_sp = sp_path.clone();
        thread::Builder::new().name("cloud-sync".into()).spawn(move || {
            wb_os::lower_thread_priority();
            let mut w = Worker::new(
                server,
                token,
                rec_dir,
                worker_sp,
                sp_max,
                trust,
                worker_kr,
                worker_kr_path,
                initial_cfg,
                worker_live,
                worker_snap,
                uploaded_tx,
            );
            w.run(rx, seg_rx);
        })?;

        Ok((
            Self {
                tx,
                live_busy,
                snapshot,
                keyring,
                keyring_path,
                spool_dir: sp_path,
                spool_max_bytes: sp_max,
                uploaded_rx,
            },
            seg_tx,
        ))
    }

    /// Drain segment `start_ms` timestamps newly confirmed uploaded to R2.
    pub fn drain_uploaded(&self, mut f: impl FnMut(u64)) {
        while let Ok(start_ms) = self.uploaded_rx.try_recv() {
            f(start_ms);
        }
    }

    pub fn update_config(&self, cfg: StorageConfig) {
        let _ = self.tx.send(Cmd::ConfigChanged(cfg));
    }

    /// Notify cloud sync that paired devices changed. When `rotate` is true
    /// (device revoked), immediately rotates the recording epoch key so the
    /// next segment uses a fresh epoch unknown to the revoked device.
    pub fn on_devices_changed(&self, rotate: bool) {
        if rotate {
            let mut kr = self.keyring.lock().unwrap_or_else(|p| p.into_inner());
            match kr.rotate(Some(&self.keyring_path)) {
                Ok(ep) => log::info!("cloud: rotated recording key to epoch {ep} after device revocation"),
                Err(e) => log::error!("cloud: failed to rotate recording key: {e}"),
            }
        }
        let _ = self.tx.send(Cmd::DevicesChanged);
    }

    pub fn set_live_busy(&self, busy: bool) {
        self.live_busy.store(busy, Ordering::Relaxed);
    }

    pub fn spool_dir(&self) -> Option<&Path> {
        self.spool_dir.as_deref()
    }

    pub fn snapshot(&self) -> CloudSnapshot {
        self.snapshot.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Build a combined [`StorageStats`] from local recorder + filesystem + cloud snapshot.
    pub fn combined_stats(&self, rec: Option<&Recorder>, rec_dir: Option<&Path>, local_budget: u64) -> StorageStats {
        let using_spool = rec.is_some_and(|r| r.is_using_spool());
        let local = rec.map(|r| r.storage_breakdown()).unwrap_or_default();
        let active_dir = if using_spool { self.spool_dir.as_deref() } else { rec_dir };
        let free = active_dir.and_then(|d| wb_os::fs_space(d).ok().map(|s| s.avail));
        let eff_budget = if using_spool { self.spool_max_bytes } else { local_budget };
        let c = self.snapshot();
        StorageStats {
            local_used_bytes: local.total_bytes,
            local_budget_bytes: eff_budget,
            local_free_bytes: free,
            local_segments: local.segments,
            local_oldest_ms: local.oldest_ms,
            local_newest_ms: local.newest_ms,
            local_idle_bytes: local.idle_bytes,
            local_motion_bytes: local.motion_bytes,
            local_object_bytes: local.object_bytes,
            local_using_spool: using_spool,
            cloud_used_bytes: c.used_bytes,
            cloud_quota_bytes: c.quota_bytes,
            cloud_segments: c.segments,
            cloud_pending_uploads: c.pending_uploads,
            cloud_oldest_ms: c.oldest_ms,
            cloud_newest_ms: c.newest_ms,
            cloud_uploading: c.uploading,
            cloud_last_error: c.last_error,
        }
    }
}

/// Convert wire [`StorageConfig`] to local [`RetentionPolicy`].
pub fn local_retention_policy(cfg: &StorageConfig) -> RetentionPolicy {
    RetentionPolicy {
        smart: cfg.smart_retention,
        hot_window_hours: cfg.hot_window_hours,
        hot_reserve_pct: cfg.hot_reserve_pct,
        context_pad_secs: cfg.context_pad_secs,
        ..RetentionPolicy::default()
    }
}

/// Convert wire [`StorageConfig`] to cloud R2 [`RetentionPolicy`].
pub fn cloud_retention_policy(cfg: &StorageConfig) -> RetentionPolicy {
    RetentionPolicy {
        smart: cfg.cloud_smart_retention,
        hot_window_hours: cfg.hot_window_hours,
        hot_reserve_pct: cfg.hot_reserve_pct,
        context_pad_secs: cfg.context_pad_secs,
        max_age_days: cfg.cloud_retention_days,
        ..RetentionPolicy::default()
    }
}

#[derive(Debug, Clone)]
struct CloudSegRecord {
    start_ms: u64,
    end_ms: u64,
    bytes: u64,
    idx_bytes: u64,
    thm_bytes: u64,
    epoch: u32,
    class: SegmentClass,
    seg_key: String,
    idx_key: Option<String>,
    thm_key: Option<String>,
    /// Inline keyframe seek table `[(pts_us, file_offset), ...]` (avoids uploading `.wbidx` to R2).
    kf: Vec<[u64; 2]>,
}

impl CloudSegRecord {
    fn total_bytes(&self) -> u64 {
        self.bytes.saturating_add(self.idx_bytes).saturating_add(self.thm_bytes)
    }

    fn all_keys(&self) -> Vec<String> {
        let mut out = vec![self.seg_key.clone()];
        if let Some(k) = &self.idx_key {
            out.push(k.clone());
        }
        if let Some(k) = &self.thm_key {
            out.push(k.clone());
        }
        out
    }
}

#[derive(Deserialize)]
struct CloudPutResp {
    bytes: u64,
    used_bytes: u64,
    quota_bytes: u64,
}

#[derive(Deserialize)]
struct CloudDeleteResp {
    used_bytes: u64,
    quota_bytes: u64,
}

#[derive(Deserialize)]
struct CloudQuotaResp {
    used_bytes: u64,
    quota_bytes: u64,
}

#[derive(Deserialize)]
struct CloudListResp {
    objects: Vec<CloudListObj>,
    used_bytes: u64,
    quota_bytes: u64,
}

#[derive(Deserialize)]
struct CloudListObj {
    key: String,
    bytes: u64,
    kind: String,
    epoch: u32,
    start_ms: u64,
    end_ms: u64,
}

struct Worker {
    http: HttpClient,
    rec_dir: PathBuf,
    spool_dir: Option<PathBuf>,
    spool_max_bytes: u64,
    trust: SharedTrust,
    keyring: Arc<Mutex<RecordingKeyring>>,
    _keyring_path: PathBuf,
    cfg: StorageConfig,
    live_busy: Arc<AtomicBool>,
    snapshot: Arc<Mutex<CloudSnapshot>>,
    uploaded_tx: Sender<u64>,
    keyring_dirty: bool,
    quota_dirty: bool,
    inventory_synced: bool,
    /// Uploaded segments indexed by `start_ms`.
    cloud_segs: BTreeMap<u64, CloudSegRecord>,
    /// Hour buckets with newly uploaded segments awaiting a debounced manifest publish
    /// (maps `bucket -> (first_dirty_at, is_spool)`).
    dirty_manifests: BTreeMap<u64, (Instant, bool)>,
    /// Motion bookmarks snapshotted from RAM spool before uploaded spool segments are deleted,
    /// keyed by hour bucket so debounced manifests never lose spool bookmarks.
    retained_motion: HashMap<u64, Vec<CloudMotionMeta>>,
    /// Last known authoritative totals from the Hub DO.
    used_bytes: u64,
    quota_bytes: u64,
    last_error: Option<String>,
    backoff_until: Option<Instant>,
    backoff: Duration,
}

impl Worker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        server: String,
        token: Option<String>,
        rec_dir: PathBuf,
        spool_dir: Option<PathBuf>,
        spool_max_bytes: u64,
        trust: SharedTrust,
        keyring: Arc<Mutex<RecordingKeyring>>,
        keyring_path: PathBuf,
        cfg: StorageConfig,
        live_busy: Arc<AtomicBool>,
        snapshot: Arc<Mutex<CloudSnapshot>>,
        uploaded_tx: Sender<u64>,
    ) -> Self {
        let quota_bytes = cfg.cloud_max_mb.saturating_mul(1024 * 1024);
        Self {
            http: HttpClient::new(server, token, trust.clone()),
            rec_dir,
            spool_dir,
            spool_max_bytes,
            trust,
            keyring,
            _keyring_path: keyring_path,
            cfg,
            live_busy,
            snapshot,
            uploaded_tx,
            keyring_dirty: true,
            quota_dirty: true,
            inventory_synced: false,
            cloud_segs: BTreeMap::new(),
            dirty_manifests: BTreeMap::new(),
            retained_motion: HashMap::new(),
            used_bytes: 0,
            quota_bytes,
            last_error: None,
            backoff_until: None,
            backoff: Duration::from_secs(5),
        }
    }

    fn run(&mut self, rx: Receiver<Cmd>, seg_rx: Receiver<Segment>) {
        loop {
            // Drain pending control messages first.
            while let Ok(cmd) = rx.try_recv() {
                self.handle_cmd(cmd);
            }
            while seg_rx.try_recv().is_ok() {}

            let active = self.cfg.cloud_enabled && self.cfg.cloud_mode != CloudMode::Off;
            if !active {
                let _ = self.flush_dirty_manifests(true);
                self.publish_snapshot(0, false);
                match rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(cmd) => self.handle_cmd(cmd),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                continue;
            }

            if self.backoff_until.is_some_and(|t| Instant::now() < t) {
                match rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(cmd) => self.handle_cmd(cmd),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                continue;
            }

            match self.step() {
                Ok(did_work) => {
                    self.backoff = Duration::from_secs(5);
                    self.backoff_until = None;
                    self.last_error = None;
                    if !did_work {
                        match rx.recv_timeout(Duration::from_secs(5)) {
                            Ok(cmd) => self.handle_cmd(cmd),
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
                Err(e) => {
                    log::warn!("cloud: {e} (retrying in {:?})", self.backoff);
                    self.last_error = Some(e);
                    self.publish_snapshot(self.count_pending(), false);
                    self.backoff_until = Some(Instant::now() + self.backoff);
                    self.backoff = (self.backoff * 2).min(Duration::from_secs(120));
                }
            }
        }
    }

    fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::ConfigChanged(cfg) => {
                if cfg.cloud_max_mb != self.cfg.cloud_max_mb {
                    self.quota_dirty = true;
                }
                self.cfg = cfg;
                self.backoff_until = None;
            }
            Cmd::DevicesChanged => {
                self.keyring_dirty = true;
                self.backoff_until = None;
            }
        }
    }

    /// Perform one unit of cloud sync work. Returns `true` if more work may be ready immediately.
    fn step(&mut self) -> Result<bool, String> {
        // 1. Sync quota cap to the Hub DO.
        if self.quota_dirty {
            let want = self.cfg.cloud_max_mb.saturating_mul(1024 * 1024);
            let body = serde_json::json!({ "quota_bytes": want }).to_string();
            let resp: CloudQuotaResp = self.http.json_request("PUT", "/api/cloud/quota", Some(body.as_bytes()), &[])?;
            self.used_bytes = resp.used_bytes;
            self.quota_bytes = resp.quota_bytes;
            self.quota_dirty = false;
        }

        // 2. Publish HPKE-wrapped E2E keyring if devices or epochs changed.
        if self.keyring_dirty {
            let (id, recipients) = {
                let t = self.trust.lock().unwrap_or_else(|p| p.into_inner());
                (t.identity(), t.paired_kem_keys())
            };
            if !recipients.is_empty() {
                let (current_epoch, epochs) = {
                    let kr = self.keyring.lock().unwrap_or_else(|p| p.into_inner());
                    let all: Vec<(u32, [u8; 32])> = kr.entries().map(|(e, k)| (e, *k.as_bytes())).collect();
                    (kr.current_epoch(), all)
                };
                let ring = seal_keyring(&id, &recipients, &epochs, current_epoch, now_ms())
                    .map_err(|e| format!("seal keyring: {e}"))?;
                let bytes = serde_json::to_vec(&ring).map_err(|e| format!("json keyring: {e}"))?;
                let resp: CloudPutResp = self.http.json_request("PUT", "/api/cloud/keyring", Some(&bytes), &[])?;
                self.used_bytes = resp.used_bytes;
                self.quota_bytes = resp.quota_bytes;
                log::info!("cloud: published E2E keyring (epoch {current_epoch}, {} device(s))", recipients.len());
            }
            self.keyring_dirty = false;
        }

        // 3. Initial inventory sync from Hub DO so restarts know what R2 already holds.
        if !self.inventory_synced {
            self.sync_inventory()?;
            self.inventory_synced = true;
        }

        // 4. Enforce smart cloud retention before uploading if we're over budget or age limit.
        self.enforce_cloud_retention(0)?;

        // 4b. Flush any overdue debounced hourly manifests.
        self.flush_dirty_manifests(false)?;

        // 5. Pick the highest-priority un-uploaded local (SD or RAM spool) segment.
        let candidates = self.pending_candidates();
        let pending_count = candidates.len() as u32;
        if candidates.is_empty() {
            self.publish_snapshot(0, false);
            return Ok(false);
        }

        let (from_spool, target) = &candidates[0];
        // Yield 2.4 GHz Wi-Fi uplink while a live viewer is watching, UNLESS
        // the RAM spool is more than half full (preventing RAM overflow).
        let spool_urgent = *from_spool && self.spool_pressure();
        if self.cfg.cloud_pause_on_live && !spool_urgent && self.live_busy.load(Ordering::Relaxed) {
            self.publish_snapshot(pending_count, false);
            return Ok(false);
        }

        self.publish_snapshot(pending_count, true);
        self.upload_segment(target, *from_spool)?;
        self.publish_snapshot(pending_count.saturating_sub(1), false);
        Ok(pending_count > 1)
    }

    fn spool_pressure(&self) -> bool {
        let Some(sp) = &self.spool_dir else { return false };
        if self.spool_max_bytes == 0 || !sp.is_dir() {
            return false;
        }
        let used: u64 = store::list_segments(sp).iter().map(|s| s.bytes).sum();
        used >= self.spool_max_bytes / 2
    }

    fn all_local_events(&self) -> Vec<wb_media::MotionBookmark> {
        let mut events = store::list_events(&self.rec_dir);
        if let Some(sp) = &self.spool_dir {
            if sp.is_dir() {
                events.extend(store::list_events(sp));
            }
        }
        events.sort_by_key(|e| e.start);
        events
    }

    fn sync_inventory(&mut self) -> Result<(), String> {
        let resp: CloudListResp = self.http.json_request("GET", "/api/cloud/list", None, &[])?;
        self.used_bytes = resp.used_bytes;
        self.quota_bytes = resp.quota_bytes;
        self.cloud_segs.clear();

        let mut idx_map: HashMap<u64, (String, u64)> = HashMap::new();
        let mut thm_map: HashMap<u64, (String, u64)> = HashMap::new();
        for o in &resp.objects {
            match o.kind.as_str() {
                "idx" => {
                    idx_map.insert(o.start_ms, (o.key.clone(), o.bytes));
                }
                "thm" => {
                    thm_map.insert(o.start_ms, (o.key.clone(), o.bytes));
                }
                _ => {}
            }
        }
        // Cross-reference local events.jsonl to recover importance classes for already-uploaded segments.
        let events = store::list_events(&self.rec_dir);
        let policy = cloud_retention_policy(&self.cfg);
        let mut raw_segs = Vec::new();
        for o in &resp.objects {
            if o.kind == "seg" {
                raw_segs.push(Segment {
                    start_ms: o.start_ms,
                    end_ms: o.end_ms,
                    bytes: o.bytes,
                    path: PathBuf::from(&o.key),
                });
            }
        }
        raw_segs.sort_by_key(|s| s.start_ms);
        let classified = classify_segments(&raw_segs, &events, &policy);
        let class_by_start: HashMap<u64, SegmentClass> = classified.into_iter().map(|t| (t.seg.start_ms, t.class)).collect();

        for o in resp.objects {
            if o.kind == "seg" {
                let (idx_key, idx_bytes) = idx_map.remove(&o.start_ms).map(|(k, b)| (Some(k), b)).unwrap_or((None, 0));
                let (thm_key, thm_bytes) = thm_map.remove(&o.start_ms).map(|(k, b)| (Some(k), b)).unwrap_or((None, 0));
                let class = class_by_start.get(&o.start_ms).copied().unwrap_or(SegmentClass::Idle);
                self.cloud_segs.insert(
                    o.start_ms,
                    CloudSegRecord {
                        start_ms: o.start_ms,
                        end_ms: o.end_ms,
                        bytes: o.bytes,
                        idx_bytes,
                        thm_bytes,
                        epoch: o.epoch,
                        class,
                        seg_key: o.key,
                        idx_key,
                        thm_key,
                        kf: Vec::new(),
                    },
                );
            }
        }
        log::info!(
            "cloud: synced inventory ({} segments, {:.1} MB / {:.1} MB)",
            self.cloud_segs.len(),
            self.used_bytes as f64 / (1024.0 * 1024.0),
            self.quota_bytes as f64 / (1024.0 * 1024.0),
        );
        Ok(())
    }

    fn pending_candidates(&self) -> Vec<(bool, TrackedSegment)> {
        let mut out: Vec<(bool, TrackedSegment)> = Vec::new();
        let policy = local_retention_policy(&self.cfg);
        let mut collect_dir = |dir: &Path, is_spool: bool| {
            let segs = store::list_segments(dir);
            if segs.is_empty() {
                return;
            }
            let events = store::list_events(dir);
            let pins = store::load_pins(dir);
            let mut tracked = classify_segments(&segs, &events, &policy);
            for it in &mut tracked {
                if pins.contains(&it.seg.start_ms) {
                    it.pinned = true;
                }
            }
            for t in tracked {
                if self.cloud_segs.contains_key(&t.seg.start_ms) {
                    // Already uploaded previously: if it's still sitting in the RAM spool, clean it up.
                    if is_spool {
                        let _ = store::remove_segment(dir, &t.seg);
                    }
                    continue;
                }
                let want = match self.cfg.cloud_mode {
                    CloudMode::Continuous => true,
                    CloudMode::Events => t.pinned || t.class >= SegmentClass::WeakMotion,
                    CloudMode::Off | CloudMode::Unknown => false,
                };
                if want {
                    out.push((is_spool, t));
                } else if is_spool {
                    // Events-only mode on RAM spool: drop idle spool segments immediately to free RAM.
                    let _ = store::remove_segment(dir, &t.seg);
                }
            }
        };
        collect_dir(&self.rec_dir, false);
        if let Some(sp) = self.spool_dir.clone() {
            if sp.is_dir() {
                collect_dir(&sp, true);
            }
        }
        // Priority queue: RAM spool first (volatile!), then pinned > highest class > newest first!
        out.sort_by(|(sp_a, a), (sp_b, b)| {
            sp_b.cmp(sp_a)
                .then_with(|| b.pinned.cmp(&a.pinned))
                .then_with(|| b.class.cmp(&a.class))
                .then_with(|| b.seg.start_ms.cmp(&a.seg.start_ms))
        });
        out
    }

    fn count_pending(&self) -> u32 {
        self.pending_candidates().len() as u32
    }

    fn upload_segment(&mut self, target: &TrackedSegment, from_spool: bool) -> Result<(), String> {
        let seg = &target.seg;
        if !seg.path.exists() {
            return Ok(());
        }
        let bucket = seg.start_ms / BUCKET_MS;
        let epoch = header_epoch(&seg.path).unwrap_or(0);
        let store_root = if from_spool {
            self.spool_dir.as_deref().unwrap_or(&self.rec_dir)
        } else {
            &self.rec_dir
        };
        let parent = seg.path.parent().unwrap_or(store_root);
        let idx_local = store::index_path(parent, seg.start_ms);
        let thm_local = thumbs_path(parent, seg.start_ms);

        let est_bytes = seg.bytes + thm_local.metadata().map(|m| m.len()).unwrap_or(0);
        self.enforce_cloud_retention(est_bytes)?;

        // Inline keyframe seek table inside the encrypted hourly manifest instead of
        // uploading a separate ~136 B `.wbidx` object (saves 1 R2 Class A PUT + 1 DO RPC
        // per segment AND cuts one HTTP round-trip during cloud seek).
        let kf: Vec<[u64; 2]> = read_index(&idx_local)
            .unwrap_or_default()
            .into_iter()
            .map(|(pts, off)| [pts, off])
            .collect();

        let mut thm_key = None;
        let mut thm_bytes = 0u64;
        if thm_local.is_file() && thm_local.metadata().map(|m| m.len()).unwrap_or(0) > 32 {
            let k = format!("segs/{bucket}/{}.wbthm", seg.start_ms);
            let resp = self.put_file(&k, &thm_local, "thm", epoch, seg.start_ms, seg.end_ms)?;
            thm_bytes = resp.bytes;
            thm_key = Some(k);
        }

        let seg_key = format!("segs/{bucket}/{}-{}.wbrec", seg.start_ms, seg.end_ms);
        let resp = self.put_file(&seg_key, &seg.path, "seg", epoch, seg.start_ms, seg.end_ms)?;
        self.used_bytes = resp.used_bytes;
        self.quota_bytes = resp.quota_bytes;

        let bucket_was_empty = self
            .cloud_segs
            .range(bucket.saturating_mul(BUCKET_MS)..bucket.saturating_add(1).saturating_mul(BUCKET_MS))
            .next()
            .is_none();

        self.cloud_segs.insert(
            seg.start_ms,
            CloudSegRecord {
                start_ms: seg.start_ms,
                end_ms: seg.end_ms,
                bytes: resp.bytes,
                idx_bytes: 0,
                thm_bytes,
                epoch,
                class: target.class,
                seg_key,
                idx_key: None,
                thm_key,
                kf,
            },
        );
        if !from_spool {
            let _ = store::append_cloud_uploaded(&self.rec_dir, seg.start_ms);
        } else {
            // Snapshot any overlapping spool motion bookmarks into memory BEFORE deleting
            // the spool copy so debounced manifests still contain every event.
            self.snapshot_spool_motion(bucket, seg.start_ms, seg.end_ms);
        }

        // Flush any older dirty hour buckets immediately when rolling into a new hour.
        let older_dirty: Vec<u64> = self.dirty_manifests.keys().copied().filter(|&b| b != bucket).collect();
        for old_b in older_dirty {
            self.publish_bucket_manifest(old_b)?;
            self.dirty_manifests.remove(&old_b);
        }

        // Publish immediately on motion/AI events or the first segment of a new hour so
        // timelines update with zero latency; debounce routine idle continuous segments
        // (60s RAM spool / 180s SD) to cut manifest R2 Class A PUTs by ~67%.
        let urgent_manifest = bucket_was_empty || target.class != SegmentClass::Idle;
        if urgent_manifest {
            self.publish_bucket_manifest(bucket)?;
            self.dirty_manifests.remove(&bucket);
        } else {
            self.dirty_manifests.entry(bucket).or_insert((Instant::now(), from_spool));
        }

        let _ = self.uploaded_tx.send(seg.start_ms);
        if from_spool {
            if let Some(sp) = &self.spool_dir {
                let _ = store::remove_segment(sp, seg);
            }
        }
        Ok(())
    }

    fn snapshot_spool_motion(&mut self, bucket: u64, start_ms: u64, end_ms: u64) {
        let Some(sp) = &self.spool_dir else { return };
        let events = store::list_events(sp);
        if events.is_empty() {
            return;
        }
        let list = self.retained_motion.entry(bucket).or_default();
        for ev in events {
            if ev.end < start_ms || ev.start > end_ms {
                continue;
            }
            if !list.iter().any(|m| m.start_ms == ev.start && m.end_ms == ev.end) {
                list.push(CloudMotionMeta {
                    start_ms: ev.start,
                    end_ms: ev.end,
                    peak: ev.peak,
                    labels: ev.labels,
                });
            }
        }
    }

    fn flush_dirty_manifests(&mut self, force: bool) -> Result<(), String> {
        let now = Instant::now();
        let due: Vec<u64> = self
            .dirty_manifests
            .iter()
            .filter_map(|(&b, &(since, is_spool))| {
                let delay = if is_spool { Duration::from_secs(60) } else { Duration::from_secs(180) };
                (force || now.duration_since(since) >= delay).then_some(b)
            })
            .collect();
        for b in due {
            self.publish_bucket_manifest(b)?;
            self.dirty_manifests.remove(&b);
        }
        Ok(())
    }

    fn put_file(
        &mut self,
        rel_key: &str,
        path: &Path,
        kind: &str,
        epoch: u32,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<CloudPutResp, String> {
        let ep_s = epoch.to_string();
        let st_s = start_ms.to_string();
        let en_s = end_ms.to_string();
        let headers = [
            ("X-WB-Kind", kind),
            ("X-WB-Epoch", ep_s.as_str()),
            ("X-WB-Start", st_s.as_str()),
            ("X-WB-End", en_s.as_str()),
        ];
        let uri = format!("/api/cloud/object?key={rel_key}");
        match self.http.put_file(&uri, path, &headers) {
            Ok(resp) => Ok(resp),
            Err(HttpErr::QuotaExceeded { used_bytes, quota_bytes }) => {
                self.used_bytes = used_bytes;
                self.quota_bytes = quota_bytes;
                let file_len = path.metadata().map(|m| m.len()).unwrap_or(0);
                self.enforce_cloud_retention(file_len)?;
                self.http.put_file(&uri, path, &headers).map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn publish_bucket_manifest(&mut self, bucket: u64) -> Result<(), String> {
        let lo = bucket.saturating_mul(BUCKET_MS);
        let hi = lo.saturating_add(BUCKET_MS);
        let segs: Vec<CloudSegmentMeta> = self
            .cloud_segs
            .range(lo..hi)
            .map(|(_, r)| CloudSegmentMeta {
                start_ms: r.start_ms,
                end_ms: r.end_ms,
                bytes: r.bytes,
                idx_bytes: r.idx_bytes,
                thm_bytes: r.thm_bytes,
                epoch: r.epoch,
                class: r.class.as_str().to_string(),
                seg_key: r.seg_key.clone(),
                idx_key: r.idx_key.clone(),
                thm_key: r.thm_key.clone(),
                kf: r.kf.clone(),
            })
            .collect();
        let man_key = format!("manifests/{bucket}.wbman");
        if segs.is_empty() {
            self.retained_motion.remove(&bucket);
            self.dirty_manifests.remove(&bucket);
            let body = serde_json::json!({ "keys": [man_key] }).to_string();
            let resp: CloudDeleteResp = self.http.json_request("POST", "/api/cloud/delete", Some(body.as_bytes()), &[])?;
            self.used_bytes = resp.used_bytes;
            self.quota_bytes = resp.quota_bytes;
            return Ok(());
        }
        let mut motion: Vec<CloudMotionMeta> = self
            .all_local_events()
            .into_iter()
            .filter(|e| e.end >= lo && e.start < hi)
            .map(|e| CloudMotionMeta {
                start_ms: e.start,
                end_ms: e.end,
                peak: e.peak,
                labels: e.labels,
            })
            .collect();
        if let Some(saved) = self.retained_motion.get(&bucket) {
            for m in saved {
                if !motion.iter().any(|e| e.start_ms == m.start_ms && e.end_ms == m.end_ms) {
                    motion.push(m.clone());
                }
            }
        }
        motion.sort_by_key(|m| m.start_ms);
        // Prune retained_motion entries for buckets older than 2 hours to bound RAM.
        let min_keep_bucket = bucket.saturating_sub(2);
        self.retained_motion.retain(|&b, _| b >= min_keep_bucket);
        let updated_ms = now_ms();
        let manifest = CloudManifest { bucket, updated_ms, segments: segs, motion };
        let (epoch, epoch_key) = {
            let kr = self.keyring.lock().unwrap_or_else(|p| p.into_inner());
            let (e, k) = kr.current();
            (e, *k.as_bytes())
        };
        let id = self.trust.lock().unwrap_or_else(|p| p.into_inner()).identity();
        let env = seal_manifest(&id, epoch, &epoch_key, &manifest).map_err(|e| format!("seal manifest: {e}"))?;
        let bytes = serde_json::to_vec(&env).map_err(|e| format!("json manifest: {e}"))?;
        let ep_s = epoch.to_string();
        let lo_s = lo.to_string();
        let hi_s = hi.to_string();
        let uri = format!("/api/cloud/object?key={man_key}");
        let resp: CloudPutResp = self.http.json_request(
            "PUT",
            &uri,
            Some(&bytes),
            &[
                ("X-WB-Kind", "manifest"),
                ("X-WB-Epoch", ep_s.as_str()),
                ("X-WB-Start", lo_s.as_str()),
                ("X-WB-End", hi_s.as_str()),
            ],
        )?;
        self.used_bytes = resp.used_bytes;
        self.quota_bytes = resp.quota_bytes;
        Ok(())
    }

    /// Enforce configured cloud budget (`cloud_max_mb` & server `quota_bytes`)
    /// and `cloud_retention_days` using the smart retention engine.
    fn enforce_cloud_retention(&mut self, incoming_bytes: u64) -> Result<(), String> {
        if self.cloud_segs.is_empty() {
            return Ok(());
        }
        let cfg_max = self.cfg.cloud_max_mb.saturating_mul(1024 * 1024);
        let cap = cfg_max.min(self.quota_bytes).saturating_sub(incoming_bytes);
        let pins = store::load_pins(&self.rec_dir);
        let policy = cloud_retention_policy(&self.cfg);

        let ordered: Vec<CloudSegRecord> = self.cloud_segs.values().cloned().collect();
        let tracked: Vec<TrackedSegment> = ordered
            .iter()
            .map(|r| TrackedSegment {
                seg: Segment {
                    start_ms: r.start_ms,
                    end_ms: r.end_ms,
                    bytes: r.total_bytes(),
                    path: PathBuf::from(&r.seg_key),
                },
                class: r.class,
                context_only: false,
                cloud: CloudState::Uploaded,
                pinned: pins.contains(&r.start_ms),
            })
            .collect();

        let victims = pick_evictions(&tracked, cap, 0, None, now_ms(), false, &policy);
        if victims.is_empty() {
            return Ok(());
        }

        let mut delete_keys = Vec::new();
        let mut touched_buckets: HashSet<u64> = HashSet::new();
        for idx in &victims {
            let rec = &ordered[*idx];
            delete_keys.extend(rec.all_keys());
            touched_buckets.insert(rec.start_ms / BUCKET_MS);
            self.cloud_segs.remove(&rec.start_ms);
        }

        // Delete in batches of 200 keys (Worker cap is 500).
        for chunk in delete_keys.chunks(200) {
            let body = serde_json::json!({ "keys": chunk }).to_string();
            let resp: CloudDeleteResp = self.http.json_request("POST", "/api/cloud/delete", Some(body.as_bytes()), &[])?;
            self.used_bytes = resp.used_bytes;
            self.quota_bytes = resp.quota_bytes;
        }
        log::info!(
            "cloud: smart retention deleted {} segment(s) ({} objects); now {:.1} MB / {:.1} MB",
            victims.len(),
            delete_keys.len(),
            self.used_bytes as f64 / (1024.0 * 1024.0),
            self.quota_bytes as f64 / (1024.0 * 1024.0),
        );
        for b in touched_buckets {
            let _ = self.publish_bucket_manifest(b);
        }
        Ok(())
    }

    fn publish_snapshot(&self, pending: u32, uploading: bool) {
        let oldest = self.cloud_segs.keys().next().copied();
        let newest = self.cloud_segs.values().next_back().map(|r| r.end_ms);
        let mut g = self.snapshot.lock().unwrap_or_else(|p| p.into_inner());
        *g = CloudSnapshot {
            used_bytes: self.used_bytes,
            quota_bytes: self.quota_bytes,
            segments: self.cloud_segs.len() as u32,
            pending_uploads: pending,
            oldest_ms: oldest,
            newest_ms: newest,
            uploading,
            last_error: self.last_error.clone(),
        };
    }
}

// ───────────────────── Minimal streaming HTTPS/HTTP client ─────────────────────

enum HttpErr {
    QuotaExceeded { used_bytes: u64, quota_bytes: u64 },
    Other(String),
}

impl std::fmt::Display for HttpErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpErr::QuotaExceeded { used_bytes, quota_bytes } => {
                write!(f, "cloud quota exceeded ({used_bytes} / {quota_bytes} bytes)")
            }
            HttpErr::Other(s) => f.write_str(s),
        }
    }
}

enum Conn {
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
    Plain(TcpStream),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Tls(s) => s.read(buf),
            Conn::Plain(s) => s.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Tls(s) => s.write(buf),
            Conn::Plain(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Tls(s) => s.flush(),
            Conn::Plain(s) => s.flush(),
        }
    }
}

struct HttpClient {
    https: bool,
    host: String,
    port: u16,
    base_path: String,
    tls: Arc<rustls::ClientConfig>,
    token: Option<String>,
    trust: SharedTrust,
}

impl HttpClient {
    fn new(server: String, token: Option<String>, trust: SharedTrust) -> Self {
        let trimmed = server.trim_end_matches('/');
        let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = trimmed.strip_prefix("http://") {
            (false, r)
        } else {
            (true, trimmed)
        };
        let (host_port, base_path) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].to_string()),
            None => (rest, String::new()),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().unwrap_or(if https { 443 } else { 80 })),
            None => (host_port.to_string(), if https { 443 } else { 80 }),
        };
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let tls = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        Self { https, host, port, base_path, tls, token, trust }
    }

    fn auth_header(&self) -> String {
        match &self.token {
            Some(t) => format!("Bearer {t}"),
            None => {
                let id = self.trust.lock().unwrap_or_else(|p| p.into_inner()).identity();
                format!("WhiteboxCamera {}", wb_trust::hubauth::make_camera_token(&id, now_ms()))
            }
        }
    }

    fn connect(&self) -> Result<Conn, String> {
        let addrs: Vec<_> = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| format!("resolve {}:{}: {e}", self.host, self.port))?
            .collect();
        let mut last = None;
        let mut tcp = None;
        for a in addrs {
            match TcpStream::connect_timeout(&a, Duration::from_secs(15)) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let tcp = tcp.ok_or_else(|| format!("connect {}:{}: {:?}", self.host, self.port, last))?;
        tcp.set_read_timeout(Some(Duration::from_secs(60))).ok();
        tcp.set_write_timeout(Some(Duration::from_secs(60))).ok();
        if self.https {
            let name = rustls::pki_types::ServerName::try_from(self.host.clone()).map_err(|e| format!("tls name: {e}"))?;
            let conn = rustls::ClientConnection::new(self.tls.clone(), name).map_err(|e| format!("tls: {e}"))?;
            Ok(Conn::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
        } else {
            Ok(Conn::Plain(tcp))
        }
    }

    fn json_request<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        extra_headers: &[(&str, &str)],
    ) -> Result<T, String> {
        let payload = body.unwrap_or(&[]);
        let (status, resp_body) = self
            .send_stream(method, path, payload.len() as u64, "application/json", extra_headers, |w| w.write_all(payload))
            .map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!("{method} {path}: HTTP {status}: {}", String::from_utf8_lossy(&resp_body)));
        }
        serde_json::from_slice(&resp_body).map_err(|e| format!("{method} {path}: json: {e}"))
    }

    fn put_file<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        file_path: &Path,
        extra_headers: &[(&str, &str)],
    ) -> Result<T, HttpErr> {
        let mut file = File::open(file_path).map_err(|e| HttpErr::Other(format!("open {}: {e}", file_path.display())))?;
        let len = file.metadata().map_err(|e| HttpErr::Other(format!("stat: {e}")))?.len();
        let (status, resp_body) = self.send_stream("PUT", path, len, "application/octet-stream", extra_headers, |w| {
            let mut buf = [0u8; 16 * 1024];
            let mut remaining = len;
            while remaining > 0 {
                let want = (buf.len() as u64).min(remaining) as usize;
                let n = file.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "file shrank during upload"));
                }
                w.write_all(&buf[..n])?;
                remaining -= n as u64;
            }
            Ok(())
        })?;
        if status == 507 {
            #[derive(Deserialize)]
            struct QuotaBody {
                used_bytes: u64,
                quota_bytes: u64,
            }
            if let Ok(q) = serde_json::from_slice::<QuotaBody>(&resp_body) {
                return Err(HttpErr::QuotaExceeded { used_bytes: q.used_bytes, quota_bytes: q.quota_bytes });
            }
        }
        if !(200..300).contains(&status) {
            return Err(HttpErr::Other(format!("PUT {path}: HTTP {status}: {}", String::from_utf8_lossy(&resp_body))));
        }
        serde_json::from_slice(&resp_body).map_err(|e| HttpErr::Other(format!("PUT {path}: json: {e}")))
    }

    fn send_stream(
        &self,
        method: &str,
        path: &str,
        content_len: u64,
        content_type: &str,
        extra_headers: &[(&str, &str)],
        write_body: impl FnOnce(&mut Conn) -> io::Result<()>,
    ) -> Result<(u16, Vec<u8>), HttpErr> {
        let mut conn = self.connect().map_err(HttpErr::Other)?;
        let full_path = format!("{}{}", self.base_path, path);
        let auth = self.auth_header();
        let mut head = format!(
            "{method} {full_path} HTTP/1.1\r\nHost: {}\r\nAuthorization: {auth}\r\nUser-Agent: whiteboxd\r\nConnection: close\r\n",
            self.host
        );
        if content_len > 0 || method == "PUT" || method == "POST" {
            head.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {content_len}\r\n"));
        }
        for (k, v) in extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        conn.write_all(head.as_bytes()).map_err(|e| HttpErr::Other(format!("write head: {e}")))?;
        if content_len > 0 {
            write_body(&mut conn).map_err(|e| HttpErr::Other(format!("write body: {e}")))?;
        }
        conn.flush().map_err(|e| HttpErr::Other(format!("flush: {e}")))?;

        let mut reader = BufReader::new(conn);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).map_err(|e| HttpErr::Other(format!("read status: {e}")))?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| HttpErr::Other(format!("bad HTTP status: {}", status_line.trim())))?;

        let mut resp_len: Option<usize> = None;
        let mut chunked = false;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).map_err(|e| HttpErr::Other(format!("read header: {e}")))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim().to_ascii_lowercase();
                let v = v.trim();
                if k == "content-length" {
                    resp_len = v.parse().ok();
                } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                    chunked = true;
                }
            }
        }

        let body = if chunked {
            read_chunked(&mut reader).map_err(|e| HttpErr::Other(format!("read chunked: {e}")))?
        } else if let Some(n) = resp_len {
            let mut b = vec![0u8; n.min(2 * 1024 * 1024)];
            reader.read_exact(&mut b).map_err(|e| HttpErr::Other(format!("read body: {e}")))?;
            b
        } else {
            let mut b = Vec::new();
            let _ = reader.take(2 * 1024 * 1024).read_to_end(&mut b);
            b
        };
        Ok((status, body))
    }
}

fn read_chunked<R: BufRead>(r: &mut R) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            break;
        }
        let hex = line.trim().split(';').next().unwrap_or("");
        let size = usize::from_str_radix(hex, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "chunk size"))?;
        if size == 0 {
            break;
        }
        if out.len() + size > 4 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "response too large"));
        }
        let start = out.len();
        out.resize(start + size, 0);
        r.read_exact(&mut out[start..])?;
        let mut crlf = [0u8; 2];
        let _ = r.read_exact(&mut crlf);
    }
    Ok(out)
}
