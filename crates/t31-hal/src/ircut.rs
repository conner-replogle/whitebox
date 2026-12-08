//! IR-cut filter: a latching actuator on an H-bridge driven by two GPIOs.
//! Drive one side high for a pulse, then release both (never leave it powered).
use std::io;
use std::thread::sleep;
use std::time::Duration;

use crate::board::T31Board;
use crate::gpio::{Gpio, Level};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterMode {
    /// Filter in: blocks IR, true colour (day).
    Day,
    /// Filter out: passes IR for the illuminator (night).
    Night,
}

pub struct IrCut {
    a: Gpio,
    b: Gpio,
    pulse: Duration,
    mode: Option<FilterMode>,
}

impl IrCut {
    pub fn new(pin_a: u32, pin_b: u32, pulse: Duration) -> io::Result<IrCut> {
        Ok(IrCut {
            a: Gpio::output(pin_a, Level::Low)?,
            b: Gpio::output(pin_b, Level::Low)?,
            pulse,
            mode: None,
        })
    }

    pub fn t31() -> io::Result<IrCut> {
        Self::new(
            T31Board::IRCUT.0,
            T31Board::IRCUT.1,
            Duration::from_millis(T31Board::IRCUT_PULSE_MS),
        )
    }

    /// Switch the filter. Blocks for the pulse duration (~100 ms).
    pub fn set(&mut self, mode: FilterMode) -> io::Result<()> {
        let (a, b) = match mode {
            FilterMode::Day => (Level::High, Level::Low),
            FilterMode::Night => (Level::Low, Level::High),
        };
        let r = (|| -> io::Result<()> {
            self.a.set(a)?;
            self.b.set(b)?;
            sleep(self.pulse);
            Ok(())
        })();
        // Always de-energise, even if a write failed.
        let _ = self.a.set(Level::Low);
        let _ = self.b.set(Level::Low);
        r?;
        self.mode = Some(mode);
        Ok(())
    }

    /// Last mode we set (None until the first `set`; the filter latches, so
    /// its state across reboots is unknown until driven).
    pub fn mode(&self) -> Option<FilterMode> {
        self.mode
    }
}

impl Drop for IrCut {
    fn drop(&mut self) {
        let _ = self.a.set(Level::Low);
        let _ = self.b.set(Level::Low);
    }
}
