//! Reference pin map for Ingenic T31 boards (from thingino's board config).

/// Reference Ingenic T31X board pin map (T31X, GC2053, ATBM6031).
pub struct T31Board;

impl T31Board {
    /// IR-cut filter H-bridge pins: (A, B). Pulse A=1,B=0 for day.
    pub const IRCUT: (u32, u32) = (50, 49);
    /// 850 nm IR illuminator, active high.
    pub const IR_LED: u32 = 60;
    /// Status LEDs (LED class names).
    pub const LED_BLUE: &'static str = "led_b";
    pub const LED_RED: &'static str = "led_r";
    /// Reset button: gpio-keys, GPIO 6 active-low, reports KEY_ENTER.
    pub const BUTTON_KEY: u16 = 28;
    /// Speaker amp GPIO (owned by the kernel audio driver; do not touch).
    pub const SPEAKER_AMP: u32 = 7;
    /// IR-cut switching pulse. 10 ms is unreliable on some T31 boards.
    pub const IRCUT_PULSE_MS: u64 = 100;
}
