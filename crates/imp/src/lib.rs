//! Safe Rust SDK over Ingenic `libimp` (T31, SDK 1.1.6) for the Wyze Cam Pan v3.
//!
//! # Safety model
//! * **Ownership graph.** Every handle holds an `Rc` to what it depends on
//!   (`Encoder` → `EncoderGroup` → `System`, `Binding` → `FrameSource` +
//!   `EncoderGroup`). A parent can never be torn down before its children,
//!   in any drop order.
//! * **Vendor teardown order is enforced in `Drop`.** The source is stopped
//!   before anything downstream is unbound or destroyed, whichever object
//!   goes first. Teardown never aborts on error: it logs and continues.
//! * **Single owner.** Handles are `!Send`/`!Sync`; libimp is driven from one
//!   thread. `System::init` succeeds once per process.
//! * **Zero-copy frames.** [`Encoder::get_stream`] returns a [`Stream`] that
//!   borrows encoder memory (`&mut` on the channel: one frame outstanding,
//!   released in order) and calls `ReleaseStream` on drop.
//!
//! # Bring-up
//! ```ignore
//! let sys  = imp::System::init(&imp::SystemConfig { sensor: imp::Sensor::detect()?, osd_pool_bytes: 0 })?;
//! let fs   = imp::FrameSource::new(&sys, 0, &imp::FrameSourceConfig::main_1080p(30))?;
//! let grp  = imp::EncoderGroup::new(&sys, 0)?;
//! let mut enc = imp::Encoder::new(&grp, 0, &imp::VideoConfig::h264(1920, 1080, 30, 2000))?;
//! let _b   = imp::Binding::new(&fs, &grp)?;
//! enc.start()?;
//! fs.enable()?;
//! while let Some(frame) = enc.get_stream(true)? { /* frame.contiguous() */ }
//! ```

mod audio;
mod bind;
mod encoder;
mod error;
mod framesource;
mod isp;
mod ivs;
mod sensor;
mod system;

pub use audio::{AudioConfig, AudioFrame, AudioIn, AudioOut};
pub use bind::{BindPoint, Binding};
pub use encoder::{Codec, Encoder, EncoderGroup, Pack, Profile, RateControl, Stream, VideoConfig};
pub use error::{Error, Result};
pub use framesource::{FrameSource, FrameSourceConfig};
pub use isp::{AntiFlicker, Exposure, Flip, Isp, RunningMode};
pub use ivs::{BlockMap, BlockMotionConfig, BlockMotionDetector, IvsGroup, MotionConfig, MotionDetector, MotionResult, BLOCK, MAX_ZONES};
pub use sensor::Sensor;
pub use system::{timestamp_us, version, System, SystemConfig};
