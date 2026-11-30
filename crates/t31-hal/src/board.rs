//! Pin map for the Wyze Cam Pan v3 (from thingino's board config).

/// Wyze Cam Pan v3 (T31X, GC2053, ATBM6031).
pub struct PanV3;

impl PanV3 {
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
    /// IR-cut switching pulse. 10 ms is unreliable on some Wyze units.
    pub const IRCUT_PULSE_MS: u64 = 100;
}
