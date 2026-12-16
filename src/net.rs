//! WiFi station, WPS (push button), SNTP and the weather fetch. Runs in its own
//! thread so the clock keeps running on the RTC while WiFi is down.
//!
//! Credentials, in order: those stored in NVS by ESP-IDF (from an earlier WPS
//! run or connection), then `IPSTUBE_WIFI_SSID`/`IPSTUBE_WIFI_PASSWORD`. With
//! neither, WPS starts on its own; it also starts when the button is held.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::settings::{Settings, Store};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::mdns::EspMdns;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::{EspSntp, OperatingMode, SntpConf, SyncMode};
use esp_idf_svc::wifi::{
    AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi, WpsConfig,
    WpsFactoryInfo, WpsStatus, WpsType,
};

/// Seconds between reconnect attempts (same as the C++ default WIFI_RETRY_CONNECTION_SEC).
const RETRY: Duration = Duration::from_secs(15);
/// The first attempt after start-up often fails without the driver doing anything:
/// retry quickly a few times before falling back to RETRY.
const FAST_RETRY: Duration = Duration::from_secs(2);
const FAST_RETRIES: u32 = 3;
/// Settling time between starting the driver and the first connect.
const START_SETTLE: Duration = Duration::from_millis(500);
/// Weather refresh interval: 144 calls/day, well inside One Call's 1,000 free calls.
const WEATHER_INTERVAL: Duration = Duration::from_secs(600);
/// How often the thread looks for a WPS request while idle.
const TICK: Duration = Duration::from_millis(250);

const WPS_CONFIG: WpsConfig = WpsConfig {
    wps_type: WpsType::Pbc,
    factory_info: WpsFactoryInfo {
        manufacturer: "IPSTube",
        model_number: "H401",
        model_name: "IPSTube Tube Clock",
        device_name: "EleksTubeHAX",
    },
};

/// Network settings fixed at build time.
pub struct Config {
    pub ssid: &'static str,
    pub password: &'static str,
    pub ntp_server: &'static str,
}

/// Connection state, for the displays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Offline = 0,
    Connecting = 1,
    /// WPS is running: push the router's WPS button.
    Wps = 2,
    Online = 3,
}

/// State the network thread shares with the display loop.
#[derive(Default)]
pub struct Shared {
    /// Set each time SNTP sets the system clock.
    pub ntp_synced: AtomicBool,
    /// Latest weather; `None` until the first successful fetch.
    pub weather: Mutex<Option<crate::weather::Weather>>,
    /// Set by the display loop when the button is held; cleared when WPS starts.
    pub wps_request: AtomicBool,
    /// Set by the display loop during quiet hours: no weather fetches then.
    pub quiet: AtomicBool,
    /// Runtime settings (web page); location and API key are read for each fetch.
    settings: Mutex<Settings>,
    /// Set when the settings changed: the display loop re-reads them.
    pub settings_changed: AtomicBool,
    /// Set when the settings changed: fetch the weather again right away.
    weather_refresh: AtomicBool,
    status: AtomicU8,
}

impl Shared {
    pub fn status(&self) -> Status {
        match self.status.load(Ordering::Acquire) {
            1 => Status::Connecting,
            2 => Status::Wps,
            3 => Status::Online,
            _ => Status::Offline,
        }
    }

    fn set_status(&self, s: Status) {
        self.status.store(s as u8, Ordering::Release);
    }

    /// A copy of the current settings.
    pub fn settings(&self) -> anyhow::Result<Settings> {
        Ok(self
            .settings
            .lock()
            .map_err(|_| anyhow::anyhow!("settings lock poisoned"))?
            .clone())
    }

    /// Replaces the settings and tells the display loop; the weather is fetched
    /// again only when the location or the API key changed.
    pub fn replace_settings(&self, s: Settings) -> anyhow::Result<()> {
        let mut current = self
            .settings
            .lock()
            .map_err(|_| anyhow::anyhow!("settings lock poisoned"))?;
        let source = |c: &Settings| (c.owm_lat.clone(), c.owm_lon.clone(), c.owm_api_key.clone());
        if source(&current) != source(&s) {
            self.weather_refresh.store(true, Ordering::Release);
        }
        *current = s;
        self.settings_changed.store(true, Ordering::Release);
        Ok(())
    }
}

/// Starts the network thread (WiFi, NTP, weather, mDNS and the settings page).
pub fn start(
    modem: Modem,
    nvs: EspDefaultNvsPartition,
    config: Config,
    shared: Arc<Shared>,
    store: Arc<Store>,
) -> anyhow::Result<()> {
    let sysloop = EspSystemEventLoop::take()?;
    std::thread::Builder::new()
        .name("net".into())
        .stack_size(16 * 1024) // TLS handshake for HTTPS needs a deep stack
        .spawn(move || {
            if let Err(e) = run(modem, sysloop, nvs, &config, &shared, store) {
                shared.set_status(Status::Offline);
                log::error!("network thread stopped: {e:?}");
            }
        })?;
    Ok(())
}

fn has_credentials(wifi: &BlockingWifi<EspWifi<'static>>) -> anyhow::Result<bool> {
    Ok(matches!(wifi.get_configuration()?, Configuration::Client(c) if !c.ssid.is_empty()))
}

/// Runs push-button WPS (about two minutes); on success ESP-IDF stores the credentials in NVS.
fn run_wps(wifi: &mut BlockingWifi<EspWifi<'static>>, shared: &Shared) -> anyhow::Result<()> {
    shared.set_status(Status::Wps);
    if wifi.is_connected().unwrap_or(false) {
        let _ = wifi.disconnect();
    }
    log::info!("WPS: started, push the WPS button on the router");
    match wifi.start_wps(&WPS_CONFIG)? {
        WpsStatus::SuccessConnected => log::info!("WPS: received credentials"),
        WpsStatus::SuccessMultipleAccessPoints(creds) => {
            // Several networks offered: take the first one.
            let first = creds
                .first()
                .ok_or_else(|| anyhow::anyhow!("WPS returned an empty credential list"))?;
            log::info!(
                "WPS: {} networks offered, using '{}'",
                creds.len(),
                first.ssid
            );
            wifi.set_configuration(&Configuration::Client(ClientConfiguration {
                ssid: first.ssid.clone(),
                password: first.passphrase.clone(),
                ..Default::default()
            }))?;
        }
        other => log::warn!("WPS: no credentials ({other:?})"),
    }
    shared.set_status(Status::Offline);
    Ok(())
}

fn run(
    modem: Modem,
    sysloop: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
    settings: &Config,
    shared: &Arc<Shared>,
    store: Arc<Store>,
) -> anyhow::Result<()> {
    let esp_wifi = EspWifi::new(modem, sysloop.clone(), Some(nvs))?;
    let mut wifi = BlockingWifi::wrap(esp_wifi, sysloop)?;
    // Earlier builds could store the `local.env.example` placeholder SSID in NVS: forget it.
    if let Configuration::Client(c) = wifi.get_configuration()? {
        if c.ssid.starts_with("__") && c.ssid.ends_with("__") {
            log::warn!("WiFi: removing stored placeholder SSID");
            wifi.set_configuration(&Configuration::Client(ClientConfiguration::default()))?;
        } else if c.channel.is_some() {
            // WPS stores the router's channel as a hint; with it the first connect after
            // start-up times out without the driver doing anything. Scan instead.
            log::info!("WiFi: dropping the stored channel hint");
            wifi.set_configuration(&Configuration::Client(ClientConfiguration {
                channel: None,
                ..c
            }))?;
        }
    }
    if !has_credentials(&wifi)? && !settings.ssid.is_empty() {
        log::info!("WiFi: no stored credentials, using the built-in SSID");
        wifi.set_configuration(&Configuration::Client(ClientConfiguration {
            ssid: settings
                .ssid
                .try_into()
                .map_err(|()| anyhow::anyhow!("WiFi SSID longer than 32 bytes"))?,
            password: settings
                .password
                .try_into()
                .map_err(|()| anyhow::anyhow!("WiFi password longer than 64 bytes"))?,
            auth_method: if settings.password.is_empty() {
                AuthMethod::None
            } else {
                AuthMethod::WPA2Personal
            },
            ..Default::default()
        }))?;
    }
    wifi.start()?;
    std::thread::sleep(START_SETTLE);
    if let Configuration::Client(c) = wifi.get_configuration()? {
        // Diagnostics only: never log the SSID or the password.
        log::info!(
            "WiFi: stored config: channel {:?}, bssid set {}, auth {:?}, scan {:?}",
            c.channel,
            c.bssid.is_some(),
            c.auth_method,
            c.scan_method
        );
    }
    if !has_credentials(&wifi)? {
        log::info!("WiFi: no credentials stored or built in, starting WPS");
        shared.wps_request.store(true, Ordering::Release);
    }

    // mDNS name ipstube.local and the settings page; both kept alive for the whole loop.
    let mut mdns = EspMdns::take()?;
    mdns.set_hostname("ipstube")?;
    mdns.set_instance_name("IPSTube clock")?;
    mdns.add_service(None, "_http", "_tcp", 80, &[])?;
    let _web = if crate::settings::WEB_PASSWORD.is_empty() {
        log::warn!("web: no IPSTUBE_WEB_PASSWORD set, settings page disabled");
        None
    } else {
        Some(crate::web::start(shared.clone(), store)?)
    };

    let sync_shared = shared.clone();
    let conf = SntpConf {
        servers: [settings.ntp_server],
        operating_mode: OperatingMode::Poll,
        sync_mode: SyncMode::Immediate,
    };
    // Kept alive for the whole loop: dropping it stops SNTP.
    let _sntp = EspSntp::new_with_callback(&conf, move |_| {
        sync_shared.ntp_synced.store(true, Ordering::Release)
    })?;

    let mut next_connect = Instant::now();
    let mut failures: u32 = 0;
    let mut next_weather = Instant::now();
    loop {
        if shared.wps_request.swap(false, Ordering::AcqRel) {
            run_wps(&mut wifi, shared)?;
            next_connect = Instant::now();
            failures = 0;
        }

        let online = wifi.is_connected().unwrap_or(false);
        if !online && Instant::now() >= next_connect && has_credentials(&wifi)? {
            shared.set_status(Status::Connecting);
            log::info!("WiFi: connecting");
            match wifi.connect().and_then(|()| wifi.wait_netif_up()) {
                Ok(()) => {
                    let ip = wifi.wifi().sta_netif().get_ip_info()?;
                    log::info!("WiFi: connected, IP {}", ip.ip);
                    next_weather = Instant::now();
                    failures = 0;
                }
                Err(e) => {
                    failures += 1;
                    let wait = if failures <= FAST_RETRIES {
                        FAST_RETRY
                    } else {
                        RETRY
                    };
                    log::warn!(
                        "WiFi: connect failed ({e}), retrying in {} s",
                        wait.as_secs()
                    );
                    let _ = wifi.disconnect();
                    next_connect = Instant::now() + wait;
                }
            }
        }

        let online = wifi.is_connected().unwrap_or(false);
        shared.set_status(if online {
            Status::Online
        } else {
            Status::Offline
        });
        if shared.weather_refresh.swap(false, Ordering::AcqRel) {
            // Location or key may have changed: drop the old forecast and fetch now.
            *shared
                .weather
                .lock()
                .map_err(|_| anyhow::anyhow!("weather lock poisoned"))? = None;
            next_weather = Instant::now();
        }
        let quiet = shared.quiet.load(Ordering::Acquire);
        // Settings are copied only when a fetch is due, not on every tick.
        let s = if online && !quiet && Instant::now() >= next_weather {
            Some(shared.settings()?)
        } else {
            None
        };
        if let Some(s) = s.filter(|s| !s.owm_api_key.is_empty()) {
            crate::heap::log("before weather fetch");
            let fetched = crate::weather::fetch(&s.owm_lat, &s.owm_lon, &s.owm_api_key);
            crate::heap::log("after weather fetch");
            match fetched {
                Ok(w) => {
                    log::info!(
                        "weather: {} hours, now {:?}",
                        w.hours().len(),
                        w.hours().first()
                    );
                    *shared
                        .weather
                        .lock()
                        .map_err(|_| anyhow::anyhow!("weather lock poisoned"))? = Some(w);
                    next_weather = Instant::now() + WEATHER_INTERVAL;
                }
                Err(e) => {
                    log::warn!("weather: fetch failed: {e:?}");
                    next_weather = Instant::now() + RETRY * 4; // retry in a minute
                }
            }
        }
        std::thread::sleep(TICK);
    }
}
