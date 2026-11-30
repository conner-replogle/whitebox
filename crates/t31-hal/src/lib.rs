//! Kernel-interface hardware on the Wyze Cam Pan v3 (Ingenic T31X, thingino
//! kernel 3.10). Nothing here touches libimp: motors are a kernel driver
//! (`/dev/motor`, stepping done in-kernel on a TCU timer), the IR-cut filter,
//! IR LED and status LEDs are sysfs GPIO/LED class, the reset button is an
//! input device, and the watchdog is `/dev/watchdog`.
//!
//! Every handle owns its kernel resource and releases it on drop.

pub mod board;
pub mod button;
pub mod gpio;
pub mod ircut;
pub mod led;
pub mod motor;
pub mod watchdog;

pub use board::PanV3;
pub use button::{Button, ButtonEvent};
pub use gpio::{Gpio, Level};
pub use ircut::{FilterMode, IrCut};
pub use led::Led;
pub use motor::{MotorStatus, Motors};
pub use watchdog::Watchdog;
