//! Refuse to start the vendor pipeline while another process owns it.
//! Two pipelines at once (or one starting while another is still tearing
//! down) wedges the ISP driver in uninterruptible sleep until reboot.
use std::fs;

use wb_core::{Error, Result};

const VIDEO_NODES: &[&str] = &[
    "/dev/tx-isp",
    "/dev/isp-m0",
    "/dev/avpu",
    "/dev/rmem",
    "/dev/framechan",
];
const AUDIO_NODES: &[&str] = &["/dev/dsp"];

/// `(pid, comm)` of every other process holding an ISP/encoder device node.
pub fn hardware_owners() -> Vec<(u32, String)> {
    owners_of(VIDEO_NODES)
}

/// `(pid, comm)` of every other process holding the audio device.
pub fn audio_owners() -> Vec<(u32, String)> {
    owners_of(AUDIO_NODES)
}

fn owners_of(nodes: &[&str]) -> Vec<(u32, String)> {
    let me = std::process::id();
    let mut out = Vec::new();
    let Ok(procs) = fs::read_dir("/proc") else {
        return out;
    };
    for p in procs.flatten() {
        let Some(pid) = p.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(fds) = fs::read_dir(p.path().join("fd")) else {
            continue;
        };
        let holds = fds.flatten().any(|fd| {
            fs::read_link(fd.path())
                .map(|t| {
                    t.to_str()
                        .is_some_and(|t| nodes.iter().any(|n| t.starts_with(n)))
                })
                .unwrap_or(false)
        });
        if holds {
            let comm = fs::read_to_string(p.path().join("comm"))
                .unwrap_or_default()
                .trim()
                .to_string();
            out.push((pid, comm));
        }
    }
    out
}

pub(crate) fn ensure_free() -> Result<()> {
    let owners = hardware_owners();
    if owners.is_empty() {
        return Ok(());
    }
    for (pid, comm) in &owners {
        log::error!("pan-v3: video hardware held by pid {pid} ({comm})");
    }
    Err(Error::Busy(
        "ISP/encoder in use by another process (stop raptor / other instance)",
    ))
}

pub(crate) fn ensure_audio_free() -> Result<()> {
    let owners = audio_owners();
    if owners.is_empty() {
        return Ok(());
    }
    for (pid, comm) in &owners {
        log::error!("pan-v3: audio device held by pid {pid} ({comm})");
    }
    Err(Error::Busy("audio device in use by another process"))
}
