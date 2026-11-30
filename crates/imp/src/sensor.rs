use std::fs;

use crate::error::{usage, Result};

/// Image sensor description handed to the ISP (`IMPSensorInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sensor {
    /// Driver name, e.g. `gc2053`. Must match the loaded `sensor_<name>_t31.ko`.
    pub name: String,
    /// 7-bit I2C address, e.g. 0x37.
    pub i2c_addr: u16,
    /// I2C adapter number, usually 0.
    pub i2c_adapter: i32,
}

impl Sensor {
    /// Read what the kernel sensor driver detected at boot from
    /// `/proc/jz/sensor/sensor0/{name,i2c_addr,i2c_adapter}`.
    pub fn detect() -> Result<Sensor> {
        let base = "/proc/jz/sensor/sensor0";
        let read =
            |f: &str| fs::read_to_string(format!("{base}/{f}")).map(|s| s.trim().to_string());
        let name =
            read("name").map_err(|_| usage("Sensor::detect: /proc/jz/sensor/sensor0/name"))?;
        let addr = read("i2c_addr").map_err(|_| usage("Sensor::detect: i2c_addr"))?;
        let adapter = read("i2c_adapter").unwrap_or_else(|_| "0".into());
        Ok(Sensor {
            name,
            i2c_addr: parse_int(&addr).ok_or(usage("Sensor::detect: bad i2c_addr"))? as u16,
            i2c_adapter: parse_int(&adapter).unwrap_or(0) as i32,
        })
    }

    pub(crate) fn to_raw(&self) -> Result<imp_sys::IMPSensorInfo> {
        if self.name.is_empty() || self.name.len() >= 20 {
            return Err(usage("Sensor: name must be 1..19 bytes"));
        }
        let mut info = imp_sys::IMPSensorInfo::default();
        copy_cstr(&mut info.name, &self.name);
        info.cbus_type = imp_sys::TX_SENSOR_CONTROL_INTERFACE_I2C;
        // SAFETY: writing the i2c arm of a plain-old-data union we just zeroed.
        unsafe {
            let i2c = &mut info.__bindgen_anon_1.i2c;
            copy_cstr(&mut i2c.type_, &self.name);
            i2c.addr = self.i2c_addr as i32;
            i2c.i2c_adapter_id = self.i2c_adapter;
        }
        Ok(info)
    }
}

fn copy_cstr(dst: &mut [core::ffi::c_char], s: &str) {
    let max = dst.len() - 1;
    for (d, b) in dst.iter_mut().zip(s.bytes().take(max)) {
        *d = b as core::ffi::c_char;
    }
}

fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => i64::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_decimal() {
        assert_eq!(parse_int("0x37"), Some(0x37));
        assert_eq!(parse_int("55\n"), Some(55));
        assert_eq!(parse_int("zz"), None);
    }
}
