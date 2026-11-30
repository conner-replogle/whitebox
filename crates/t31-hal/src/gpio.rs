//! sysfs GPIO (`/sys/class/gpio`). The 3.10 kernel has no gpiochip cdev.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Low,
    High,
}

/// An output GPIO. Exports the pin if needed and unexports it on drop only if
/// we were the ones who exported it.
pub struct Gpio {
    num: u32,
    value: File,
    exported_by_us: bool,
}

impl Gpio {
    pub fn output(num: u32, initial: Level) -> io::Result<Gpio> {
        let dir = PathBuf::from(format!("/sys/class/gpio/gpio{num}"));
        let mut exported_by_us = false;
        if !dir.exists() {
            fs::write("/sys/class/gpio/export", num.to_string())?;
            exported_by_us = true;
        }
        // Writing "low"/"high" sets direction and initial level atomically.
        let init = if initial == Level::High {
            "high"
        } else {
            "low"
        };
        fs::write(dir.join("direction"), init)?;
        let value = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("value"))?;
        Ok(Gpio {
            num,
            value,
            exported_by_us,
        })
    }

    pub fn number(&self) -> u32 {
        self.num
    }

    pub fn set(&mut self, level: Level) -> io::Result<()> {
        self.value.seek(SeekFrom::Start(0))?;
        self.value
            .write_all(if level == Level::High { b"1" } else { b"0" })
    }
}

impl Drop for Gpio {
    fn drop(&mut self) {
        if self.exported_by_us {
            let _ = fs::write("/sys/class/gpio/unexport", self.num.to_string());
        }
    }
}
