//! ISP tuning: day/night mode, exposure readout, image controls, flip.
//! Only obtainable from a live [`System`] (tuning is enabled during init).
use std::rc::Rc;

use imp_sys as sys;

use crate::error::{check, Result};
use crate::system::{System, SystemInner};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningMode {
    /// Colour processing.
    Day,
    /// Night processing (monochrome, tuned for IR illumination).
    Night,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flip {
    None,
    Horizontal,
    Vertical,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AntiFlicker {
    Off,
    Hz50,
    Hz60,
}

/// A snapshot of auto-exposure state, used for day/night decisions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Exposure {
    /// Mean scene luma as seen by AE (0..255).
    pub luma: i32,
    /// Combined sensor+ISP gain (vendor units; rises sharply in the dark).
    pub total_gain: u32,
    /// Exposure value and its log2 form.
    pub ev: u32,
    pub ev_log2: u32,
    /// Integration time in µs.
    pub exposure_us: u32,
    pub again: u32,
    pub dgain: u32,
}

/// Global auto-white-balance statistics (`IMP_ISP_Tuning_GetWB_Statis`).
/// Under pure 850 nm IR illumination, `rgain` and `bgain` settle near a
/// sensor-specific neutral anchor; visible ambient light pulls them away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WbStatis {
    pub rgain: u16,
    pub bgain: u16,
}

/// Handle to ISP tuning. Keeps the system alive.
#[derive(Clone)]
pub struct Isp {
    _sys: Rc<SystemInner>,
}

impl System {
    pub fn isp(&self) -> Isp {
        Isp {
            _sys: self.inner.clone(),
        }
    }
}

impl Isp {
    pub fn set_running_mode(&self, mode: RunningMode) -> Result<()> {
        let m = match mode {
            RunningMode::Day => sys::IMPISP_RUNNING_MODE_DAY,
            RunningMode::Night => sys::IMPISP_RUNNING_MODE_NIGHT,
        };
        check("IMP_ISP_Tuning_SetISPRunningMode", unsafe {
            sys::IMP_ISP_Tuning_SetISPRunningMode(m)
        })
    }

    pub fn running_mode(&self) -> Result<RunningMode> {
        let mut m: sys::IMPISPRunningMode = 0;
        check("IMP_ISP_Tuning_GetISPRunningMode", unsafe {
            sys::IMP_ISP_Tuning_GetISPRunningMode(&mut m)
        })?;
        Ok(if m == sys::IMPISP_RUNNING_MODE_NIGHT {
            RunningMode::Night
        } else {
            RunningMode::Day
        })
    }

    pub fn exposure(&self) -> Result<Exposure> {
        let mut e = Exposure::default();
        let mut ev = sys::IMPISPEVAttr::default();
        unsafe {
            check(
                "IMP_ISP_Tuning_GetAeLuma",
                sys::IMP_ISP_Tuning_GetAeLuma(&mut e.luma),
            )?;
            check(
                "IMP_ISP_Tuning_GetTotalGain",
                sys::IMP_ISP_Tuning_GetTotalGain(&mut e.total_gain),
            )?;
            check(
                "IMP_ISP_Tuning_GetEVAttr",
                sys::IMP_ISP_Tuning_GetEVAttr(&mut ev),
            )?;
        }
        e.ev = ev.ev;
        e.ev_log2 = ev.ev_log2;
        e.exposure_us = ev.expr_us;
        e.again = ev.again;
        e.dgain = ev.dgain;
        Ok(e)
    }

    pub fn wb_statis(&self) -> Result<WbStatis> {
        let mut wb = sys::IMPISPWB::default();
        check("IMP_ISP_Tuning_GetWB_Statis", unsafe {
            sys::IMP_ISP_Tuning_GetWB_Statis(&mut wb)
        })?;
        Ok(WbStatis {
            rgain: wb.rgain,
            bgain: wb.bgain,
        })
    }

    pub fn set_flip(&self, flip: Flip) -> Result<()> {
        let f = match flip {
            Flip::None => sys::IMPISP_FLIP_NORMAL_MODE,
            Flip::Horizontal => sys::IMPISP_FLIP_H_MODE,
            Flip::Vertical => sys::IMPISP_FLIP_V_MODE,
            Flip::Both => sys::IMPISP_FLIP_HV_MODE,
        };
        check("IMP_ISP_Tuning_SetHVFLIP", unsafe {
            sys::IMP_ISP_Tuning_SetHVFLIP(f)
        })
    }

    pub fn set_anti_flicker(&self, af: AntiFlicker) -> Result<()> {
        let a = match af {
            AntiFlicker::Off => sys::IMPISP_ANTIFLICKER_DISABLE,
            AntiFlicker::Hz50 => sys::IMPISP_ANTIFLICKER_50HZ,
            AntiFlicker::Hz60 => sys::IMPISP_ANTIFLICKER_60HZ,
        };
        check("IMP_ISP_Tuning_SetAntiFlickerAttr", unsafe {
            sys::IMP_ISP_Tuning_SetAntiFlickerAttr(a)
        })
    }

    /// Auto-exposure target compensation (0..=255; the sensor's default is
    /// usually near 128). Lower makes AE aim darker, e.g. to read a bright
    /// phone screen in a dark room.
    pub fn set_ae_comp(&self, comp: u8) -> Result<()> {
        check("IMP_ISP_Tuning_SetAeComp", unsafe { sys::IMP_ISP_Tuning_SetAeComp(comp as i32) })
    }

    pub fn ae_comp(&self) -> Result<u8> {
        let mut c: i32 = 0;
        check("IMP_ISP_Tuning_GetAeComp", unsafe { sys::IMP_ISP_Tuning_GetAeComp(&mut c) })?;
        Ok(c.clamp(0, 255) as u8)
    }

    /// Image controls, 0..=255 with 128 neutral.
    pub fn set_brightness(&self, v: u8) -> Result<()> {
        check("IMP_ISP_Tuning_SetBrightness", unsafe {
            sys::IMP_ISP_Tuning_SetBrightness(v)
        })
    }
    pub fn set_contrast(&self, v: u8) -> Result<()> {
        check("IMP_ISP_Tuning_SetContrast", unsafe {
            sys::IMP_ISP_Tuning_SetContrast(v)
        })
    }
    pub fn set_saturation(&self, v: u8) -> Result<()> {
        check("IMP_ISP_Tuning_SetSaturation", unsafe {
            sys::IMP_ISP_Tuning_SetSaturation(v)
        })
    }
    pub fn set_sharpness(&self, v: u8) -> Result<()> {
        check("IMP_ISP_Tuning_SetSharpness", unsafe {
            sys::IMP_ISP_Tuning_SetSharpness(v)
        })
    }

    pub fn set_sensor_fps(&self, fps: u32) -> Result<()> {
        check("IMP_ISP_Tuning_SetSensorFPS", unsafe {
            sys::IMP_ISP_Tuning_SetSensorFPS(fps, 1)
        })
    }
}
