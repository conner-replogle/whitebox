//! The camera's side of a benchmark, over ssh: phase markers in syslog, the
//! daemon's 10 s `stats:` lines between markers, its memory, and restarts.
use std::process::Command;

use serde::Serialize;

pub struct Camera {
    pub ssh: String,
    /// Makes this run's syslog markers unique (labels repeat across runs).
    pub run: u64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct CamStat {
    pub cpu: f64,
    pub fps: f64,
    pub slowest_pass_ms: f64,
    pub viewers: u32,
    pub playing: u32,
    pub tx_kbps: f64,
    /// UDP packets the camera failed to send (full socket buffer).
    pub tx_lost: u64,
    pub rec_dropped: u64,
    pub rec_errors: u64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct CamPhase {
    pub stats: Vec<CamStat>,
    /// Warnings/errors/supervisor lines logged during the phase.
    pub problems: Vec<String>,
    pub pid_before: Option<u32>,
    pub pid_after: Option<u32>,
    pub rss_kb_before: Option<u64>,
    pub rss_kb_after: Option<u64>,
}

impl CamPhase {
    pub fn restarted(&self) -> bool {
        self.pid_before != self.pid_after
    }
    fn agg(&self, f: impl Fn(&CamStat) -> f64) -> Option<(f64, f64, f64)> {
        let v: Vec<f64> = self.stats.iter().map(f).collect();
        if v.is_empty() {
            return None;
        }
        let min = v.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        Some((min, v.iter().sum::<f64>() / v.len() as f64, max))
    }
    pub fn summary(&self) -> String {
        let fmt = |name: &str, a: Option<(f64, f64, f64)>| match a {
            Some((min, avg, max)) => format!("{name} {min:.0}/{avg:.0}/{max:.0}"),
            None => format!("{name} -"),
        };
        let dropped = self.stats.last().map(|s| s.rec_dropped).unwrap_or(0) - self.stats.first().map(|s| s.rec_dropped).unwrap_or(0);
        format!(
            "camera (min/avg/max over {} samples): {} % | {} fps | {} ms slowest pass | {} kbps tx | {} packets lost at send | rec dropped +{} | rss {} → {} kB{}",
            self.stats.len(),
            fmt("cpu", self.agg(|s| s.cpu)),
            fmt("", self.agg(|s| s.fps)).trim_start(),
            fmt("", self.agg(|s| s.slowest_pass_ms)).trim_start(),
            fmt("", self.agg(|s| s.tx_kbps)).trim_start(),
            self.stats.iter().map(|s| s.tx_lost).sum::<u64>(),
            dropped,
            self.rss_kb_before.map_or("?".into(), |v| v.to_string()),
            self.rss_kb_after.map_or("?".into(), |v| v.to_string()),
            if self.restarted() { " | RESTARTED" } else { "" }
        )
    }
}

impl Camera {
    fn sh(&self, cmd: &str) -> Result<String, String> {
        let out = Command::new("ssh")
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5", &self.ssh, cmd])
            .output()
            .map_err(|e| format!("ssh: {e}"))?;
        if !out.status.success() {
            return Err(format!("ssh {cmd}: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// whiteboxd's pid and resident memory (kB).
    pub fn pid_rss(&self) -> (Option<u32>, Option<u64>) {
        let Ok(out) = self.sh("P=$(pidof whiteboxd); echo $P; grep VmRSS /proc/$P/status 2>/dev/null") else { return (None, None) };
        let mut lines = out.lines();
        let pid = lines.next().and_then(|l| l.trim().parse().ok());
        let rss = lines.next().and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok());
        (pid, rss)
    }

    pub fn mark(&self, label: &str) -> CamPhase {
        let _ = self.sh(&format!("logger -t wb-bench 'begin {label}#{}'", self.run));
        let (pid, rss) = self.pid_rss();
        CamPhase { pid_before: pid, rss_kb_before: rss, ..Default::default() }
    }

    /// Close a phase: everything logged since `mark(label)`.
    pub fn collect(&self, label: &str, mut phase: CamPhase) -> CamPhase {
        let script = format!("logread | sed -n '/wb-bench: begin {label}#{}$/,$p'", self.run);
        let log = self.sh(&script).unwrap_or_default();
        for line in log.lines() {
            if let Some(i) = line.find("stats: ") {
                phase.stats.push(parse_stats(&line[i + 7..]));
            } else if line.contains("[E]") || line.contains("[W]") || line.contains("whitebox-supervise") || line.contains("panicked") || line.contains("allocation") {
                phase.problems.push(line.chars().skip(16).collect());
            }
        }
        let (pid, rss) = self.pid_rss();
        phase.pid_after = pid;
        phase.rss_kb_after = rss;
        phase
    }
}

/// `cpu 37% | 30.1 fps | slowest pass 67 ms | viewers 1 (0 playing) | tx 2767 kbps rx 15 kbps | rec segs 56 1350 MB dropped 0 errors 0 deleted 0`
fn parse_stats(s: &str) -> CamStat {
    let num_after = |key: &str| -> f64 {
        s.find(key)
            .map(|i| &s[i + key.len()..])
            .and_then(|r| r.trim_start().split(|c: char| !(c.is_ascii_digit() || c == '.')).next())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0)
    };
    CamStat {
        cpu: num_after("cpu "),
        fps: s.split(" fps").next().and_then(|a| a.rsplit(' ').next()).and_then(|v| v.parse().ok()).unwrap_or(0.0),
        slowest_pass_ms: num_after("slowest pass "),
        viewers: num_after("viewers ") as u32,
        playing: num_after("(") as u32,
        tx_kbps: num_after("tx "),
        tx_lost: num_after("kbps (") as u64,
        rec_dropped: num_after("dropped ") as u64,
        rec_errors: num_after("errors ") as u64,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_a_stats_line() {
        let s = super::parse_stats("cpu 37% | 30.1 fps | slowest pass 67 ms | viewers 2 (1 playing) | tx 2767 kbps (12 lost) rx 15 kbps | rec segs 56 1350 MB dropped 3 errors 1 deleted 0");
        assert_eq!((s.cpu, s.fps, s.slowest_pass_ms, s.viewers, s.playing, s.tx_kbps, s.tx_lost, s.rec_dropped, s.rec_errors), (37.0, 30.1, 67.0, 2, 1, 2767.0, 12, 3, 1));
    }
}
