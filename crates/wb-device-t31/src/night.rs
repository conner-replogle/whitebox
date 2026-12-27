use wb_core::{DayNight, LightLevel, NightVision, Result};

use crate::error;

/// IR-cut filter + 850 nm illuminator + ISP running mode, switched together.
pub struct T31Night {
    ircut: t31_hal::IrCut,
    illuminator: t31_hal::Led,
    isp: imp::Isp,
    mode: Option<DayNight>,
}

impl T31Night {
    pub(crate) fn open(isp: imp::Isp) -> Result<Self> {
        Ok(Self {
            ircut: t31_hal::IrCut::t31()?,
            illuminator: t31_hal::Led::ir_illuminator()?,
            isp,
            mode: None,
        })
    }
}

impl NightVision for T31Night {
    fn set_mode(&mut self, mode: DayNight) -> Result<()> {
        match mode {
            // Night: ISP monochrome first (avoids a magenta flash), then
            // remove the IR-cut filter, then turn on the 850 nm illuminator.
            DayNight::Night => {
                self.isp
                    .set_running_mode(imp::RunningMode::Night)
                    .map_err(error::imp)?;
                self.ircut.set(t31_hal::FilterMode::Night)?;
                self.illuminator.set(true)?;
            }
            // Day: IR off first, filter in, then colour processing.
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
        let wb = self.isp.wb_statis().map_err(error::imp)?;
        Ok(LightLevel {
            ev: e.ev,
            rgain: wb.rgain,
            bgain: wb.bgain,
            luma: e.luma,
            gain: e.total_gain,
        })
    }
}
