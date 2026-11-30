use wb_core::{DayNight, LightLevel, NightVision, Result};

use crate::error;

/// IR-cut filter + 850 nm illuminator + ISP running mode, switched together.
pub struct PanV3Night {
    ircut: t31_hal::IrCut,
    illuminator: t31_hal::Led,
    isp: imp::Isp,
    mode: Option<DayNight>,
}

impl PanV3Night {
    pub(crate) fn open(isp: imp::Isp) -> Result<Self> {
        Ok(Self {
            ircut: t31_hal::IrCut::pan_v3()?,
            illuminator: t31_hal::Led::ir_illuminator()?,
            isp,
            mode: None,
        })
    }
}

impl NightVision for PanV3Night {
    fn set_mode(&mut self, mode: DayNight) -> Result<()> {
        match mode {
            // Night: filter out, then IR on, then ISP night processing.
            DayNight::Night => {
                self.ircut.set(t31_hal::FilterMode::Night)?;
                self.illuminator.set(true)?;
                self.isp
                    .set_running_mode(imp::RunningMode::Night)
                    .map_err(error::imp)?;
            }
            // Day: IR off first, filter in, colour processing.
            DayNight::Day => {
                self.illuminator.set(false)?;
                self.ircut.set(t31_hal::FilterMode::Day)?;
                self.isp
                    .set_running_mode(imp::RunningMode::Day)
                    .map_err(error::imp)?;
            }
        }
        self.mode = Some(mode);
        Ok(())
    }

    fn mode(&self) -> Option<DayNight> {
        self.mode
    }

    fn light_level(&self) -> Result<LightLevel> {
        let e = self.isp.exposure().map_err(error::imp)?;
        Ok(LightLevel {
            luma: e.luma,
            gain: e.total_gain,
        })
    }
}
