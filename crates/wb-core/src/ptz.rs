use crate::error::Result;

/// Pan/tilt position in motor steps. 0 is the left/bottom end of travel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtzPosition {
    pub pan: i32,
    pub tilt: i32,
    pub pan_max: u32,
    pub tilt_max: u32,
    pub moving: bool,
}

pub trait Ptz {
    fn position(&self) -> Result<PtzPosition>;
    /// Relative move in steps (+pan right, +tilt up). Non-blocking.
    fn move_by(&self, pan: i32, tilt: i32) -> Result<()>;
    /// Absolute move in steps, clamped to travel. Non-blocking.
    fn move_to(&self, pan: i32, tilt: i32) -> Result<()>;
    fn stop(&self) -> Result<()>;
    fn set_speed(&self, steps_per_sec: u32) -> Result<()>;
}
