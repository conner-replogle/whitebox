//! Reset button via evdev (`gpio-keys` → /dev/input/eventN). Non-blocking;
//! expose the fd so it can join a poll() loop.
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonEvent {
    Pressed,
    /// Released after being held this long.
    Released(Duration),
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct InputEvent {
    sec: libc::c_long,
    usec: libc::c_long,
    type_: u16,
    code: u16,
    value: i32,
}

const EV_KEY: u16 = 0x01;

pub struct Button {
    dev: File,
    code: u16,
    pressed_at: Option<(libc::c_long, libc::c_long)>,
}

impl Button {
    /// Find the `gpio-keys` input device and watch `key_code`.
    pub fn open(key_code: u16) -> io::Result<Button> {
        let devices = std::fs::read_to_string("/proc/bus/input/devices")?;
        let mut handler = None;
        let mut is_keys = false;
        for line in devices.lines() {
            if line.starts_with("N: Name=") {
                is_keys = line.contains("gpio-keys");
            } else if let Some(list) = line.strip_prefix("H: Handlers=").filter(|_| is_keys) {
                handler = list
                    .split_whitespace()
                    .find(|w| w.starts_with("event"))
                    .map(str::to_string);
            }
        }
        let ev = handler
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "gpio-keys input device"))?;
        let dev = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!("/dev/input/{ev}"))?;
        Ok(Button {
            dev,
            code: key_code,
            pressed_at: None,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.dev.as_raw_fd()
    }

    /// Drain pending input; returns the most recent button transition, if any.
    pub fn read(&mut self) -> io::Result<Option<ButtonEvent>> {
        let mut out = None;
        let mut buf = [0u8; core::mem::size_of::<InputEvent>()];
        loop {
            match self.dev.read(&mut buf) {
                Ok(n) if n == buf.len() => {
                    // SAFETY: InputEvent is POD and buf is exactly its size.
                    let ev: InputEvent = unsafe { core::ptr::read_unaligned(buf.as_ptr().cast()) };
                    if ev.type_ != EV_KEY || ev.code != self.code {
                        continue;
                    }
                    match ev.value {
                        1 => {
                            self.pressed_at = Some((ev.sec, ev.usec));
                            out = Some(ButtonEvent::Pressed);
                        }
                        0 => {
                            let held = self.pressed_at.take().map(|(s, u)| {
                                let us = (ev.sec - s) as i64 * 1_000_000 + (ev.usec - u) as i64;
                                Duration::from_micros(us.max(0) as u64)
                            });
                            out = Some(ButtonEvent::Released(held.unwrap_or_default()));
                        }
                        _ => {} // autorepeat
                    }
                }
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}
