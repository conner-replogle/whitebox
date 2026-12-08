//! LEDs: LED-class status LEDs (`/sys/class/leds/<name>/brightness`) and the
//! GPIO-driven IR illuminator. Both are switched off on drop.
use std::fs;
use std::io;
use std::path::PathBuf;

use crate::board::T31Board;
use crate::gpio::{Gpio, Level};

pub enum Led {
    Class(PathBuf),
    Gpio(Gpio),
}

impl Led {
    pub fn class(name: &str) -> io::Result<Led> {
        let p = PathBuf::from(format!("/sys/class/leds/{name}/brightness"));
        if !p.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("LED {name}"),
            ));
        }
        Ok(Led::Class(p))
    }

    pub fn ir_illuminator() -> io::Result<Led> {
        Ok(Led::Gpio(Gpio::output(T31Board::IR_LED, Level::Low)?))
    }

    pub fn set(&mut self, on: bool) -> io::Result<()> {
        match self {
            Led::Class(p) => fs::write(p, if on { "1" } else { "0" }),
            Led::Gpio(g) => g.set(if on { Level::High } else { Level::Low }),
        }
    }
}

impl Drop for Led {
    fn drop(&mut self) {
        let _ = self.set(false);
    }
}
