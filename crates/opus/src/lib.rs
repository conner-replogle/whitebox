//! Minimal safe Opus (libopus 1.6.x ABI): encoder + decoder, RAII.
//! Hand-written bindings for the handful of stable libopus entry points.
use std::ffi::c_int;
use std::fmt;
use std::marker::PhantomData;

mod ffi {
    use std::ffi::c_int;
    #[repr(C)]
    pub struct OpusEncoder {
        _p: [u8; 0],
    }
    #[repr(C)]
    pub struct OpusDecoder {
        _p: [u8; 0],
    }
    unsafe extern "C" {
        pub fn opus_encoder_create(
            fs: i32,
            channels: c_int,
            application: c_int,
            error: *mut c_int,
        ) -> *mut OpusEncoder;
        pub fn opus_encoder_destroy(st: *mut OpusEncoder);
        pub fn opus_encode(
            st: *mut OpusEncoder,
            pcm: *const i16,
            frame_size: c_int,
            data: *mut u8,
            max: i32,
        ) -> i32;
        pub fn opus_encoder_ctl(st: *mut OpusEncoder, request: c_int, ...) -> c_int;
        pub fn opus_decoder_create(fs: i32, channels: c_int, error: *mut c_int)
            -> *mut OpusDecoder;
        pub fn opus_decoder_destroy(st: *mut OpusDecoder);
        pub fn opus_decode(
            st: *mut OpusDecoder,
            data: *const u8,
            len: i32,
            pcm: *mut i16,
            frame_size: c_int,
            fec: c_int,
        ) -> c_int;
    }
}

const SET_BITRATE: c_int = 4002;
const SET_VBR: c_int = 4006;
const SET_COMPLEXITY: c_int = 4010;
const SET_INBAND_FEC: c_int = 4012;
const SET_PACKET_LOSS_PERC: c_int = 4014;
const SET_DTX: c_int = 4016;
const SET_SIGNAL: c_int = 4024;
const SIGNAL_VOICE: c_int = 3001;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub i32);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "opus error {}", self.0)
    }
}
impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Application {
    /// Speech-optimised, best for a camera mic.
    Voip = 2048,
    /// Lowest algorithmic delay (no SILK speech mode).
    LowDelay = 2051,
}

#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    pub sample_rate: u32,
    pub channels: u8,
    pub application: Application,
    pub bitrate: u32,
    /// 0 (cheapest) ..= 10.
    pub complexity: u8,
    /// In-band forward error correction (helps on lossy Wi-Fi).
    pub fec: bool,
    /// Expected loss %, tunes FEC.
    pub expected_loss_pct: u8,
    /// Discontinuous transmission (silence → tiny packets).
    pub dtx: bool,
}

impl EncoderConfig {
    /// 16 kHz mono for WebRTC + recording: LowDelay (CELT, 5 ms lookahead vs
    /// 10 ms SILK), 24 kbps. Measured on T31 MIPS32: 498 µs/frame (2.5% CPU)
    /// at complexity 0 vs 1794 µs/frame (9.0% CPU) for VoIP complexity 3.
    pub fn voice_16k(complexity: u8) -> Self {
        Self {
            sample_rate: 16_000,
            channels: 1,
            application: Application::LowDelay,
            bitrate: 24_000,
            complexity,
            fec: false,
            expected_loss_pct: 5,
            dtx: false,
        }
    }
}

/// An Opus encoder. Not `Send` (owned by the media loop).
pub struct Encoder {
    st: *mut ffi::OpusEncoder,
    channels: u8,
    _not_send: PhantomData<*const ()>,
}

impl Encoder {
    pub fn new(cfg: &EncoderConfig) -> Result<Encoder> {
        let mut err = 0;
        // SAFETY: plain constructor; we check the error and null.
        let st = unsafe {
            ffi::opus_encoder_create(
                cfg.sample_rate as i32,
                cfg.channels as c_int,
                cfg.application as c_int,
                &mut err,
            )
        };
        if st.is_null() || err != 0 {
            return Err(Error(err));
        }
        let e = Encoder {
            st,
            channels: cfg.channels,
            _not_send: PhantomData,
        };
        e.ctl(SET_BITRATE, cfg.bitrate as i32)?;
        e.ctl(SET_VBR, 1)?;
        e.ctl(SET_COMPLEXITY, cfg.complexity.min(10) as i32)?;
        e.ctl(SET_SIGNAL, SIGNAL_VOICE)?;
        e.ctl(SET_INBAND_FEC, cfg.fec as i32)?;
        e.ctl(SET_PACKET_LOSS_PERC, cfg.expected_loss_pct.min(100) as i32)?;
        e.ctl(SET_DTX, cfg.dtx as i32)?;
        Ok(e)
    }

    fn ctl(&self, request: c_int, value: i32) -> Result<()> {
        // SAFETY: every request used here takes exactly one opus_int32 argument.
        let r = unsafe { ffi::opus_encoder_ctl(self.st, request, value) };
        if r == 0 {
            Ok(())
        } else {
            Err(Error(r))
        }
    }

    pub fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        self.ctl(SET_BITRATE, bps as i32)
    }

    /// Enable or disable in-band FEC (useful over lossy WebRTC; unneeded when
    /// only recording to the SD card).
    pub fn set_inband_fec(&mut self, on: bool) -> Result<()> {
        self.ctl(SET_INBAND_FEC, on as i32)
    }

    /// Encode one frame (2.5/5/10/20/40/60 ms of interleaved PCM) into `out`,
    /// returning the packet length. `out` should be ≥ 1275 bytes per frame.
    pub fn encode(&mut self, pcm: &[i16], out: &mut [u8]) -> Result<usize> {
        let frame_size = pcm.len() / self.channels as usize;
        // SAFETY: pcm holds frame_size*channels samples; out is writable for its length.
        let n = unsafe {
            ffi::opus_encode(
                self.st,
                pcm.as_ptr(),
                frame_size as c_int,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        };
        if n < 0 {
            Err(Error(n))
        } else {
            Ok(n as usize)
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create, destroyed once.
        unsafe { ffi::opus_encoder_destroy(self.st) }
    }
}

/// An Opus decoder (talk-back: browser → camera speaker).
pub struct Decoder {
    st: *mut ffi::OpusDecoder,
    channels: u8,
    _not_send: PhantomData<*const ()>,
}

impl Decoder {
    pub fn new(sample_rate: u32, channels: u8) -> Result<Decoder> {
        let mut err = 0;
        // SAFETY: plain constructor; we check the error and null.
        let st =
            unsafe { ffi::opus_decoder_create(sample_rate as i32, channels as c_int, &mut err) };
        if st.is_null() || err != 0 {
            return Err(Error(err));
        }
        Ok(Decoder {
            st,
            channels,
            _not_send: PhantomData,
        })
    }

    /// Decode a packet (or `None` for a lost packet → concealment) into `pcm`,
    /// returning samples per channel written.
    pub fn decode(&mut self, packet: Option<&[u8]>, pcm: &mut [i16]) -> Result<usize> {
        let (ptr, len) = packet.map_or((core::ptr::null(), 0), |p| (p.as_ptr(), p.len() as i32));
        let frame_size = pcm.len() / self.channels as usize;
        // SAFETY: pcm has room for frame_size*channels samples; packet valid for len.
        let n = unsafe {
            ffi::opus_decode(self.st, ptr, len, pcm.as_mut_ptr(), frame_size as c_int, 0)
        };
        if n < 0 {
            Err(Error(n))
        } else {
            Ok(n as usize)
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { ffi::opus_decoder_destroy(self.st) }
    }
}
