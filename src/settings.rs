//! Settings that can be changed at runtime (web page), kept in NVS namespace
//! `ipstube`. Values not stored there come from the build (`local.env`).

use std::sync::Mutex;

use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};

const fn env_or(value: Option<&'static str>, default: &'static str) -> &'static str {
    match value {
        Some(v) => v,
        None => default,
    }
}

// Fixed at build time.
pub const WIFI_SSID: &str = env_or(option_env!("IPSTUBE_WIFI_SSID"), "");
pub const WIFI_PASSWORD: &str = env_or(option_env!("IPSTUBE_WIFI_PASSWORD"), "");
pub const NTP_SERVER: &str = env_or(option_env!("IPSTUBE_NTP_SERVER"), "pool.ntp.org");
/// Password of the web page; without one the web server does not start.
pub const WEB_PASSWORD: &str = env_or(option_env!("IPSTUBE_WEB_PASSWORD"), "");

/// Runtime settings: (NVS key, build-time default). NVS keys are at most 15 bytes.
const DEFAULTS: [(&str, &str); 8] = [
    (
        "backlights",
        env_or(option_env!("IPSTUBE_BACKLIGHTS"), "on"),
    ),
    (
        "quiet_hours",
        env_or(option_env!("IPSTUBE_QUIET_HOURS"), "22-7"),
    ),
    (
        "night_bright",
        env_or(option_env!("IPSTUBE_NIGHT_BRIGHTNESS"), "20"),
    ),
    ("clock_face", env_or(option_env!("IPSTUBE_CLOCK_FACE"), "1")),
    ("tz", env_or(option_env!("IPSTUBE_TZ"), "UTC0")),
    ("owm_lat", env_or(option_env!("IPSTUBE_OWM_LAT"), "48.1486")),
    ("owm_lon", env_or(option_env!("IPSTUBE_OWM_LON"), "17.1077")),
    ("owm_key", env_or(option_env!("IPSTUBE_OWM_API_KEY"), "")),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backlights {
    On,
    Off,
    /// Blue while the current hour has rain or snow with a chance above 0 %.
    Rain,
}

impl Backlights {
    pub const ALL: [Backlights; 3] = [Backlights::On, Backlights::Off, Backlights::Rain];

    pub fn as_str(self) -> &'static str {
        match self {
            Backlights::On => "on",
            Backlights::Off => "off",
            Backlights::Rain => "rain",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockFace {
    /// The built-in font at double size.
    Font,
    /// Index into `crate::CLOCK_FACES` (face number - 1).
    Image(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub backlights: Backlights,
    /// Local hours `[start, end)`, may wrap past midnight; `None` = no quiet hours.
    pub quiet_hours: Option<(u8, u8)>,
    pub night_brightness: u8,
    pub clock_face: ClockFace,
    /// POSIX time zone rule.
    pub tz: String,
    pub owm_lat: String,
    pub owm_lon: String,
    pub owm_api_key: String,
}

impl Settings {
    /// The build-time values (`local.env`); build.rs has checked them.
    pub fn from_build() -> Self {
        let mut s = Settings {
            backlights: Backlights::On,
            quiet_hours: Some((22, 7)),
            night_brightness: 20,
            clock_face: ClockFace::Font,
            tz: "UTC0".into(),
            owm_lat: "48.1486".into(),
            owm_lon: "17.1077".into(),
            owm_api_key: String::new(),
        };
        for (key, value) in DEFAULTS {
            if let Err(e) = s.set(key, value) {
                log::error!("settings: build value for {key} rejected: {e}");
            }
        }
        s
    }

    /// Sets one setting from its text form, as stored in NVS and sent by the web page.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let value = value.trim();
        match key {
            "backlights" => {
                self.backlights = Backlights::ALL
                    .into_iter()
                    .find(|b| b.as_str() == value)
                    .ok_or_else(|| format!("LED mode must be on, off or rain, not '{value}'"))?;
            }
            "quiet_hours" => self.quiet_hours = parse_quiet_hours(value)?,
            "night_bright" => {
                self.night_brightness = value
                    .parse()
                    .map_err(|_| format!("night brightness must be 0..255, not '{value}'"))?;
            }
            "clock_face" => {
                self.clock_face = match value {
                    "font" => ClockFace::Font,
                    n => match n.parse::<usize>() {
                        Ok(n @ 1..) if n <= crate::CLOCK_FACES.len() => ClockFace::Image(n - 1),
                        _ => return Err(format!("unknown clock face '{value}'")),
                    },
                };
            }
            "tz" => {
                let ok = !value.is_empty()
                    && value.len() <= 63
                    && value.bytes().all(|b| b.is_ascii_graphic());
                if !ok {
                    return Err(format!("'{value}' is not a POSIX time zone rule"));
                }
                self.tz = value.to_string();
            }
            "owm_lat" | "owm_lon" => {
                let limit = if key == "owm_lat" { 90.0 } else { 180.0 };
                match value.parse::<f64>() {
                    Ok(v) if v.abs() <= limit => {}
                    _ => return Err(format!("'{value}' is not a valid coordinate")),
                }
                *(if key == "owm_lat" {
                    &mut self.owm_lat
                } else {
                    &mut self.owm_lon
                }) = value.to_string();
            }
            "owm_key" => {
                if !value.bytes().all(|b| b.is_ascii_alphanumeric()) || value.len() > 64 {
                    return Err("the API key may only hold letters and digits".into());
                }
                self.owm_api_key = value.to_string();
            }
            _ => return Err(format!("unknown setting '{key}'")),
        }
        Ok(())
    }

    /// The text form of one setting (inverse of [`Settings::set`]).
    pub fn get(&self, key: &str) -> String {
        match key {
            "backlights" => self.backlights.as_str().into(),
            "quiet_hours" => self
                .quiet_hours
                .map_or_else(|| "none".into(), |(a, b)| format!("{a}-{b}")),
            "night_bright" => self.night_brightness.to_string(),
            "clock_face" => match self.clock_face {
                ClockFace::Font => "font".into(),
                ClockFace::Image(i) => (i + 1).to_string(),
            },
            "tz" => self.tz.clone(),
            "owm_lat" => self.owm_lat.clone(),
            "owm_lon" => self.owm_lon.clone(),
            "owm_key" => self.owm_api_key.clone(),
            _ => String::new(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self::from_build()
    }
}

/// `START-END` local hours (end exclusive, may wrap past midnight), or `none`.
pub fn parse_quiet_hours(v: &str) -> Result<Option<(u8, u8)>, String> {
    if v == "none" {
        return Ok(None);
    }
    let bad = || format!("quiet hours must be 'none' or 'START-END' (hours 0..23), not '{v}'");
    let (a, b) = v.split_once('-').ok_or_else(bad)?;
    let (a, b) = (
        a.trim().parse::<u8>().map_err(|_| bad())?,
        b.trim().parse::<u8>().map_err(|_| bad())?,
    );
    if a >= 24 || b >= 24 {
        return Err(bad());
    }
    Ok(Some((a, b)))
}

/// The NVS namespace holding the settings changed on the web page.
pub struct Store {
    nvs: Mutex<EspNvs<NvsDefault>>,
}

impl Store {
    pub fn new(partition: EspDefaultNvsPartition) -> anyhow::Result<Self> {
        Ok(Self {
            nvs: Mutex::new(EspNvs::new(partition, "ipstube", true)?),
        })
    }

    /// Build-time values overridden by whatever the web page stored.
    pub fn load(&self) -> anyhow::Result<Settings> {
        let mut s = Settings::from_build();
        let nvs = self
            .nvs
            .lock()
            .map_err(|_| anyhow::anyhow!("NVS lock poisoned"))?;
        let mut buf = [0u8; 128];
        for (key, _) in DEFAULTS {
            if let Some(value) = nvs.get_str(key, &mut buf)? {
                if let Err(e) = s.set(key, value) {
                    log::warn!("settings: ignoring stored {key}: {e}");
                }
            }
        }
        Ok(s)
    }

    pub fn save(&self, s: &Settings) -> anyhow::Result<()> {
        let mut nvs = self
            .nvs
            .lock()
            .map_err(|_| anyhow::anyhow!("NVS lock poisoned"))?;
        for (key, _) in DEFAULTS {
            nvs.set_str(key, &s.get(key))?;
        }
        Ok(())
    }

    /// Forgets everything the web page stored (back to the build values).
    pub fn reset(&self) -> anyhow::Result<()> {
        let mut nvs = self
            .nvs
            .lock()
            .map_err(|_| anyhow::anyhow!("NVS lock poisoned"))?;
        for (key, _) in DEFAULTS {
            nvs.remove(key)?;
        }
        Ok(())
    }
}
