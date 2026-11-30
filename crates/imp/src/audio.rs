//! Audio in (analog mic, AI device 1) and out (speaker, AO device 0).
//!
//! Independent of [`System`](crate::System): libimp audio works without the
//! video system, and may be closed and reopened in-process (e.g. to change
//! rate). Each device has one owner at a time. The speaker amp GPIO is driven
//! by the kernel audio driver when output opens/closes.
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};

use imp_sys as sys;

use crate::error::{check, teardown, usage, Result};

const AI_DEV: i32 = 1; // T31 analog mic
const AI_CHN: i32 = 0;
const AO_DEV: i32 = 0;
const AO_CHN: i32 = 0;

static AI_OPEN: AtomicBool = AtomicBool::new(false);
static AO_OPEN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy)]
pub struct AudioConfig {
    /// 8000, 16000, 24000, 32000, 44100 or 48000.
    pub sample_rate: u32,
    /// Samples per frame (mono). 20 ms = rate / 50.
    pub samples_per_frame: u32,
    /// Frames buffered by libimp.
    pub depth: u32,
}

impl AudioConfig {
    /// 16 kHz mono, 20 ms frames (raptor's default; good for Opus VoIP).
    pub fn voice_16k() -> Self {
        Self {
            sample_rate: 16_000,
            samples_per_frame: 320,
            depth: 20,
        }
    }

    fn io_attr(&self) -> Result<sys::IMPAudioIOAttr> {
        if !matches!(
            self.sample_rate,
            8000 | 16000 | 24000 | 32000 | 44100 | 48000
        ) {
            return Err(usage("AudioConfig: unsupported sample rate"));
        }
        if self.samples_per_frame == 0 || self.depth == 0 {
            return Err(usage(
                "AudioConfig: samples_per_frame and depth must be > 0",
            ));
        }
        Ok(sys::IMPAudioIOAttr {
            samplerate: self.sample_rate as sys::IMPAudioSampleRate,
            bitwidth: sys::AUDIO_BIT_WIDTH_16,
            soundmode: sys::AUDIO_SOUND_MODE_MONO,
            frmNum: self.depth as i32,
            numPerFrm: self.samples_per_frame as i32,
            chnCnt: 1,
        })
    }
}

/// Claims a device flag for the lifetime of the guard.
struct Claim(&'static AtomicBool);
impl Claim {
    fn take(flag: &'static AtomicBool, what: &'static str) -> Result<Claim> {
        if flag.swap(true, Ordering::SeqCst) {
            Err(usage(what))
        } else {
            Ok(Claim(flag))
        }
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// ─────────────────────────────── input ───────────────────────────────

/// Microphone capture. 16-bit mono PCM frames, borrowed from libimp.
pub struct AudioIn {
    cfg: AudioConfig,
    enabled_chn: bool,
    _claim: Claim,
    _not_send: PhantomData<*const ()>,
}

impl AudioIn {
    pub fn open(cfg: &AudioConfig) -> Result<AudioIn> {
        let claim = Claim::take(&AI_OPEN, "AudioIn: already open")?;
        let mut attr = cfg.io_attr()?;
        unsafe {
            check(
                "IMP_AI_SetPubAttr",
                sys::IMP_AI_SetPubAttr(AI_DEV, &mut attr),
            )?;
            check("IMP_AI_Enable", sys::IMP_AI_Enable(AI_DEV))?;
        }
        // From here Drop disables the device on failure.
        let mut me = AudioIn {
            cfg: *cfg,
            enabled_chn: false,
            _claim: claim,
            _not_send: PhantomData,
        };
        let mut p = sys::IMPAudioIChnParam {
            usrFrmDepth: cfg.depth as i32,
            Rev: 0,
        };
        unsafe {
            check(
                "IMP_AI_SetChnParam",
                sys::IMP_AI_SetChnParam(AI_DEV, AI_CHN, &mut p),
            )?;
            check("IMP_AI_EnableChn", sys::IMP_AI_EnableChn(AI_DEV, AI_CHN))?;
        }
        me.enabled_chn = true;
        log::debug!(
            "imp: audio in {} Hz, {} samples/frame",
            cfg.sample_rate,
            cfg.samples_per_frame
        );
        Ok(me)
    }

    pub fn config(&self) -> AudioConfig {
        self.cfg
    }

    /// Input volume, -30..=120 (vendor dB-ish scale; 60 ≈ unity).
    pub fn set_volume(&self, vol: i32) -> Result<()> {
        check("IMP_AI_SetVol", unsafe {
            sys::IMP_AI_SetVol(AI_DEV, AI_CHN, vol.clamp(-30, 120))
        })
    }

    /// Analog gain, 0..=31.
    pub fn set_gain(&self, gain: i32) -> Result<()> {
        check("IMP_AI_SetGain", unsafe {
            sys::IMP_AI_SetGain(AI_DEV, AI_CHN, gain.clamp(0, 31))
        })
    }

    /// Next frame, waiting up to `timeout_ms`. `Ok(None)` if none is ready.
    /// The frame borrows libimp memory until dropped.
    ///
    /// Vendor quirk handled here: `IMP_AI_PollingFrame(.., 0)` does not mean
    /// "don't wait"; it blocks until the next frame (~20-80 ms). With
    /// `timeout_ms == 0` we skip polling and use a non-blocking `GetFrame`.
    pub fn read(&mut self, timeout_ms: u32) -> Result<Option<AudioFrame<'_>>> {
        if timeout_ms > 0 && unsafe { sys::IMP_AI_PollingFrame(AI_DEV, AI_CHN, timeout_ms) } != 0 {
            return Ok(None);
        }
        let mut raw = sys::IMPAudioFrame::default();
        let r = unsafe { sys::IMP_AI_GetFrame(AI_DEV, AI_CHN, &mut raw, sys::NOBLOCK) };
        if r != 0 || raw.virAddr.is_null() || raw.len <= 0 {
            return Ok(None);
        }
        Ok(Some(AudioFrame {
            raw,
            _src: PhantomData,
        }))
    }
}

impl Drop for AudioIn {
    fn drop(&mut self) {
        unsafe {
            if self.enabled_chn {
                teardown("IMP_AI_DisableChn", sys::IMP_AI_DisableChn(AI_DEV, AI_CHN));
            }
            teardown("IMP_AI_Disable", sys::IMP_AI_Disable(AI_DEV));
        }
    }
}

/// One captured PCM frame (16-bit mono), released back to libimp on drop.
pub struct AudioFrame<'a> {
    raw: sys::IMPAudioFrame,
    _src: PhantomData<&'a mut AudioIn>,
}

impl AudioFrame<'_> {
    pub fn samples(&self) -> &[i16] {
        if self.raw.virAddr.is_null() || self.raw.len <= 0 {
            return &[];
        }
        // SAFETY: libimp hands us `len` bytes of 16-bit PCM at virAddr,
        // valid until ReleaseFrame (our Drop). The buffer is 4-byte aligned.
        unsafe {
            core::slice::from_raw_parts(self.raw.virAddr as *const i16, self.raw.len as usize / 2)
        }
    }

    /// Capture timestamp, µs (libimp clock).
    pub fn timestamp_us(&self) -> i64 {
        self.raw.timeStamp
    }

    pub fn seq(&self) -> i32 {
        self.raw.seq
    }
}

impl Drop for AudioFrame<'_> {
    fn drop(&mut self) {
        teardown("IMP_AI_ReleaseFrame", unsafe {
            sys::IMP_AI_ReleaseFrame(AI_DEV, AI_CHN, &mut self.raw)
        });
    }
}

// ─────────────────────────────── output ──────────────────────────────

/// Speaker playback, 16-bit mono PCM.
pub struct AudioOut {
    cfg: AudioConfig,
    enabled_chn: bool,
    _claim: Claim,
    _not_send: PhantomData<*const ()>,
}

impl AudioOut {
    pub fn open(cfg: &AudioConfig) -> Result<AudioOut> {
        let claim = Claim::take(&AO_OPEN, "AudioOut: already open")?;
        let mut attr = cfg.io_attr()?;
        unsafe {
            check(
                "IMP_AO_SetPubAttr",
                sys::IMP_AO_SetPubAttr(AO_DEV, &mut attr),
            )?;
            check("IMP_AO_Enable", sys::IMP_AO_Enable(AO_DEV))?;
        }
        let mut me = AudioOut {
            cfg: *cfg,
            enabled_chn: false,
            _claim: claim,
            _not_send: PhantomData,
        };
        check("IMP_AO_EnableChn", unsafe {
            sys::IMP_AO_EnableChn(AO_DEV, AO_CHN)
        })?;
        me.enabled_chn = true;
        log::debug!("imp: audio out {} Hz", cfg.sample_rate);
        Ok(me)
    }

    pub fn config(&self) -> AudioConfig {
        self.cfg
    }

    /// Output volume, -30..=120.
    pub fn set_volume(&self, vol: i32) -> Result<()> {
        check("IMP_AO_SetVol", unsafe {
            sys::IMP_AO_SetVol(AO_DEV, AO_CHN, vol.clamp(-30, 120))
        })
    }

    /// Output gain, 0..=31.
    pub fn set_gain(&self, gain: i32) -> Result<()> {
        check("IMP_AO_SetGain", unsafe {
            sys::IMP_AO_SetGain(AO_DEV, AO_CHN, gain.clamp(0, 31))
        })
    }

    /// Queue PCM for playback. `block` waits for buffer space; otherwise a
    /// full buffer returns an error (drop the audio rather than stall).
    pub fn write(&mut self, pcm: &[i16], block: bool) -> Result<()> {
        if pcm.is_empty() {
            return Ok(());
        }
        let mut f = sys::IMPAudioFrame {
            bitwidth: sys::AUDIO_BIT_WIDTH_16,
            soundmode: sys::AUDIO_SOUND_MODE_MONO,
            // libimp copies the data into its ring; it never writes through this.
            virAddr: pcm.as_ptr() as *mut u32,
            phyAddr: 0,
            timeStamp: 0,
            seq: 0,
            len: (pcm.len() * 2) as i32,
        };
        let b = if block { sys::BLOCK } else { sys::NOBLOCK };
        check("IMP_AO_SendFrame", unsafe {
            sys::IMP_AO_SendFrame(AO_DEV, AO_CHN, &mut f, b)
        })
    }

    /// Drop anything queued but not yet played.
    pub fn clear(&self) -> Result<()> {
        check("IMP_AO_ClearChnBuf", unsafe {
            sys::IMP_AO_ClearChnBuf(AO_DEV, AO_CHN)
        })
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        unsafe {
            if self.enabled_chn {
                teardown("IMP_AO_DisableChn", sys::IMP_AO_DisableChn(AO_DEV, AO_CHN));
            }
            teardown("IMP_AO_Disable", sys::IMP_AO_Disable(AO_DEV));
        }
    }
}
