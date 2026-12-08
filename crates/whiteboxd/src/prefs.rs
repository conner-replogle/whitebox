//! Settings a viewer changes from the app that must survive a restart
//! (`/etc/whitebox/prefs.json`). Unknown fields are kept out of the way by
//! serde defaults, so older and newer builds can share the file.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Prefs {
    /// Motion tracking: the camera turns to follow what moves.
    #[serde(default)]
    pub tracking: bool,
    /// Privacy mode (see privacy.rs).
    #[serde(default)]
    pub privacy: bool,
    /// Where the lens looked before privacy mode turned it away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_return: Option<Pose>,
    /// Developer mode: SSH as root with a password (devmode.rs).
    #[serde(default)]
    pub dev_mode: bool,
    /// The camera's name, set from the app (`set_name`); overrides `WB_NAME`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Last user-aimed pan/tilt position, restored on boot (outside privacy mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pose: Option<Pose>,
    /// Smart local retention and E2E cloud storage configuration.
    #[serde(default)]
    pub storage: wb_proto::StorageConfig,
}

/// A pan/tilt position, in motor steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pose {
    pub pan: i32,
    pub tilt: i32,
}

pub struct PrefsFile {
    path: PathBuf,
    pub prefs: Prefs,
}

impl PrefsFile {
    /// Read the file; a missing or unreadable one gives the defaults.
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let prefs = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                log::warn!("prefs: {}: {e}; using defaults", path.display());
                Prefs::default()
            }),
            Err(_) => Prefs::default(),
        };
        Self { path, prefs }
    }

    /// Write the file (beside it, then rename: a power cut keeps the old one).
    pub fn save(&self) -> std::io::Result<()> {
        write_atomic(&self.path, &serde_json::to_vec(&self.prefs).expect("prefs serialize"))
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let dir = std::env::temp_dir().join(format!("wb-prefs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("prefs.json");
        let _ = std::fs::remove_file(&path);
        assert_eq!(PrefsFile::load(&path).prefs, Prefs::default());
        let mut f = PrefsFile::load(&path);
        f.prefs.tracking = true;
        f.prefs.privacy = true;
        f.prefs.privacy_return = Some(Pose { pan: 10, tilt: 20 });
        f.prefs.pose = Some(Pose { pan: 1200, tilt: 600 });
        f.save().unwrap();
        assert_eq!(PrefsFile::load(&path).prefs, f.prefs);
        // Unknown fields (a newer build) and garbage don't break loading.
        std::fs::write(&path, br#"{"tracking":true,"future":1}"#).unwrap();
        assert!(PrefsFile::load(&path).prefs.tracking);
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(PrefsFile::load(&path).prefs, Prefs::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
