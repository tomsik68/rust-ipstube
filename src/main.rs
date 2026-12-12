//! EleksTubeHAX in Rust, first step: IPSTube H401/H402 with a classic ESP32.
//!
//! Shows HH MM SS from the DS1302 RTC on the six ST7789 displays and lights the
//! backlight LEDs. WiFi/NTP, menu, clock faces and MQTT are not ported yet.

mod backlights;
mod ds1302;

use anyhow::anyhow;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use esp_idf_svc::hal::delay::{Ets, FreeRtos};
use esp_idf_svc::hal::gpio::{AnyIOPin, AnyOutputPin, Output, PinDriver};
use esp_idf_svc::hal::ledc::{config::TimerConfig, LedcDriver, LedcTimerDriver, Resolution};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::prelude::*;
use esp_idf_svc::hal::spi::{config::Config as SpiConfig, config::Duplex, config::MODE_3, SpiDeviceDriver, SpiDriver, SpiDriverConfig};
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7789;
use mipidsi::options::ColorInversion;
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

/// Display brightness 0..=255. The enable pin is active low, so the PWM duty is inverted.
const BRIGHTNESS: u32 = 200;
/// Offset from the UTC kept in the RTC, in minutes. Set at build time:
/// `IPSTUBE_TZ_OFFSET_MIN=60 cargo build --release`.
const TZ_OFFSET_MIN: &str = match option_env!("IPSTUBE_TZ_OFFSET_MIN") {
    Some(v) => v,
    None => "0",
};
const DIGIT_COLOR: Rgb565 = Rgb565::new(31, 40, 4); // warm orange

fn main() -> anyhow::Result<()> {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    // DIAGNOSTIC: wait so the serial log can be captured after a power cycle.
    FreeRtos::delay_ms(5000);
    log::info!("EleksTubeHAX (Rust) for IPSTube H401/H402 starting");

    let tz_offset_s = i64::from(TZ_OFFSET_MIN.parse::<i32>().map_err(|e| anyhow!("IPSTUBE_TZ_OFFSET_MIN: {e}"))?) * 60;
    let p = Peripherals::take()?;
    let pins = p.pins;

    // Display power / hardware dimming: GPIO4, LOW = on.
    let timer = LedcTimerDriver::new(
        p.ledc.timer0,
        &TimerConfig::new().frequency(20.kHz().into()).resolution(Resolution::Bits8),
    )?;
    let mut tft_enable = LedcDriver::new(p.ledc.channel0, &timer, pins.gpio4)?;
    tft_enable.set_duty(255)?; // off while the displays initialise

    // Per-digit chip selects, index 0 = seconds ones .. 5 = hours tens. Active low.
    let cs_pins: [AnyOutputPin; 6] = [
        pins.gpio15.into(),
        pins.gpio2.into(),
        pins.gpio27.into(),
        pins.gpio14.into(),
        pins.gpio12.into(),
        pins.gpio13.into(),
    ];
    let mut cs: Vec<PinDriver<'static, AnyOutputPin, Output>> =
        cs_pins.into_iter().map(PinDriver::output).collect::<Result<_, _>>()?;

    let spi = SpiDriver::new(p.spi3, pins.gpio33, pins.gpio32, None::<AnyIOPin>, &SpiDriverConfig::new())?;
    // The displays are write-only; 40 MHz over the GPIO matrix is only allowed half duplex.
    // ST7789 needs SPI mode 3 here (TFT_eSPI uses it for every ST7789; mode 0 leaves the panels dark).
    let spi_cfg = SpiConfig::new().baudrate(40.MHz().into()).data_mode(MODE_3).duplex(Duplex::Half).write_only(true);
    let spi_dev = SpiDeviceDriver::new(spi, None::<AnyOutputPin>, &spi_cfg)?;
    let dc = PinDriver::output(pins.gpio25)?;
    let rst = PinDriver::output(pins.gpio26)?;
    let buffer: &'static mut [u8] = Box::leak(Box::new([0u8; 1024]));
    let di = SpiInterface::new(spi_dev, dc, buffer);

    // All six controllers share SPI, DC and reset: select them all and initialise them at once.
    for c in cs.iter_mut() {
        c.set_low()?;
    }
    let mut display = mipidsi::Builder::new(ST7789, di)
        .display_size(135, 240)
        .display_offset(52, 40)
        .invert_colors(ColorInversion::Inverted)
        .reset_pin(rst)
        .init(&mut Ets)
        .map_err(|e| anyhow!("display init failed: {e:?}"))?;
    display.clear(Rgb565::BLACK).map_err(|e| anyhow!("{e:?}"))?;
    for c in cs.iter_mut() {
        c.set_high()?;
    }
    tft_enable.set_duty(255 - BRIGHTNESS)?;

    log::info!("displays initialised, backlight on");

    // DIAGNOSTIC: fill each display alone with its own colour to test the per-digit chip selects.
    let test_colors = [Rgb565::RED, Rgb565::GREEN, Rgb565::BLUE, Rgb565::YELLOW, Rgb565::CYAN, Rgb565::MAGENTA];
    let full = Rectangle::new(Point::zero(), Size::new(135, 240));
    for (i, color) in test_colors.into_iter().enumerate() {
        cs[i].set_low()?;
        let r = display.fill_solid(&full, color);
        cs[i].set_high()?;
        log::info!("test pattern: digit {i} -> {r:?}");
    }
    FreeRtos::delay_ms(2000);

    let mut leds = backlights::Backlights::new(p.rmt.channel0, pins.gpio5)?;
    leds.fill(40, 12, 0)?;

    let mut rtc = ds1302::Ds1302::new(pins.gpio21.into(), pins.gpio22.into(), pins.gpio19.into())?;
    if rtc.read()?.is_none() {
        log::warn!("DS1302 holds no valid time; starting it at 2026-01-01 00:00:00 UTC");
        rtc.write(ds1302::DateTime { year: 2026, month: 1, day: 1, hour: 0, minute: 0, second: 0 })?;
    }

    let font = FontRenderer::new::<fonts::u8g2_font_logisoso92_tn>();
    let area = Rectangle::new(Point::zero(), Size::new(135, 240));
    let mut shown = [None::<u8>; 6];
    let mut last_logged_second = None;

    loop {
        match rtc.read()? {
            Some(utc) => {
                let t = ds1302::DateTime::from_unix(utc.to_unix() + tz_offset_s);
                if last_logged_second != Some(t.second) {
                    last_logged_second = Some(t.second);
                    log::info!("RTC (UTC) {utc:?} -> shown {:02}:{:02}:{:02}", t.hour, t.minute, t.second);
                }
                let digits = [
                    t.second % 10,
                    t.second / 10,
                    t.minute % 10,
                    t.minute / 10,
                    t.hour % 10,
                    t.hour / 10,
                ];
                for (i, &d) in digits.iter().enumerate() {
                    if shown[i] == Some(d) {
                        continue;
                    }
                    cs[i].set_low()?;
                    let drawn = display.fill_solid(&area, Rgb565::BLACK).map_err(|e| anyhow!("{e:?}")).and_then(|()| {
                        font.render_aligned(
                            char::from(b'0' + d),
                            area.center(),
                            VerticalPosition::Center,
                            HorizontalAlignment::Center,
                            FontColor::Transparent(DIGIT_COLOR),
                            &mut display,
                        )
                        .map(|_| ())
                        .map_err(|e| anyhow!("{e:?}"))
                    });
                    cs[i].set_high()?;
                    log::info!("draw digit {i} = {d}: {drawn:?}");
                    drawn?;
                    shown[i] = Some(d);
                }
            }
            None => log::warn!("DS1302 read returned no valid time"),
        }
        FreeRtos::delay_ms(100);
    }
}
