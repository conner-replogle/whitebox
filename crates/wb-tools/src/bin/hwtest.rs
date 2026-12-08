//! Exercise every t31-hal device once, safely:
//!   motors: small relative pan/tilt move and back, report positions
//!   ircut:  night then day (audible click)
//!   IR LED + status LEDs: blink
//!   button: report presses for a few seconds
//! Requires motors-daemon to be stopped (kill it; do NOT rmmod motor).
use std::thread::sleep;
use std::time::{Duration, Instant};

use t31_hal::{Button, FilterMode, IrCut, Led, Motors, T31Board};

fn main() {
    wb_core::logger::init();
    let only = std::env::args().nth(1);
    let want = |s: &str| only.as_deref().map_or(true, |o| o == s);
    if want("motors") {
        report("motors", motors());
    }
    if want("ircut") {
        report("ircut", ircut());
    }
    if want("leds") {
        report("leds", leds());
    }
    if want("button") {
        report("button", button());
    }
}

fn report(name: &str, r: wb_core::Result<()>) {
    match r {
        Ok(()) => log::info!("{name}: OK"),
        Err(e) => log::error!("{name}: {e}"),
    }
}

fn motors() -> wb_core::Result<()> {
    let m = Motors::open()?;
    let start = m.status()?;
    log::info!("motors: start {start:?}");
    m.set_speed(900)?;
    m.move_by(200, 100)?;
    let mid = m.wait_idle(Duration::from_secs(5))?;
    log::info!(
        "motors: after +200/+100 -> pan={} tilt={}",
        mid.pan,
        mid.tilt
    );
    m.move_to(start.pan, start.tilt)?;
    let end = m.wait_idle(Duration::from_secs(5))?;
    log::info!(
        "motors: back -> pan={} tilt={} (start {} {})",
        end.pan,
        end.tilt,
        start.pan,
        start.tilt
    );
    Ok(())
}

fn ircut() -> wb_core::Result<()> {
    let mut ir = IrCut::t31()?;
    ir.set(FilterMode::Night)?;
    log::info!("ircut: night");
    sleep(Duration::from_secs(1));
    ir.set(FilterMode::Day)?;
    log::info!("ircut: day");
    Ok(())
}

fn leds() -> wb_core::Result<()> {
    let mut ir = Led::ir_illuminator()?;
    let mut blue = Led::class(T31Board::LED_BLUE)?;
    let mut red = Led::class(T31Board::LED_RED)?;
    for i in 0..3 {
        ir.set(true)?;
        blue.set(i % 2 == 0)?;
        red.set(i % 2 == 1)?;
        sleep(Duration::from_millis(400));
        ir.set(false)?;
        sleep(Duration::from_millis(400));
    }
    log::info!("leds: blinked IR + blue/red");
    Ok(()) // drops switch everything off
}

fn button() -> wb_core::Result<()> {
    let mut b = Button::open(T31Board::BUTTON_KEY)?;
    log::info!("button: watching fd {} for 5s", b.fd());
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(5) {
        let mut p = libc::pollfd {
            fd: b.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut p, 1, 200) } > 0 {
            if let Some(ev) = b.read()? {
                log::info!("button: {ev:?}");
            }
        }
    }
    Ok(())
}
