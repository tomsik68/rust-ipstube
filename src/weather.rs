//! Weather from OpenWeatherMap (free tier, metric units):
//! - current temperature from `/data/2.5/weather`
//! - a 12-hour precipitation outlook from `/data/2.5/forecast` (3-hour steps), answering
//!   "do I need rain- or snow-proof clothes if I'm outside for the next 12 hours?"

use embedded_svc::http::client::Client;
use esp_idf_svc::http::client::{Configuration, EspHttpConnection};
use serde::Deserialize;

/// Forecast steps covering the next 12 hours (3 hours each).
const OUTLOOK_STEPS: usize = 4;
/// Chance of precipitation (0..=1) from which protective clothing is advised.
const GEAR_POP: f32 = 0.4;
/// Expected precipitation in 12 hours (mm) from which protective clothing is advised.
const GEAR_MM: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dry,
    Rain,
    Snow,
    /// Rain and snow (or sleet) both expected.
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outlook {
    /// Highest chance of precipitation in any 3-hour step, 0..=1.
    pub max_pop: f32,
    /// Expected rain plus snow over the 12 hours, in mm.
    pub total_mm: f32,
    pub kind: Kind,
}

impl Outlook {
    /// True when rain- or snow-proof clothing is advised.
    pub fn needs_gear(&self) -> bool {
        self.kind != Kind::Dry && (self.max_pop >= GEAR_POP || self.total_mm >= GEAR_MM)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Weather {
    /// Current air temperature in °C.
    pub temp_c: f32,
    pub outlook: Outlook,
}

#[derive(Deserialize)]
struct Current {
    main: Main,
}

#[derive(Deserialize)]
struct Main {
    temp: f32,
}

#[derive(Deserialize)]
struct Forecast {
    list: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    #[serde(default)]
    pop: f32,
    rain: Option<Precip3h>,
    snow: Option<Precip3h>,
    #[serde(default)]
    weather: Vec<Condition>,
}

#[derive(Deserialize)]
struct Precip3h {
    #[serde(rename = "3h", default)]
    three_hours: f32,
}

#[derive(Deserialize)]
struct Condition {
    main: String,
}

fn outlook(steps: &[Step]) -> Outlook {
    let (mut rain_mm, mut snow_mm, mut max_pop) = (0.0f32, 0.0f32, 0.0f32);
    let (mut rain_cond, mut snow_cond) = (false, false);
    for s in steps.iter().take(OUTLOOK_STEPS) {
        rain_mm += s.rain.as_ref().map_or(0.0, |p| p.three_hours);
        snow_mm += s.snow.as_ref().map_or(0.0, |p| p.three_hours);
        max_pop = max_pop.max(s.pop);
        for c in &s.weather {
            match c.main.as_str() {
                "Rain" | "Drizzle" | "Thunderstorm" => rain_cond = true,
                "Snow" => snow_cond = true,
                _ => {}
            }
        }
    }
    let rain = rain_mm > 0.0 || rain_cond;
    let snow = snow_mm > 0.0 || snow_cond;
    let kind = match (rain, snow) {
        (true, true) => Kind::Mixed,
        (false, true) => Kind::Snow,
        (true, false) => Kind::Rain,
        (false, false) if max_pop > 0.0 => Kind::Rain, // a chance without a condition: treat as rain
        (false, false) => Kind::Dry,
    };
    Outlook { max_pop, total_mm: rain_mm + snow_mm, kind }
}

fn get(url: &str) -> anyhow::Result<Vec<u8>> {
    let conn = EspHttpConnection::new(&Configuration {
        crt_bundle_attach: Some(esp_idf_svc::sys::esp_crt_bundle_attach),
        buffer_size: Some(2048),
        ..Default::default()
    })?;
    let mut client = Client::wrap(conn);
    let mut response = client.get(url)?.submit()?;
    let status = response.status();
    let mut body = Vec::with_capacity(4096);
    let mut chunk = [0u8; 512];
    loop {
        let n = response.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    if status != 200 {
        // OpenWeatherMap answers errors as JSON with a "message"; never log the URL (it holds the key).
        anyhow::bail!("HTTP {status}: {}", String::from_utf8_lossy(&body));
    }
    Ok(body)
}

/// Fetches temperature and outlook for `city` (e.g. `Bratislava,SK`) over HTTPS.
pub fn fetch(city: &str, api_key: &str) -> anyhow::Result<Weather> {
    let base = "https://api.openweathermap.org/data/2.5";
    let current: Current = serde_json::from_slice(&get(&format!("{base}/weather?q={city}&units=metric&appid={api_key}"))?)?;
    // cnt limits the answer to the steps we use (the full 5-day list is ~16 KB).
    let forecast: Forecast = serde_json::from_slice(&get(&format!(
        "{base}/forecast?q={city}&units=metric&cnt={OUTLOOK_STEPS}&appid={api_key}"
    ))?)?;
    Ok(Weather { temp_c: current.main.temp, outlook: outlook(&forecast.list) })
}
