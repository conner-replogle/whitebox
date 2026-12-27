//! The camera's Wi-Fi, as setup needs it: what wpa_supplicant is doing, and
//! switching networks as a trial that can be undone.
//!
//! A setup code's network replaces the camera's. A typo there used to leave
//! the camera offline for good, so the switch is a trial: the old
//! `wpa_supplicant.conf` is kept in [`BACKUP`] and [`TRIAL`] names the new
//! network until it connects ([`commit`]). If it doesn't, [`crate::onboard`]
//! says why and puts the old network back ([`restore`]). Both files are on
//! flash, so the trial survives the restart that switching takes.
use std::process::Command;

pub const CONF: &str = "/etc/wpa_supplicant.conf";
pub const BACKUP: &str = "/etc/whitebox/wifi-previous.conf";
pub const TRIAL: &str = "/etc/whitebox/wifi-trial";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Status {
    /// wpa_supplicant has associated and finished the handshake.
    pub connected: bool,
    pub ssid: Option<String>,
    pub ip: Option<String>,
}

/// `wpa_cli status` for wlan0 (all false/None if it can't be asked).
pub fn status() -> Status {
    let out = wpa_cli(&["status"]);
    parse_status(&out)
}

fn parse_status(out: &str) -> Status {
    let get = |k: &str| out.lines().find_map(|l| l.strip_prefix(k)).map(str::to_string);
    Status {
        connected: get("wpa_state=").as_deref() == Some("COMPLETED"),
        ssid: get("ssid="),
        ip: get("ip_address=").filter(|ip| !ip.is_empty() && !ip.starts_with("169.254.")),
    }
}

/// Whether the last scan saw `ssid` (a hidden network never shows).
pub fn in_range(ssid: &str) -> bool {
    let _ = wpa_cli(&["scan"]);
    std::thread::sleep(std::time::Duration::from_secs(4));
    scan_has(&wpa_cli(&["scan_results"]), ssid)
}

fn scan_has(results: &str, ssid: &str) -> bool {
    // bssid \t frequency \t signal \t flags \t ssid
    results.lines().skip(1).any(|l| l.splitn(5, '\t').nth(4) == Some(ssid))
}

fn wpa_cli(args: &[&str]) -> String {
    Command::new("wpa_cli")
        .args(["-i", "wlan0"])
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The network a configured camera joins (`ssid="…"` in [`CONF`]).
pub fn configured_ssid() -> Option<String> {
    let conf = std::fs::read_to_string(CONF).ok()?;
    conf.lines().find_map(|l| l.trim_start().strip_prefix("ssid=\"")?.strip_suffix('"').map(str::to_string))
}

/// The network on trial, if a switch hasn't connected yet.
pub fn trial() -> Option<String> {
    std::fs::read_to_string(TRIAL).ok().map(|s| s.trim_end_matches('\n').to_string())
}

/// Before switching to `ssid`: keep the current network (if any) to go back to.
pub fn begin_trial(ssid: &str) -> std::io::Result<()> {
    match std::fs::read(CONF) {
        Ok(c) if crate::setup::has_wifi() && trial().is_none() => write_private(BACKUP, &c)?,
        // Mid-trial already: BACKUP still holds the last network that worked.
        Ok(_) if trial().is_some() => {}
        _ => {
            let _ = std::fs::remove_file(BACKUP);
        }
    }
    write_private(TRIAL, format!("{ssid}\n").as_bytes())
}

/// The new network works: forget the old one.
pub fn commit() {
    if std::fs::remove_file(TRIAL).is_ok() {
        let _ = std::fs::remove_file(BACKUP);
        log::info!("wifi: the new network works; dropped the old one");
    }
}

/// The new network failed: back to the old one (true) or, with none, clear
/// the failed settings (false) so a retry doesn't back up a broken config.
pub fn restore() -> bool {
    let _ = std::fs::remove_file(TRIAL);
    let Ok(old) = std::fs::read(BACKUP) else {
        let _ = std::fs::remove_file(CONF);
        return false;
    };
    let ok = write_private(CONF, &old).is_ok();
    let _ = std::fs::remove_file(BACKUP);
    ok
}

/// Replace `path`, readable by root only, safely on power loss.
fn write_private(path: &str, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = format!("{path}.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let s = parse_status("bssid=aa:bb\nfreq=2437\nssid=My Home Wifi\nid=0\nmode=station\nwpa_state=COMPLETED\nip_address=192.168.1.20\n");
        assert_eq!(s, Status { connected: true, ssid: Some("My Home Wifi".into()), ip: Some("192.168.1.20".into()) });
        let s = parse_status("wpa_state=4WAY_HANDSHAKE\nip_address=169.254.3.3\n");
        assert_eq!(s, Status { connected: false, ssid: None, ip: None });
        assert_eq!(parse_status(""), Status::default());
    }

    #[test]
    fn scan_results() {
        let r = "bssid / frequency / signal level / flags / ssid\n\
                 aa:bb:cc:dd:ee:ff\t2437\t-50\t[WPA2-PSK-CCMP][ESS]\tMy Home Wifi\n\
                 aa:bb:cc:dd:ee:00\t2412\t-70\t[ESS]\tCafe\n";
        assert!(scan_has(r, "My Home Wifi"));
        assert!(scan_has(r, "Cafe"));
        assert!(!scan_has(r, "My Home"));
        assert!(!scan_has("bssid / frequency / signal level / flags / ssid\n", "Cafe"));
    }
}
