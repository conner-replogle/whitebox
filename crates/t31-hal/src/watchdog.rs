//! Hardware watchdog (`/dev/watchdog`). Arm it, pet it from the main loop,
//! and it reboots the camera if the loop wedges. A clean drop sends the magic
//! close ('V') so an intentional exit does not reboot. Exclusive: stop
//! busybox's `watchdog` daemon (K99watchdog) first.
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;

// _IOWR('W', 6, int) / _IOR('W', 0x05? ...) on MIPS: dir bits differ from
// x86. WDIOC_SETTIMEOUT = _IOWR('W', 6, int), WDIOC_KEEPALIVE = _IOR('W', 5, int).
const fn ioc(dir: u32, ty: u8, nr: u8, size: u32) -> libc::c_ulong {
    // MIPS: NRBITS 8, TYPEBITS 8, SIZEBITS 13, DIRBITS 3; READ=2, WRITE=4.
    ((dir << 29) | (size << 16) | ((ty as u32) << 8) | nr as u32) as libc::c_ulong
}
const WDIOC_KEEPALIVE: libc::c_ulong = ioc(2, b'W', 5, 4);
const WDIOC_SETTIMEOUT: libc::c_ulong = ioc(2 | 4, b'W', 6, 4);

pub struct Watchdog {
    dev: Option<File>,
}

impl Watchdog {
    pub fn arm(timeout_s: i32) -> io::Result<Watchdog> {
        let dev = OpenOptions::new().write(true).open("/dev/watchdog")?;
        let mut t = timeout_s;
        // SAFETY: WDIOC_SETTIMEOUT takes an int in/out.
        if unsafe { libc::ioctl(dev.as_raw_fd(), WDIOC_SETTIMEOUT as _, &mut t) } < 0 {
            log::warn!(
                "watchdog: SETTIMEOUT failed: {}",
                io::Error::last_os_error()
            );
        }
        log::info!("watchdog armed ({t}s)");
        Ok(Watchdog { dev: Some(dev) })
    }

    pub fn pet(&mut self) {
        if let Some(d) = &self.dev {
            let mut dummy = 0i32;
            unsafe { libc::ioctl(d.as_raw_fd(), WDIOC_KEEPALIVE as _, &mut dummy) };
        }
    }

    /// Stop the watchdog (magic close). Also done on drop.
    pub fn disarm(&mut self) {
        if let Some(mut d) = self.dev.take() {
            let _ = d.write_all(b"V");
            log::info!("watchdog disarmed");
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.disarm();
    }
}
