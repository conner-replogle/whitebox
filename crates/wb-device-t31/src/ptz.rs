use wb_core::{Ptz, PtzPosition, Result};

use crate::error;

/// Pan/tilt via the in-kernel stepper driver.
pub struct PanV3Ptz {
    motors: t31_hal::Motors,
}

impl PanV3Ptz {
    pub(crate) fn open() -> Result<Self> {
        Ok(Self {
            motors: t31_hal::Motors::open()
                .map_err(error::io("/dev/motor (stop motors-daemon)"))?,
        })
    }
}

impl Ptz for PanV3Ptz {
    fn position(&self) -> Result<PtzPosition> {
        let s = self.motors.status()?;
        Ok(PtzPosition {
            pan: s.pan,
            tilt: s.tilt,
            pan_max: s.pan_max,
            tilt_max: s.tilt_max,
            moving: s.running,
        })
    }
    fn move_by(&self, pan: i32, tilt: i32) -> Result<()> {
        Ok(self.motors.move_by(pan, tilt)?)
    }
    fn move_to(&self, pan: i32, tilt: i32) -> Result<()> {
        Ok(self.motors.move_to(pan, tilt)?)
    }
    fn stop(&self) -> Result<()> {
        Ok(self.motors.stop()?)
    }
    fn set_speed(&self, steps_per_sec: u32) -> Result<()> {
        Ok(self
            .motors
            .set_speed(steps_per_sec.min(i32::MAX as u32) as i32)?)
    }
}
