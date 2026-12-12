//! EleksTubeHAX in Rust, first step: IPSTube H401/H402 with a classic ESP32.
//!
//! Layout (left to right): HH MM on the first four displays, then an hourly
//! forecast (OpenWeatherMap One Call 3.0) that steps from now to now+12 h every
//! 5 seconds: display 5 shows the hour and its temperature, display 6 the
//! chance and amount of precipitation in that hour. Time comes from the DS1302 RTC (UTC) at boot and from NTP once WiFi is
//! up; every NTP sync is written back to the RTC. Menu, clock faces and MQTT
//! are not ported yet.
//!
//! Build-time settings, from environment variables or the git-ignored `local.env`
//! (see `local.env.example`):
//! - `IPSTUBE_WIFI_SSID`, `IPSTUBE_WIFI_PASSWORD`: optional fallback WiFi; normally set up with WPS
//!   (starts on its own without credentials, or hold the button for 3 seconds)
//! - `IPSTUBE_TZ`: POSIX time zone, e.g. `CET-1CEST,M3.5.0,M10.5.0/3` (default `UTC0`)
//! - `IPSTUBE_NTP_SERVER`: default `pool.ntp.org`
//! - `IPSTUBE_OWM_API_KEY`: OpenWeatherMap API key; without it the weather displays show `--`
//!   (needs the One Call 3.0 subscription)
//! - `IPSTUBE_OWM_LAT`, `IPSTUBE_OWM_LON`: position, default Bratislava (48.1486, 17.1077)
//! - `IPSTUBE_BACKLIGHTS`: `on` (default) or `off` for the LEDs behind the displays

mod backlights;
mod ds1302;
mod net;
mod weather;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::anyhow;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;
use esp_idf_svc::hal::delay::{Ets, FreeRtos};
use esp_idf_svc::hal::gpio::{AnyIOPin, AnyOutputPin, Output, PinDriver, Pull};
use esp_idf_svc::hal::ledc::{config::TimerConfig, LedcDriver, LedcTimerDriver, Resolution};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::prelude::*;
use esp_idf_svc::hal::spi::{config::Config as SpiConfig, config::Duplex, config::MODE_3, SpiDeviceDriver, SpiDriver, SpiDriverConfig};
use esp_idf_svc::sys;
use mipidsi::interface::SpiInterface;
use mipidsi::models::ST7789;
use mipidsi::options::ColorInversion;
use u8g2_fonts::types::{FontColor, HorizontalAlignment, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

/// Display brightness 0..=255. The enable pin is active low, so the PWM duty is inverted.
const BRIGHTNESS: u32 = 200;
const DIGIT_COLOR: Rgb565 = Rgb565::new(31, 40, 4); // warm orange
const LABEL_COLOR: Rgb565 = Rgb565::new(20, 40, 20); // grey
const WET_COLOR: Rgb565 = Rgb565::new(4, 40, 31); // blue: precipitation likely

const fn env_or(value: Option<&'static str>, default: &'static str) -> &'static str {
    match value {
        Some(v) => v,
        None => default,
    }
}
const WIFI_SSID: &str = env_or(option_env!("IPSTUBE_WIFI_SSID"), "");
const WIFI_PASSWORD: &str = env_or(option_env!("IPSTUBE_WIFI_PASSWORD"), "");
const TZ: &str = env_or(option_env!("IPSTUBE_TZ"), "UTC0");
const NTP_SERVER: &str = env_or(option_env!("IPSTUBE_NTP_SERVER"), "pool.ntp.org");
const OWM_API_KEY: &str = env_or(option_env!("IPSTUBE_OWM_API_KEY"), "");
const OWM_LAT: &str = env_or(option_env!("IPSTUBE_OWM_LAT"), "48.1486");
const OWM_LON: &str = env_or(option_env!("IPSTUBE_OWM_LON"), "17.1077");
const BACKLIGHTS: &str = env_or(option_env!("IPSTUBE_BACKLIGHTS"), "on");
/// Seconds each forecast hour stays on the weather displays.
const HOUR_STEP_SECS: i64 = 5;
/// Chance of precipitation (%) from which the value turns blue.
const WET_POP_PCT: u8 = 40;

/// What one display shows. Values are kept rounded, so a redraw happens only when the text changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tile {
    Digit(u8),
    /// Forecast hour and its temperature, `None` = no data yet.
    HourTemp(Option<HourTemp>),
    /// Precipitation in the forecast hour, `None` = no data yet.
    HourPrecip(Option<HourPrecip>),
    /// Two lines of status text (e.g. while WPS runs).
    Message(&'static str, &'static str),
}

/// Holding the button this long starts WPS.
const WPS_HOLD: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HourTemp {
    /// `None` for the current hour (shown as NOW), else the local start hour.
    hour: Option<u8>,
    /// Whole °C.
    temp: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HourPrecip {
    pop_pct: u8,
    /// Tenths of mm.
    mm_tenths: i32,
    kind: weather::Kind,
}

impl HourPrecip {
    fn from_hour(h: &weather::Hour) -> Self {
        Self {
            pop_pct: (h.pop * 100.0).round().clamp(0.0, 100.0) as u8,
            mm_tenths: (h.precip_mm * 10.0).round() as i32,
            kind: h.kind,
        }
    }
}

/// The two weather tiles for the forecast step shown at `now`.
fn forecast_tiles(weather: Option<&weather::Weather>, now: i64) -> (Tile, Tile) {
    let Some(w) = weather.filter(|w| !w.hours.is_empty()) else {
        return (Tile::HourTemp(None), Tile::HourPrecip(None));
    };
    // Skip hours that are already over (data can be up to 10 minutes old).
    let upcoming: Vec<&weather::Hour> = w.hours.iter().filter(|h| h.start + 3600 > now).collect();
    let Some(&first) = upcoming.first() else {
        return (Tile::HourTemp(None), Tile::HourPrecip(None));
    };
    let step = (now / HOUR_STEP_SECS).rem_euclid(upcoming.len() as i64) as usize;
    let h = upcoming[step];
    let hour = (h.start != first.start).then(|| local_hms(h.start).0);
    (
        Tile::HourTemp(Some(HourTemp { hour, temp: h.temp_c.round() as i32 })),
        Tile::HourPrecip(Some(HourPrecip::from_hour(h))),
    )
}

/// Draws one tile on the currently selected display.
fn draw_tile<D>(display: &mut D, tile: Tile) -> anyhow::Result<()>
where
    D: DrawTarget<Color = Rgb565>,
    D::Error: core::fmt::Debug,
{
    let area = Rectangle::new(Point::zero(), Size::new(135, 240));
    let err = |e: &dyn core::fmt::Debug| anyhow!("{e:?}");
    display.fill_solid(&area, Rgb565::BLACK).map_err(|e| err(&e))?;
    let center = |font: &FontRenderer, text: &str, y: i32, color: Rgb565, display: &mut D| {
        font.render_aligned(
            text,
            Point::new(67, y),
            VerticalPosition::Center,
            HorizontalAlignment::Center,
            FontColor::Transparent(color),
            display,
        )
        .map(|_| ())
        .map_err(|e| err(&e))
    };
    let big = FontRenderer::new::<fonts::u8g2_font_logisoso92_tn>();
    let value = FontRenderer::new::<fonts::u8g2_font_logisoso42_tf>();
    let label = FontRenderer::new::<fonts::u8g2_font_helvB14_tf>();
    match tile {
        Tile::Digit(d) => center(&big, &d.to_string(), 120, DIGIT_COLOR, display),
        Tile::Message(big_text, small_text) => {
            center(&value, big_text, 110, WET_COLOR, display)?;
            center(&label, small_text, 170, LABEL_COLOR, display)
        }
        Tile::HourTemp(None) | Tile::HourPrecip(None) => center(&value, "--", 120, DIGIT_COLOR, display),
        Tile::HourTemp(Some(t)) => {
            let when = t.hour.map_or_else(|| "NOW".to_string(), |h| format!("{h:02}:00"));
            center(&label, &when, 40, LABEL_COLOR, display)?;
            center(&value, &format!("{}\u{b0}", t.temp), 120, DIGIT_COLOR, display)?;
            center(&label, "\u{b0}C", 200, LABEL_COLOR, display)
        }
        Tile::HourPrecip(Some(p)) => {
            let title = match p.kind {
                weather::Kind::Dry => "DRY",
                weather::Kind::Rain => "RAIN",
                weather::Kind::Snow => "SNOW",
                weather::Kind::Mixed => "SLEET",
            };
            let color = if p.pop_pct >= WET_POP_PCT { WET_COLOR } else { DIGIT_COLOR };
            center(&label, title, 40, LABEL_COLOR, display)?;
            center(&value, &format!("{}%", p.pop_pct), 120, color, display)?;
            center(&label, &format!("{}.{} mm", p.mm_tenths / 10, p.mm_tenths % 10), 200, LABEL_COLOR, display)
        }
    }
}

/// Local hour, minute, second for a Unix time, using the TZ rule set in `main`.
fn local_hms(unix: i64) -> (u8, u8, u8) {
    let t: sys::time_t = unix;
    let mut tm = sys::tm::default();
    // SAFETY: both pointers refer to live, properly aligned locals; localtime_r is reentrant.
    unsafe { sys::localtime_r(&t, &mut tm) };
    (tm.tm_hour as u8, tm.tm_min as u8, tm.tm_sec as u8)
}

fn set_system_time(unix: i64) {
    let tv = sys::timeval { tv_sec: unix, tv_usec: 0 };
    // SAFETY: `tv` is a valid timeval; a null time zone pointer is allowed.
    unsafe { sys::settimeofday(&tv, core::ptr::null()) };
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn main() -> anyhow::Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("EleksTubeHAX (Rust) for IPSTube H401/H402 starting");

    std::env::set_var("TZ", TZ);
    // SAFETY: called once at start-up, before any other thread reads the time zone.
    unsafe { sys::tzset() };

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

    let mut leds = backlights::Backlights::new(p.rmt.channel0, pins.gpio5)?;
    // build.rs only lets "on" and "off" through. "off" still writes black:
    // the LEDs keep their last colour across a reset.
    if BACKLIGHTS == "off" {
        leds.fill(0, 0, 0)?;
    } else {
        leds.fill(40, 12, 0)?;
    }

    // The RTC keeps UTC (as in the C++ firmware) and seeds the system clock until NTP syncs.
    let mut rtc = ds1302::Ds1302::new(pins.gpio21.into(), pins.gpio22.into(), pins.gpio19.into())?;
    match rtc.read()? {
        Some(utc) => {
            log::info!("RTC: {utc:?} UTC");
            set_system_time(utc.to_unix());
        }
        None => log::warn!("RTC holds no valid time; waiting for NTP"),
    }

    let shared = Arc::new(net::Shared::default());
    {
        let settings = net::Settings { ssid: WIFI_SSID, password: WIFI_PASSWORD, ntp_server: NTP_SERVER, owm_lat: OWM_LAT, owm_lon: OWM_LON, owm_api_key: OWM_API_KEY };
        net::start(p.modem, settings, shared.clone())?;
    }

    // The only button (GPIO0, BOOT), active low.
    let mut button = PinDriver::input(pins.gpio0)?;
    button.set_pull(Pull::Up)?;
    let mut pressed_since: Option<std::time::Instant> = None;
    let mut hold_handled = false;

    let mut shown = [None::<Tile>; 6];

    loop {
        let now = now_unix();
        if shared.ntp_synced.swap(false, Ordering::AcqRel) {
            let utc = ds1302::DateTime::from_unix(now);
            log::info!("NTP: time synced to {utc:?} UTC, updating RTC");
            rtc.write(utc)?;
        }

        let (hour, minute, _) = local_hms(now);
        let (tile_temp, tile_precip) = if shared.status() == net::Status::Wps {
            (Tile::Message("WPS", "push router"), Tile::Message("WPS", "button now"))
        } else {
            let weather = shared.weather.lock().map_err(|_| anyhow!("weather lock poisoned"))?;
            forecast_tiles(weather.as_ref(), now)
        };
        let tiles = [
            tile_precip,
            tile_temp,
            Tile::Digit(minute % 10),
            Tile::Digit(minute / 10),
            Tile::Digit(hour % 10),
            Tile::Digit(hour / 10),
        ];
        for (i, &tile) in tiles.iter().enumerate() {
            if shown[i] == Some(tile) {
                continue;
            }
            cs[i].set_low()?;
            let drawn = draw_tile(&mut display, tile);
            cs[i].set_high()?;
            drawn?;
            shown[i] = Some(tile);
        }

        // Button: holding it for WPS_HOLD requests WPS (once per press).
        if button.is_low() {
            let since = *pressed_since.get_or_insert_with(std::time::Instant::now);
            if !hold_handled && since.elapsed() >= WPS_HOLD && shared.status() != net::Status::Wps {
                log::info!("button held: requesting WPS");
                shared.wps_request.store(true, Ordering::Release);
                hold_handled = true;
            }
        } else {
            pressed_since = None;
            hold_handled = false;
        }
        FreeRtos::delay_ms(50);
    }
}
