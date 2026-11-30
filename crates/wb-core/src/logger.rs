//! Minimal stderr logger for device binaries (no regex/env_logger weight).
//! Level from `WB_LOG` (error|warn|info|debug|trace), default info.
use log::{Level, LevelFilter, Log, Metadata, Record};

struct Stderr;

impl Log for Stderr {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= log::max_level()
    }
    fn log(&self, r: &Record) {
        if self.enabled(r.metadata()) {
            let tag = match r.level() {
                Level::Error => "E",
                Level::Warn => "W",
                Level::Info => "I",
                Level::Debug => "D",
                Level::Trace => "T",
            };
            eprintln!("[{tag}] {}: {}", r.target(), r.args());
        }
    }
    fn flush(&self) {}
}

/// Install the logger. Safe to call more than once.
pub fn init() {
    let level = match std::env::var("WB_LOG").as_deref() {
        Ok("error") => LevelFilter::Error,
        Ok("warn") => LevelFilter::Warn,
        Ok("debug") => LevelFilter::Debug,
        Ok("trace") => LevelFilter::Trace,
        _ => LevelFilter::Info,
    };
    let _ = log::set_logger(&Stderr);
    log::set_max_level(level);
}
