//! Signed GitHub Releases OTA updater.
//!
//! All network downloads, signature checks, SHA-256 verification and MTD flash
//! hand-off run on a background thread so live video never stalls. The camera
//! never accepts arbitrary URLs from a client: it only fetches releases from
//! its configured GitHub repository (`WB_OTA_REPO`) and refuses any manifest
//! whose ECDSA P-256 signature does not verify against the baked-in public key
//! (`firmware/ota-signing.pub`, overridable via `WB_OTA_PUBKEY`).
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use wb_proto::{OtaRelease, OtaStatus};
use wb_trust::ota::{
    is_valid_tag, sha256_file, sha256_prefix, verify_manifest, ReleaseAsset, ReleaseManifest, MANIFEST_ASSET,
    PAN3_CAMERA, SIGNATURE_ASSET,
};

pub const DEFAULT_REPO: &str = "conner-replogle/whitebox-wyze";
const BAKED_PUBKEY: &str = include_str!("../../../firmware/ota-signing.pub");
const VERSION_FILE: &str = "/etc/whitebox-version";
const APPLY_SCRIPT: &str = "/usr/sbin/whitebox-ota-apply";
const STAGE_TMP: &str = "/tmp/whitebox-ota";

const UBOOT_MAGIC: [u8; 4] = [0x06, 0x05, 0x04, 0x03];
const KERNEL_MAGIC: [u8; 4] = [0x27, 0x05, 0x19, 0x56];
const ROOTFS_MAGIC: [u8; 4] = *b"hsqs";

static IN_PROGRESS: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct OtaConfig {
    pub repo: String,
    pub pubkey: String,
    /// Optional SD card recording root; used as a fallback staging area if
    /// `/tmp` does not have enough RAM for a 16 MiB full-layout migration.
    pub rec_dir: Option<PathBuf>,
}

impl OtaConfig {
    pub fn from_env(rec_dir: Option<PathBuf>) -> Option<Self> {
        let repo = std::env::var("WB_OTA_REPO")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_REPO.to_string());
        if matches!(repo.as_str(), "0" | "off" | "none" | "false") {
            return None;
        }
        if !is_valid_repo(&repo) {
            log::warn!("ota: ignoring invalid WB_OTA_REPO={repo:?}");
            return None;
        }
        let pubkey = std::env::var("WB_OTA_PUBKEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| BAKED_PUBKEY.trim().to_string());
        Some(Self { repo, pubkey, rec_dir })
    }
}

/// Currently installed firmware version/tag.
pub fn installed_version() -> String {
    fs::read_to_string(VERSION_FILE)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")))
}

/// True when the camera can apply an OTA flash (running on camera firmware).
pub fn is_supported() -> bool {
    Path::new(APPLY_SCRIPT).is_file() && Path::new("/proc/mtd").is_file()
}

pub fn check_in_background(
    cfg: OtaConfig,
    done: impl FnOnce(Result<(String, Option<OtaRelease>, bool), String>) + Send + 'static,
) {
    let spawned = std::thread::Builder::new().name("ota-check".into()).spawn(move || {
        wb_os::lower_thread_priority();
        done(check_sync(&cfg));
    });
    if let Err(e) = spawned {
        log::error!("ota-check: no thread: {e}");
    }
}

/// Start an OTA update on a background thread. Returns `Err` immediately if an
/// update is already running or the requested tag is invalid.
pub fn start_in_background(
    cfg: OtaConfig,
    tag: Option<String>,
    on_status: impl Fn(OtaStatus) + Send + 'static,
) -> Result<(), String> {
    if let Some(t) = &tag {
        if !is_valid_tag(t) {
            return Err(format!("invalid release tag: {t:?}"));
        }
    }
    if !is_supported() {
        return Err("this camera firmware does not support OTA updates yet".into());
    }
    if IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return Err("an update is already in progress".into());
    }
    let spawned = std::thread::Builder::new().name("ota-apply".into()).spawn(move || {
        wb_os::lower_thread_priority();
        if let Err(msg) = apply_sync(&cfg, tag.as_deref(), &on_status) {
            log::error!("ota: failed: {msg}");
            on_status(OtaStatus::Failed { message: msg });
            IN_PROGRESS.store(false, Ordering::SeqCst);
        }
    });
    if let Err(e) = spawned {
        IN_PROGRESS.store(false, Ordering::SeqCst);
        return Err(format!("could not start update thread: {e}"));
    }
    Ok(())
}

fn check_sync(cfg: &OtaConfig) -> Result<(String, Option<OtaRelease>, bool), String> {
    let current = installed_version();
    let (tag, manifest) = match fetch_verified_manifest(cfg, None) {
        Ok(v) => v,
        Err(FetchError::NoReleases) => return Ok((current, None, true)),
        Err(FetchError::Other(e)) => return Err(e),
    };
    let layout_migration = needs_layout_migration(&manifest).unwrap_or(false);
    let size = if layout_migration { manifest.full.size } else { manifest.rootfs.size };
    let up_to_date = versions_equal(&current, &manifest.version);
    let release = OtaRelease {
        tag,
        version: manifest.version,
        published_at: manifest.published_at,
        notes: manifest.notes,
        size,
        layout_migration,
    };
    Ok((current, Some(release), up_to_date))
}

fn apply_sync(cfg: &OtaConfig, requested_tag: Option<&str>, on_status: &impl Fn(OtaStatus)) -> Result<(), String> {
    on_status(OtaStatus::Checking);
    let (tag, manifest) = fetch_verified_manifest(cfg, requested_tag).map_err(|e| match e {
        FetchError::NoReleases => "no releases published yet".into(),
        FetchError::Other(m) => m,
    })?;
    log::info!("ota: verified signed release {} (camera {})", manifest.version, manifest.camera);

    let rootfs_mtd = mtd_partition("rootfs")?;
    let kernel_mtd = mtd_partition("kernel")?;
    let full_migration = manifest.rootfs.size > rootfs_mtd.size || manifest.kernel.size > kernel_mtd.size;

    let stage = pick_stage_dir(cfg, full_migration)?;
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| format!("create {}: {e}", stage.display()))?;

    if full_migration {
        log::info!(
            "ota: full layout migration required (rootfs {} > mtd {} bytes)",
            manifest.rootfs.size,
            rootfs_mtd.size
        );
        let full_path = stage.join(&manifest.full.asset);
        download_asset(cfg, &tag, &manifest.full, &full_path, on_status)?;

        on_status(OtaStatus::Verifying { tag: tag.clone() });
        verify_asset(&full_path, &manifest.full)?;
        verify_full_image(&full_path)?;

        // Back up /etc/whitebox + Wi-Fi + SSH into the 64 KiB backup partition
        // before replacing the flash layout.
        run_cfg_backup()?;

        on_status(OtaStatus::Flashing { tag: tag.clone() });
        std::thread::sleep(Duration::from_millis(450));
        launch_apply(&["full", stage.to_str().ok_or("bad stage path")?, full_path.to_str().ok_or("bad full path")?])?;
        on_status(OtaStatus::Rebooting { tag });
        Ok(())
    } else {
        // Partial update: only flash rootfs (and kernel if it actually changed).
        // Bootloader, U-Boot env, backup, and `/overlay` (data) are untouched.
        let kernel_changed = !mtd_matches_sha256(&kernel_mtd, manifest.kernel.size, &manifest.kernel.sha256);
        let rootfs_path = stage.join(&manifest.rootfs.asset);
        let kernel_path = stage.join(&manifest.kernel.asset);

        if kernel_changed {
            log::info!("ota: kernel changed; downloading kernel + rootfs");
            download_asset(cfg, &tag, &manifest.kernel, &kernel_path, on_status)?;
        } else {
            log::info!("ota: kernel unchanged; downloading rootfs only");
        }
        download_asset(cfg, &tag, &manifest.rootfs, &rootfs_path, on_status)?;

        on_status(OtaStatus::Verifying { tag: tag.clone() });
        verify_asset(&rootfs_path, &manifest.rootfs)?;
        verify_magic(&rootfs_path, &ROOTFS_MAGIC, "rootfs squashfs")?;
        if manifest.rootfs.size > rootfs_mtd.size {
            return Err(format!("rootfs ({}) exceeds partition ({})", manifest.rootfs.size, rootfs_mtd.size));
        }
        if kernel_changed {
            verify_asset(&kernel_path, &manifest.kernel)?;
            verify_magic(&kernel_path, &KERNEL_MAGIC, "kernel uImage")?;
            if manifest.kernel.size > kernel_mtd.size {
                return Err(format!("kernel ({}) exceeds partition ({})", manifest.kernel.size, kernel_mtd.size));
            }
        }

        on_status(OtaStatus::Flashing { tag: tag.clone() });
        std::thread::sleep(Duration::from_millis(450));
        let rootfs_dev = format!("/dev/{}", rootfs_mtd.dev);
        let kernel_dev = format!("/dev/{}", kernel_mtd.dev);
        let stage_s = stage.to_str().ok_or("bad stage path")?;
        let rootfs_s = rootfs_path.to_str().ok_or("bad rootfs path")?;
        if kernel_changed {
            let kernel_s = kernel_path.to_str().ok_or("bad kernel path")?;
            launch_apply(&["partial", stage_s, &rootfs_dev, rootfs_s, &kernel_dev, kernel_s])?;
        } else {
            launch_apply(&["partial", stage_s, &rootfs_dev, rootfs_s])?;
        }
        on_status(OtaStatus::Rebooting { tag });
        Ok(())
    }
}

enum FetchError {
    NoReleases,
    Other(String),
}

fn fetch_verified_manifest(cfg: &OtaConfig, requested_tag: Option<&str>) -> Result<(String, ReleaseManifest), FetchError> {
    let tag = match requested_tag {
        Some(t) => {
            if !is_valid_tag(t) {
                return Err(FetchError::Other(format!("invalid tag: {t:?}")));
            }
            t.to_string()
        }
        None => resolve_latest_tag(&cfg.repo)?,
    };
    let base = format!("https://github.com/{}/releases/download/{tag}", cfg.repo);
    let manifest_bytes = curl_bytes(&format!("{base}/{MANIFEST_ASSET}"), 64 * 1024).map_err(FetchError::Other)?;
    let sig_bytes = curl_bytes(&format!("{base}/{SIGNATURE_ASSET}"), 1024).map_err(FetchError::Other)?;
    let sig_str = String::from_utf8(sig_bytes).map_err(|_| FetchError::Other("signature is not utf-8".into()))?;
    let manifest = verify_manifest(&cfg.pubkey, &manifest_bytes, sig_str.trim(), PAN3_CAMERA)
        .map_err(|e| FetchError::Other(format!("release signature verification failed: {e}")))?;
    Ok((tag, manifest))
}

fn resolve_latest_tag(repo: &str) -> Result<String, FetchError> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let out = Command::new("curl")
        .args([
            "-sSL",
            "--connect-timeout",
            "15",
            "--max-time",
            "30",
            "-H",
            "Accept: application/vnd.github+json",
            "-A",
            "whiteboxd",
            "-w",
            "\n%{http_code}",
            &url,
        ])
        .output()
        .map_err(|e| FetchError::Other(format!("curl: {e}")))?;
    if !out.status.success() {
        return Err(FetchError::Other("could not reach GitHub Releases".into()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.trim()));
    if code.trim() == "404" {
        return Err(FetchError::NoReleases);
    }
    if code.trim() != "200" {
        return Err(FetchError::Other(format!("GitHub API returned HTTP {}", code.trim())));
    }
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| FetchError::Other(format!("GitHub API json: {e}")))?;
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or_else(|| FetchError::Other("GitHub release has no tag_name".into()))?;
    if !is_valid_tag(tag) {
        return Err(FetchError::Other(format!("invalid release tag {tag:?}")));
    }
    Ok(tag.to_string())
}

fn curl_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--connect-timeout", "15", "--max-time", "30", "-A", "whiteboxd", url])
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed ({}): {}", url.rsplit('/').next().unwrap_or(url), err.trim()));
    }
    if out.stdout.len() > max_bytes {
        return Err("downloaded metadata exceeds size limit".into());
    }
    Ok(out.stdout)
}

fn download_asset(
    cfg: &OtaConfig,
    tag: &str,
    asset: &ReleaseAsset,
    dest: &Path,
    on_status: &impl Fn(OtaStatus),
) -> Result<(), String> {
    let url = format!("https://github.com/{}/releases/download/{tag}/{}", cfg.repo, asset.asset);
    let _ = fs::remove_file(dest);
    on_status(OtaStatus::Downloading { tag: tag.to_string(), percent: 0 });
    let mut child = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "20",
            "--max-time",
            "300",
            "-A",
            "whiteboxd",
            "-o",
            dest.to_str().ok_or("bad dest path")?,
            &url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;

    let mut last_pct: u8 = 0;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let mut err = String::new();
                    if let Some(mut s) = child.stderr.take() {
                        let _ = s.read_to_string(&mut err);
                    }
                    let _ = fs::remove_file(dest);
                    return Err(format!("download failed: {}", err.trim()));
                }
                on_status(OtaStatus::Downloading { tag: tag.to_string(), percent: 100 });
                return Ok(());
            }
            Ok(None) => {
                if let Ok(m) = fs::metadata(dest) {
                    let pct = ((m.len().saturating_mul(99)) / asset.size.max(1)).min(99) as u8;
                    if pct >= last_pct.saturating_add(2) {
                        last_pct = pct;
                        on_status(OtaStatus::Downloading { tag: tag.to_string(), percent: pct });
                    }
                }
                std::thread::sleep(Duration::from_millis(400));
            }
            Err(e) => return Err(format!("wait curl: {e}")),
        }
    }
}

fn verify_asset(path: &Path, asset: &ReleaseAsset) -> Result<(), String> {
    let size = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    if size != asset.size {
        return Err(format!("{} size mismatch: got {size}, expected {}", asset.asset, asset.size));
    }
    let got = sha256_file(path).map_err(|e| e.to_string())?;
    if got != asset.sha256 {
        return Err(format!("{} checksum mismatch", asset.asset));
    }
    Ok(())
}

fn verify_magic(path: &Path, magic: &[u8; 4], label: &str) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut head = [0u8; 4];
    f.read_exact(&mut head).map_err(|e| format!("read {label}: {e}"))?;
    if &head != magic {
        return Err(format!("{label} has invalid header magic"));
    }
    Ok(())
}

fn verify_full_image(path: &Path) -> Result<(), String> {
    use std::io::{Seek, SeekFrom};
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut head = [0u8; 4];
    f.read_exact(&mut head).map_err(|e| format!("read full image: {e}"))?;
    if head != UBOOT_MAGIC {
        return Err("full image has invalid U-Boot header".into());
    }
    f.seek(SeekFrom::Start(0x200000)).map_err(|e| format!("seek full image: {e}"))?;
    f.read_exact(&mut head).map_err(|e| format!("read squashfs header: {e}"))?;
    if head != ROOTFS_MAGIC {
        return Err("full image missing squashfs at 0x200000".into());
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct MtdPart {
    dev: String,
    index: u32,
    size: u64,
}

fn mtd_partition(name: &str) -> Result<MtdPart, String> {
    let text = fs::read_to_string("/proc/mtd").map_err(|e| format!("/proc/mtd: {e}"))?;
    parse_mtd(&text, name).ok_or_else(|| format!("MTD partition {name:?} not found"))
}

fn parse_mtd(text: &str, target: &str) -> Option<MtdPart> {
    for line in text.lines().skip(1) {
        let mut parts = line.split_whitespace();
        let dev = parts.next()?.trim_end_matches(':');
        let size_hex = parts.next()?;
        let _erasesize = parts.next()?;
        let name = parts.next()?.trim_matches('"');
        if name == target {
            let index = dev.strip_prefix("mtd")?.parse().ok()?;
            let size = u64::from_str_radix(size_hex, 16).ok()?;
            return Some(MtdPart { dev: dev.to_string(), index, size });
        }
    }
    None
}

fn needs_layout_migration(manifest: &ReleaseManifest) -> Result<bool, String> {
    let rootfs = mtd_partition("rootfs")?;
    let kernel = mtd_partition("kernel")?;
    Ok(manifest.rootfs.size > rootfs.size || manifest.kernel.size > kernel.size)
}

/// Compare the first `len` bytes of `/dev/mtdblockN` against `want_sha256`.
fn mtd_matches_sha256(part: &MtdPart, len: u64, want_sha256: &str) -> bool {
    let path = PathBuf::from(format!("/dev/mtdblock{}", part.index));
    sha256_prefix(&path, len).is_ok_and(|got| got == want_sha256)
}

fn pick_stage_dir(cfg: &OtaConfig, full_migration: bool) -> Result<PathBuf, String> {
    let need: u64 = if full_migration { 22 << 20 } else { 12 << 20 };
    if let Ok(sp) = wb_os::fs_space(Path::new("/tmp")) {
        if sp.avail >= need {
            return Ok(PathBuf::from(STAGE_TMP));
        }
    }
    if full_migration {
        if let Some(rec) = &cfg.rec_dir {
            let sd_root = rec.parent().unwrap_or(rec);
            if let Ok(sp) = wb_os::fs_space(sd_root) {
                if sp.avail >= need {
                    return Ok(sd_root.join(".whitebox-ota"));
                }
            }
        }
        return Err("not enough free RAM for a full layout migration; insert a microSD card and try again".into());
    }
    Err("not enough free space in /tmp to stage update".into())
}

fn run_cfg_backup() -> Result<(), String> {
    let list_path = Path::new("/etc/cfg-backup.list");
    if let Ok(text) = fs::read_to_string(list_path) {
        if !text.lines().any(|l| l.trim() == "/etc/whitebox") {
            let mut next = text;
            if !next.ends_with('\n') {
                next.push('\n');
            }
            next.push_str("/etc/whitebox\n");
            let _ = fs::write(list_path, next);
        }
    }
    let out = Command::new("/usr/sbin/cfg-backup")
        .arg("write")
        .output()
        .map_err(|e| format!("cfg-backup: {e}"))?;
    if !out.status.success() {
        return Err(format!("cfg-backup write failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

fn launch_apply(args: &[&str]) -> Result<(), String> {
    let out = Command::new(APPLY_SCRIPT)
        .args(args)
        .output()
        .map_err(|e| format!("{APPLY_SCRIPT}: {e}"))?;
    if !out.status.success() {
        return Err(format!("failed to start flasher: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

fn versions_equal(a: &str, b: &str) -> bool {
    a.trim().trim_start_matches('v') == b.trim().trim_start_matches('v')
}

fn is_valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else { return false };
    !name.contains('/') && is_valid_tag(owner) && is_valid_tag(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_mtd() {
        let sample = "\
dev:    size   erasesize  name
mtd0: 00050000 00008000 \"boot\"
mtd1: 00010000 00008000 \"env\"
mtd2: 00010000 00008000 \"backup\"
mtd3: 00190000 00008000 \"kernel\"
mtd4: 00a00000 00008000 \"rootfs\"
mtd5: 00400000 00008000 \"data\"
mtd6: 01000000 00008000 \"all\"
";
        let r = parse_mtd(sample, "rootfs").unwrap();
        assert_eq!(r.dev, "mtd4");
        assert_eq!(r.index, 4);
        assert_eq!(r.size, 10 * 1024 * 1024);
        let k = parse_mtd(sample, "kernel").unwrap();
        assert_eq!(k.dev, "mtd3");
        assert_eq!(k.size, 1600 * 1024);
        assert!(parse_mtd(sample, "missing").is_none());
    }

    #[test]
    fn validates_repo_and_versions() {
        assert!(is_valid_repo("conner-replogle/whitebox-wyze"));
        assert!(!is_valid_repo("https://evil.com/a/b"));
        assert!(!is_valid_repo("../foo/bar"));
        assert!(versions_equal("v0.2.0", "0.2.0"));
        assert!(!versions_equal("v0.1.0", "v0.2.0"));
    }
}
