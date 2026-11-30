use std::cell::Cell;
use std::ffi::CStr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use imp_sys as sys;

use crate::error::{check, teardown, usage, Result};
use crate::sensor::Sensor;

/// libimp may be initialised once per process. Its `System_Exit` path is not
/// trusted to leave the hardware re-initialisable (raptor re-execs instead),
/// so after the first `System` is created this flag never clears.
static CLAIMED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct SystemConfig {
    pub sensor: Sensor,
    /// OSD memory pool, must be set before `IMP_System_Init`. 0 = don't set.
    pub osd_pool_bytes: u32,
}

/// Progress of bring-up, so a partial failure (or Drop) undoes exactly what ran.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Stage {
    None = 0,
    IspOpen,
    SensorAdded,
    SensorEnabled,
    SystemInit,
    Tuning,
}

pub(crate) struct SystemInner {
    sensor: Cell<sys::IMPSensorInfo>,
    stage: Cell<Stage>,
}

impl Drop for SystemInner {
    fn drop(&mut self) {
        // Reverse of bring-up. Every child (FrameSource, Encoder, Binding, ...)
        // holds an Rc to this, so by the time we run they are all gone.
        let s = self.stage.get();
        unsafe {
            if s >= Stage::Tuning {
                teardown("IMP_ISP_DisableTuning", sys::IMP_ISP_DisableTuning());
            }
            if s >= Stage::SystemInit {
                teardown("IMP_System_Exit", sys::IMP_System_Exit());
            }
            if s >= Stage::SensorEnabled {
                teardown("IMP_ISP_DisableSensor", sys::IMP_ISP_DisableSensor());
            }
            if s >= Stage::SensorAdded {
                let mut info = self.sensor.get();
                teardown("IMP_ISP_DelSensor", sys::IMP_ISP_DelSensor(&mut info));
            }
            if s >= Stage::IspOpen {
                teardown("IMP_ISP_Close", sys::IMP_ISP_Close());
            }
        }
        log::debug!("imp: system torn down");
    }
}

/// The root of the libimp object graph: ISP + sensor + system.
///
/// Not `Send`/`Sync` (libimp has a single owner). Cheap to clone; every clone
/// and every child keeps the system alive until the last one drops.
#[derive(Clone)]
pub struct System {
    pub(crate) inner: Rc<SystemInner>,
}

impl System {
    /// Bring up ISP → sensor → system → ISP tuning. Fails if libimp was
    /// already initialised in this process.
    pub fn init(cfg: &SystemConfig) -> Result<System> {
        if CLAIMED.swap(true, Ordering::SeqCst) {
            return Err(usage(
                "System::init: libimp already initialised in this process",
            ));
        }
        let inner = Rc::new(SystemInner {
            sensor: Cell::new(cfg.sensor.to_raw()?),
            stage: Cell::new(Stage::None),
        });
        // On any `?` below, `inner` drops and undoes the completed stages.
        unsafe {
            check("IMP_ISP_Open", sys::IMP_ISP_Open())?;
            inner.stage.set(Stage::IspOpen);

            let mut info = inner.sensor.get();
            check("IMP_ISP_AddSensor", sys::IMP_ISP_AddSensor(&mut info))?;
            inner.stage.set(Stage::SensorAdded);

            check("IMP_ISP_EnableSensor", sys::IMP_ISP_EnableSensor())?;
            inner.stage.set(Stage::SensorEnabled);

            if cfg.osd_pool_bytes > 0 {
                check(
                    "IMP_OSD_SetPoolSize",
                    sys::IMP_OSD_SetPoolSize(cfg.osd_pool_bytes as i32),
                )?;
            }
            check("IMP_System_Init", sys::IMP_System_Init())?;
            inner.stage.set(Stage::SystemInit);

            check("IMP_ISP_EnableTuning", sys::IMP_ISP_EnableTuning())?;
            inner.stage.set(Stage::Tuning);
        }
        log::info!(
            "imp: system up ({}, sdk {})",
            cfg.sensor.name,
            version().unwrap_or_default()
        );
        Ok(System { inner })
    }
}

/// libimp's version string, e.g. `IMP-1.1.6`.
pub fn version() -> Option<String> {
    let mut v = sys::IMPVersion::default();
    let ok = unsafe { sys::IMP_System_GetVersion(&mut v) } == 0;
    ok.then(|| {
        // SAFETY: `chr` is a NUL-terminated fixed buffer filled by libimp.
        unsafe { CStr::from_ptr(v.aVersion.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    })
}

/// Encoder-side timestamps are in microseconds on libimp's clock.
pub fn timestamp_us() -> i64 {
    unsafe { sys::IMP_System_GetTimeStamp() as i64 }
}
