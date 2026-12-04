//! Developer mode ([`ControlMsg::SetDevMode`](wb_proto::ControlMsg)): SSH into
//! the camera as root with a password the owner chose in the app (behind
//! Face ID). Kept in prefs.json.
//!
//! * On: root's password is set (`chpasswd`, SHA-512 crypt, given on stdin so
//!   it never shows in a process list) and dropbear is (re)started.
//! * Off: root's password field becomes `*` (no password can match) and
//!   dropbear stops, unless a key is installed (a dev image or `cargo xtask
//!   install`) or `WB_SSH` is on. Not `passwd -l`: dropbear refuses *every*
//!   method, keys included, for an account whose hash starts with `!`.
//!
//! `WB_SSH` (default on, for now): SSH stays up whatever developer mode says,
//! and at startup root's password is left alone, so one set some other way
//! (the setup hotspot's page) keeps working.
//!
//! Hashing takes ~90 ms on the T31 (measured), so changes run on their own
//! thread, never on the media loop.
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use wb_proto::{DEV_PASSWORD_MAX, DEV_PASSWORD_MIN};

const DROPBEAR: &str = "/etc/init.d/S30dropbear";
const KEYS: &str = "/root/.ssh/authorized_keys";
const SHADOW: &str = "/etc/shadow";

/// Is this password acceptable? (`chpasswd` reads `user:password` lines.)
pub fn check_password(pw: &str) -> Result<(), String> {
    let n = pw.chars().count();
    if !(DEV_PASSWORD_MIN..=DEV_PASSWORD_MAX).contains(&n) {
        return Err(format!("the password needs {DEV_PASSWORD_MIN} to {DEV_PASSWORD_MAX} characters"));
    }
    if pw.contains(':') || pw.chars().any(char::is_control) {
        return Err("the password can't contain ':' or control characters".into());
    }
    Ok(())
}

/// Turn developer mode on (with a checked password) or off, on a thread;
/// `done` gets the outcome.
pub fn apply(on: bool, password: Option<String>, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    let spawned = std::thread::Builder::new().name("dev-mode".into()).spawn(move || {
        let r = match (on, password) {
            (true, Some(pw)) => set_password(&pw).and_then(|()| ssh(true)),
            (true, None) => Err("developer mode needs a password".into()),
            (false, _) => clear_password().and_then(|()| ssh(has_keys() || ssh_always())),
        };
        match &r {
            Ok(()) => log::info!("dev mode: {}", if on { "on (SSH with a password)" } else { "off" }),
            Err(e) => log::error!("dev mode: {e}"),
        }
        done(r);
    });
    if let Err(e) = spawned {
        log::error!("dev mode: no thread: {e}");
    }
}

/// At startup, make the system match the saved setting: off means no root
/// password and, with no key installed, no SSH server.
pub fn startup(on: bool) {
    if on {
        return;
    }
    if ssh_always() {
        log::info!("dev mode: off, but SSH stays on (WB_SSH)");
        return;
    }
    let _ = std::thread::Builder::new().name("dev-mode".into()).spawn(|| {
        if let Err(e) = clear_password() {
            log::error!("dev mode: {e}");
        }
        if !has_keys() {
            let _ = ssh(false);
        }
    });
}

/// `WB_SSH`: keep SSH on even with developer mode off (default on).
fn ssh_always() -> bool {
    std::env::var("WB_SSH").map_or(true, |v| !matches!(v.trim(), "0" | "false" | "off"))
}

fn has_keys() -> bool {
    std::fs::read_to_string(KEYS).is_ok_and(|k| k.lines().any(|l| l.starts_with("ssh-") || l.starts_with("ecdsa-")))
}

fn set_password(pw: &str) -> Result<(), String> {
    check_password(pw)?;
    let mut child = Command::new("chpasswd")
        .args(["-c", "sha512"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("chpasswd: {e}"))?;
    let wrote = child.stdin.take().map(|mut i| i.write_all(format!("root:{pw}\n").as_bytes()));
    let status = child.wait().map_err(|e| format!("chpasswd: {e}"))?;
    match wrote {
        Some(Ok(())) if status.success() => Ok(()),
        _ => Err("chpasswd failed".into()),
    }
}

/// root's password field becomes `*`, written beside the file then renamed.
fn clear_password() -> Result<(), String> {
    let text = std::fs::read_to_string(SHADOW).map_err(|e| format!("{SHADOW}: {e}"))?;
    let out = clear_root(&text).ok_or_else(|| format!("{SHADOW}: no root entry"))?;
    if out == text {
        return Ok(());
    }
    let tmp = format!("{SHADOW}.whitebox");
    std::fs::write(&tmp, &out)
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)))
        .and_then(|()| std::fs::rename(&tmp, SHADOW))
        .map_err(|e| format!("{SHADOW}: {e}"))
}

fn clear_root(shadow: &str) -> Option<String> {
    let mut found = false;
    let lines: Vec<String> = shadow
        .lines()
        .map(|l| match l.split_once(':') {
            Some(("root", rest)) => {
                found = true;
                let tail = rest.split_once(':').map_or("", |(_, t)| t);
                format!("root:*:{tail}")
            }
            _ => l.to_string(),
        })
        .collect();
    found.then(|| lines.join("\n") + "\n")
}

fn ssh(run: bool) -> Result<(), String> {
    let ok = Command::new("sh")
        .args([DROPBEAR, if run { "restart" } else { "stop" }])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    // Stopping a server that isn't running "fails": only starting must work.
    if run && !ok {
        return Err("the SSH server didn't start".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords() {
        assert!(check_password("correct horse battery").is_ok());
        assert!(check_password("short").is_err());
        assert!(check_password("has:a colon in it").is_err());
        assert!(check_password("has a\nnewline in it").is_err());
        assert!(check_password(&"x".repeat(DEV_PASSWORD_MAX + 1)).is_err());
    }

    #[test]
    fn clears_only_roots_hash() {
        let s = "root:$6$abc$def:20000:0:99999:7:::\nthingino:$6$x:1::::::\n";
        assert_eq!(clear_root(s).unwrap(), "root:*:20000:0:99999:7:::\nthingino:$6$x:1::::::\n");
        assert_eq!(clear_root("nobody:*:1::::::\n"), None);
    }
}
