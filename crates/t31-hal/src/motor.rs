//! Pan/tilt steppers via the ingenic `motor.ko` driver (`/dev/motor`).
//!
//! The driver steps the motors itself from a TCU timer interrupt; we only
//! issue relative moves and read status. GPIOs and step limits are module
//! parameters set at load time (thingino's S59motor). The device is
//! exclusive: a second open gets EBUSY (stop `motors-daemon` first), and
//! closing it stops the motors. Position is dead-reckoned (no endstops).
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::thread::sleep;
use std::time::{Duration, Instant};

// Plain integer ioctl numbers (not _IOW-encoded), from motor.h.
const MOTOR_STOP: libc::c_ulong = 0x1;
const MOTOR_MOVE: libc::c_ulong = 0x3;
const MOTOR_GET_STATUS: libc::c_ulong = 0x4;
const MOTOR_SPEED: libc::c_ulong = 0x5;
const MOTOR_GOBACK: libc::c_ulong = 0x6;

pub const MAX_SPEED: i32 = 2000;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct MotorMessage {
    x: i32,
    y: i32,
    status: i32, // 0 stopped, 1 running
    speed: i32,
    x_max_steps: u32,
    y_max_steps: u32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct MotorSteps {
    x: i32,
    y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotorStatus {
    /// Pan position in steps, 0..=pan_max.
    pub pan: i32,
    /// Tilt position in steps, 0..=tilt_max.
    pub tilt: i32,
    pub running: bool,
    /// Steps per second.
    pub speed: i32,
    pub pan_max: u32,
    pub tilt_max: u32,
}

pub struct Motors {
    dev: File,
}

impl Motors {
    pub fn open() -> io::Result<Motors> {
        let dev = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/motor")
            .map_err(|e| {
                if e.raw_os_error() == Some(libc::EBUSY) {
                    io::Error::new(e.kind(), "/dev/motor busy (is motors-daemon running?)")
                } else {
                    e
                }
            })?;
        Ok(Motors { dev })
    }

    fn ioctl<T>(&self, cmd: libc::c_ulong, arg: *mut T) -> io::Result<()> {
        // SAFETY: cmd/arg pairs match the driver's copy_{from,to}_user sizes.
        let r = unsafe { libc::ioctl(self.dev.as_raw_fd(), cmd as _, arg) };
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn status(&self) -> io::Result<MotorStatus> {
        let mut m = MotorMessage::default();
        self.ioctl(MOTOR_GET_STATUS, &mut m)?;
        Ok(MotorStatus {
            pan: m.x,
            tilt: m.y,
            running: m.status != 0,
            speed: m.speed,
            pan_max: m.x_max_steps,
            tilt_max: m.y_max_steps,
        })
    }

    /// Relative move in steps (+pan = right, +tilt = up). Returns immediately;
    /// the driver clamps to 0..=max.
    pub fn move_by(&self, pan: i32, tilt: i32) -> io::Result<()> {
        let mut s = MotorSteps { x: pan, y: tilt };
        self.ioctl(MOTOR_MOVE, &mut s)
    }

    /// Absolute move, computed from the current dead-reckoned position.
    pub fn move_to(&self, pan: i32, tilt: i32) -> io::Result<()> {
        let st = self.status()?;
        let pan = pan.clamp(0, st.pan_max as i32);
        let tilt = tilt.clamp(0, st.tilt_max as i32);
        self.move_by(pan - st.pan, tilt - st.tilt)
    }

    /// Steps per second, 1..=2000 (driver default 900).
    pub fn set_speed(&self, steps_per_sec: i32) -> io::Result<()> {
        let mut s = steps_per_sec.clamp(1, MAX_SPEED);
        self.ioctl(MOTOR_SPEED, &mut s)
    }

    /// Stop. Note the driver decelerates, so a few more steps may follow.
    pub fn stop(&self) -> io::Result<()> {
        self.ioctl(MOTOR_STOP, core::ptr::null_mut::<u8>())
    }

    /// Move to the centre of travel.
    pub fn center(&self) -> io::Result<()> {
        self.ioctl(MOTOR_GOBACK, core::ptr::null_mut::<u8>())
    }

    /// Block until the motors stop or `timeout` passes. Returns final status.
    pub fn wait_idle(&self, timeout: Duration) -> io::Result<MotorStatus> {
        let t0 = Instant::now();
        loop {
            let st = self.status()?;
            if !st.running || t0.elapsed() >= timeout {
                return Ok(st);
            }
            sleep(Duration::from_millis(20));
        }
    }
}

// Dropping closes /dev/motor, which makes the driver stop the motors and
// de-energise the coils.
