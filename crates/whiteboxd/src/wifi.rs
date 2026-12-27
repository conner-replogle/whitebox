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
    /// wpa_supplicant marked the target network `[TEMP-DISABLED]` (typically
    /// after repeated wrong-password 4-way handshake failures).
    pub temp_disabled: bool,
}

/// `wpa_cli status` for wlan0 (all false/None if it can't be asked). When
/// `target_ssid` is given and not yet connected, also checks `list_networks`
/// for `[TEMP-DISABLED]` so a wrong password fails fast instead of waiting out
/// the full timeout.
pub fn status(target_ssid: Option<&str>) -> Status {
    let out = wpa_cli(&["status"]);
    let mut s = parse_status(&out);
    if !s.connected {
        if let Some(target) = target_ssid {
            s.temp_disabled = parse_temp_disabled(&wpa_cli(&["list_networks"]), target);
        }
    }
    s
}

fn parse_status(out: &str) -> Status {
    let get = |k: &str| out.lines().find_map(|l| l.strip_prefix(k)).map(str::to_string);
    Status {
        connected: get("wpa_state=").as_deref() == Some("COMPLETED"),
        ssid: get("ssid=").map(|s| unescape_wpa_ssid(&s)),
        ip: get("ip_address=").filter(|ip| !ip.is_empty() && !ip.starts_with("169.254.")),
        temp_disabled: false,
    }
}

fn parse_temp_disabled(out: &str, ssid: &str) -> bool {
    // network id / ssid / bssid / flags
    out.lines().skip(1).any(|l| {
        let mut cols = l.splitn(4, '\t');
        let (_id, raw_ssid, _bssid, flags) = match (cols.next(), cols.next(), cols.next(), cols.next()) {
            (Some(a), Some(b), Some(c), Some(d)) => (a, b, c, d),
            _ => return false,
        };
        unescape_wpa_ssid(raw_ssid) == ssid && flags.contains("TEMP-DISABLED")
    })
}

/// Decode `wpa_supplicant`'s `printf_encode` escapes (`\xHH`, `\\`, `\"`,
/// `\t`, `\n`, `\r`, `\e`) used by `wpa_cli status`, `scan_results` and
/// `list_networks` (e.g. smart quotes like `’` encoded as `\xe2\x80\x99`).
fn unescape_wpa_ssid(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            match b[i + 1] {
                b'x' if i + 3 < b.len() => {
                    if let (Some(hi), Some(lo)) = (hex(b[i + 2]), hex(b[i + 3])) {
                        out.push((hi << 4) | lo);
                        i += 4;
                        continue;
                    }
                    out.push(b[i]);
                    i += 1;
                }
                b'\\' => { out.push(b'\\'); i += 2; }
                b'"' => { out.push(b'"'); i += 2; }
                b't' => { out.push(b'\t'); i += 2; }
                b'n' => { out.push(b'\n'); i += 2; }
                b'r' => { out.push(b'\r'); i += 2; }
                b'e' => { out.push(0x1b); i += 2; }
                _ => { out.push(b[i]); i += 1; }
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Whether a fresh scan sees `ssid` (a hidden network never shows).
/// Disconnects first so an active wrong-password retry doesn't make `scan`
/// return `FAIL-BUSY`.
pub fn in_range(ssid: &str) -> bool {
    let _ = wpa_cli(&["disconnect"]);
    let _ = wpa_cli(&["scan"]);
    std::thread::sleep(std::time::Duration::from_secs(4));
    scan_has(&wpa_cli(&["scan_results"]), ssid)
}

fn scan_has(results: &str, ssid: &str) -> bool {
    // bssid \t frequency \t signal \t flags \t ssid
    results.lines().skip(1).any(|l| l.splitn(5, '\t').nth(4).is_some_and(|raw| unescape_wpa_ssid(raw) == ssid))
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
        assert_eq!(s, Status { connected: true, ssid: Some("My Home Wifi".into()), ip: Some("192.168.1.20".into()), temp_disabled: false });
        let s = parse_status("wpa_state=COMPLETED\nssid=Conner\\xe2\\x80\\x99s Wi-Fi\n");
        assert_eq!(s.ssid.as_deref(), Some("Conner’s Wi-Fi"));
        let s = parse_status("wpa_state=4WAY_HANDSHAKE\nip_address=169.254.3.3\n");
        assert_eq!(s, Status { connected: false, ssid: None, ip: None, temp_disabled: false });
        assert_eq!(parse_status(""), Status::default());
    }

    #[test]
    fn scan_results() {
        let r = "bssid / frequency / signal level / flags / ssid\n\
                 aa:bb:cc:dd:ee:ff\t2437\t-50\t[WPA2-PSK-CCMP][ESS]\tMy Home Wifi\n\
                 aa:bb:cc:dd:ee:00\t2412\t-70\t[ESS]\tCafe\n\
                 aa:bb:cc:dd:ee:11\t2437\t-60\t[WPA2-PSK-CCMP][ESS]\tConner\\xe2\\x80\\x99s Wi-Fi\n";
        assert!(scan_has(r, "My Home Wifi"));
        assert!(scan_has(r, "Cafe"));
        assert!(scan_has(r, "Conner’s Wi-Fi"));
        assert!(!scan_has(r, "My Home"));
        assert!(!scan_has("bssid / frequency / signal level / flags / ssid\n", "Cafe"));
    }

    #[test]
    fn temp_disabled_network() {
        let list = "network id / ssid / bssid / flags\n\
                    0\tConner\\xe2\\x80\\x99s Wi-Fi\tany\t[TEMP-DISABLED]\n\
                    1\tOther\tany\t[CURRENT]\n";
        assert!(parse_temp_disabled(list, "Conner’s Wi-Fi"));
        assert!(!parse_temp_disabled(list, "Other"));
        assert!(!parse_temp_disabled(list, "Missing"));
    }
}
