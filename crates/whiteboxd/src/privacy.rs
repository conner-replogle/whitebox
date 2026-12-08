//! Privacy mode (`set_privacy`; docs/security.md, "Privacy mode").
//!
//! While it is on, the media loop sends no live video or sound, records
//! nothing, detects no motion (so no alerts), takes no pictures and keeps the
//! night lights off. Here: the setting itself and the lens, which turns down
//! into the camera's base (bottom of tilt travel) so anyone in the room can
//! see the camera isn't looking, and comes back where it was afterwards.
use wb_core::Ptz;
use wb_device_t31::T31Camera;

use crate::prefs::{Pose, PrefsFile};

/// Turn privacy mode on or off, move the lens, and remember both. The mode
/// changes even if saving fails (the error says it won't survive a restart).
/// `home_pose` overrides the current motor position when turning privacy on
/// while motion tracking has temporarily displaced the camera.
pub fn set(cam: &mut T31Camera, prefs: &mut PrefsFile, on: bool, home_pose: Option<Pose>) -> std::io::Result<()> {
    if prefs.prefs.privacy == on {
        return Ok(());
    }
    prefs.prefs.privacy = on;
    if on {
        remember(cam, prefs, home_pose);
        hide(cam);
    } else if let (Some(back), Some(p)) = (prefs.prefs.privacy_return.take(), cam.ptz()) {
        prefs.prefs.pose = Some(back);
        if let Err(e) = p.move_to(back.pan, back.tilt) {
            log::warn!("privacy: turning the lens back: {e}");
        }
    }
    log::info!("privacy: {}", if on { "on" } else { "off" });
    prefs.save()
}

/// At startup: in privacy mode, turn the lens away again (the motor may have
/// re-centred); out of it, return to the last saved user pose (or finish
/// turning back from privacy mode if that was cut short).
pub fn startup(cam: &mut T31Camera, prefs: &mut PrefsFile) {
    let save = if prefs.prefs.privacy {
        log::info!("privacy: on (kept from before the restart)");
        let noted = prefs.prefs.privacy_return.is_none() && remember(cam, prefs, None);
        hide(cam);
        noted
    } else if let Some(back) = prefs.prefs.privacy_return.take() {
        prefs.prefs.pose = Some(back);
        if let Some(p) = cam.ptz() {
            log::info!("privacy: turning the lens back to pan {} tilt {}", back.pan, back.tilt);
            if let Err(e) = p.move_to(back.pan, back.tilt) {
                log::warn!("privacy: turning the lens back: {e}");
            }
        }
        true
    } else if let Some(pose) = prefs.prefs.pose {
        if let Some(p) = cam.ptz() {
            log::info!("ptz: restoring saved position pan {} tilt {}", pose.pan, pose.tilt);
            if let Err(e) = p.move_to(pose.pan, pose.tilt) {
                log::warn!("ptz: restoring saved position: {e}");
            }
        }
        false
    } else {
        false
    };
    if save {
        if let Err(e) = prefs.save() {
            log::warn!("privacy: saving the setting: {e}");
        }
    }
}

/// Note where the lens looks, unless it is already turned away (keeps the
/// pose from before). Whether it noted one.
fn remember(cam: &mut T31Camera, prefs: &mut PrefsFile, home_pose: Option<Pose>) -> bool {
    let at = home_pose
        .filter(|a| a.tilt > 0)
        .or_else(|| {
            cam.ptz()
                .and_then(|p| p.position().ok())
                .filter(|a| a.tilt > 0)
                .map(|a| Pose { pan: a.pan, tilt: a.tilt })
        })
        .or(prefs.prefs.pose);
    if let Some(at) = at {
        prefs.prefs.privacy_return = Some(at);
    }
    at.is_some()
}

/// Turn the lens down into the base.
fn hide(cam: &mut T31Camera) {
    let Some(p) = cam.ptz() else { return };
    let pan = p.position().map(|a| a.pan).unwrap_or(0);
    if let Err(e) = p.move_to(pan, 0) {
        log::warn!("privacy: turning the lens away: {e}");
    }
}
