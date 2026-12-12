//! Hourly forecast from the OpenWeatherMap One Call API 3.0 (metric units).
//!
//! Needs the "One Call by Call" subscription for the API key (1,000 calls/day
//! free). One call returns 48 hours; the clock keeps a few more than it shows,
//! so the current hour plus 12 stay available until the next fetch.

use embedded_svc::http::client::Client;
use esp_idf_svc::http::client::{Configuration, EspHttpConnection};
use serde::Deserialize;

/// Hours shown: the current one plus the next 12.
pub const HOURS: usize = 13;
/// Hours kept from a fetch: enough to still show [`HOURS`] when the data is a few hours old.
const KEPT: usize = HOURS + 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dry,
    Rain,
    Snow,
    /// Rain and snow (or sleet) in the same hour.
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hour {
    /// Start of the hour, Unix time (UTC).
    pub start: i64,
    pub temp_c: f32,
    /// Chance of precipitation, 0..=1.
    pub pop: f32,
    /// Expected rain plus snow in this hour, in mm.
    pub precip_mm: f32,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Weather {
    /// Up to `HOURS + 3` entries, oldest first; may start with hours that are already over.
    pub hours: Vec<Hour>,
}

#[derive(Deserialize)]
struct Response {
    hourly: Vec<RawHour>,
}

#[derive(Deserialize)]
struct RawHour {
    dt: i64,
    temp: f32,
    #[serde(default)]
    pop: f32,
    rain: Option<Precip1h>,
    snow: Option<Precip1h>,
    #[serde(default)]
    weather: Vec<Condition>,
}

#[derive(Deserialize)]
struct Condition {
    main: String,
}

#[derive(Deserialize)]
struct Precip1h {
    #[serde(rename = "1h", default)]
    one_hour: f32,
}

impl From<RawHour> for Hour {
    fn from(h: RawHour) -> Self {
        let rain_mm = h.rain.map_or(0.0, |p| p.one_hour); // absent = none expected
        let snow_mm = h.snow.map_or(0.0, |p| p.one_hour);
        let cond = |names: &[&str]| h.weather.iter().any(|c| names.contains(&c.main.as_str()));
        let rain = rain_mm > 0.0 || cond(&["Rain", "Drizzle", "Thunderstorm"]);
        let snow = snow_mm > 0.0 || cond(&["Snow"]);
        let kind = match (rain, snow) {
            (true, true) => Kind::Mixed,
            (false, true) => Kind::Snow,
            (true, false) => Kind::Rain,
            (false, false) if h.pop > 0.0 => Kind::Rain, // a chance without a condition: treat as rain
            (false, false) => Kind::Dry,
        };
        Hour {
            start: h.dt,
            temp_c: h.temp,
            pop: h.pop,
            precip_mm: rain_mm + snow_mm,
            kind,
        }
    }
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
    let mut body = Vec::with_capacity(24 * 1024); // 48 hourly entries are ~20 KB
    let mut chunk = [0u8; 1024];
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

/// Fetches the hourly forecast for a position (decimal degrees) over HTTPS.
pub fn fetch(lat: &str, lon: &str, api_key: &str) -> anyhow::Result<Weather> {
    let url = format!(
        "https://api.openweathermap.org/data/3.0/onecall?lat={lat}&lon={lon}&exclude=current,minutely,daily,alerts&units=metric&appid={api_key}"
    );
    let response: Response = serde_json::from_slice(&get(&url)?)?;
    Ok(Weather {
        hours: response
            .hourly
            .into_iter()
            .take(KEPT)
            .map(Hour::from)
            .collect(),
    })
}
