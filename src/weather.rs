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

/// A fetched forecast: a fixed array, so keeping and replacing it never touches the heap.
#[derive(Debug, Clone, PartialEq)]
pub struct Weather {
    hours: [Hour; KEPT],
    len: usize,
}

impl Weather {
    /// Up to `HOURS + 3` entries, oldest first; may start with hours that are already over.
    pub fn hours(&self) -> &[Hour] {
        &self.hours[..self.len]
    }
}

const NO_HOUR: Hour = Hour {
    start: 0,
    temp_c: 0.0,
    pop: 0.0,
    precip_mm: 0.0,
    kind: Kind::Dry,
};

#[derive(Deserialize)]
struct Response {
    hourly: Weather,
}

/// Keeps the first [`KEPT`] entries of `hourly` and skips the rest without storing them.
impl<'de> Deserialize<'de> for Weather {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Weather;
            fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
                f.write_str("a list of hourly forecasts")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Weather, A::Error> {
                let mut w = Weather {
                    hours: [NO_HOUR; KEPT],
                    len: 0,
                };
                while w.len < KEPT {
                    match seq.next_element::<RawHour>()? {
                        Some(h) => {
                            w.hours[w.len] = h.into();
                            w.len += 1;
                        }
                        None => return Ok(w),
                    }
                }
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(w)
            }
        }
        d.deserialize_seq(Visitor)
    }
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
    weather: Conditions,
}

/// The `weather` list reduced to flags, so no condition strings are kept.
#[derive(Default)]
struct Conditions {
    rain: bool,
    snow: bool,
}

impl<'de> Deserialize<'de> for Conditions {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Conditions;
            fn expecting(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
                f.write_str("a list of weather conditions")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Conditions, A::Error> {
                let mut c = Conditions::default();
                while let Some(cond) = seq.next_element::<Condition>()? {
                    match cond.main {
                        Main::Rain | Main::Drizzle | Main::Thunderstorm => c.rain = true,
                        Main::Snow => c.snow = true,
                        Main::Other => {}
                    }
                }
                Ok(c)
            }
        }
        d.deserialize_seq(Visitor)
    }
}

#[derive(Deserialize)]
struct Condition {
    main: Main,
}

#[derive(Deserialize)]
enum Main {
    Rain,
    Drizzle,
    Thunderstorm,
    Snow,
    #[serde(other)]
    Other,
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
        let rain = rain_mm > 0.0 || h.weather.rain;
        let snow = snow_mm > 0.0 || h.weather.snow;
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

/// `std::io::Read` over the HTTP response with a fixed buffer: serde_json reads byte by byte.
struct BodyReader<'a, R> {
    inner: &'a mut R,
    buf: [u8; 512],
    pos: usize,
    end: usize,
}

impl<R: embedded_svc::io::Read> std::io::Read for BodyReader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos == self.end {
            self.end = self
                .inner
                .read(&mut self.buf)
                .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
            self.pos = 0;
        }
        let n = out.len().min(self.end - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Fetches the hourly forecast for a position (decimal degrees) over HTTPS.
/// The body is parsed as it arrives, so the ~20 KB document is never held in memory.
pub fn fetch(lat: &str, lon: &str, api_key: &str) -> anyhow::Result<Weather> {
    let url = format!(
        "https://api.openweathermap.org/data/3.0/onecall?lat={lat}&lon={lon}&exclude=current,minutely,daily,alerts&units=metric&appid={api_key}"
    );
    let conn = EspHttpConnection::new(&Configuration {
        crt_bundle_attach: Some(esp_idf_svc::sys::esp_crt_bundle_attach),
        buffer_size: Some(2048),
        ..Default::default()
    })?;
    let mut client = Client::wrap(conn);
    let mut response = client.get(&url)?.submit()?;
    let status = response.status();
    if status != 200 {
        // OpenWeatherMap answers errors as JSON with a "message"; never log the URL (it holds the key).
        let mut msg = [0u8; 256];
        let mut n = 0;
        while n < msg.len() {
            match response.read(&mut msg[n..])? {
                0 => break,
                k => n += k,
            }
        }
        anyhow::bail!("HTTP {status}: {}", String::from_utf8_lossy(&msg[..n]));
    }
    let reader = BodyReader {
        inner: &mut response,
        buf: [0; 512],
        pos: 0,
        end: 0,
    };
    let response: Response = serde_json::from_reader(reader)?;
    Ok(response.hourly)
}
