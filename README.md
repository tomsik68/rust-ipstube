# rust-ipstube — EleksTubeHAX in Rust for the IPSTube H401/H402 (classic ESP32)

A Rust rewrite of the [EleksTubeHAX](https://github.com/aly-fly/EleksTubeHAX)
firmware for the **IPSTube H401/H402 with a classic ESP32** (EleksTubeHAX
PlatformIO env `IPSTube`), built on
[esp-idf-svc](https://github.com/esp-rs/esp-idf-svc). It started inside the
EleksTubeHAX repository and was split out with its history.

It is not a full port: it drives one clock with its own layout. The ESP32-S3
version (`IPSTube_Gen3`), the other clock models, the button menu, MQTT/Home
Assistant and the LED strip mod are not supported.

## What it shows

| Display | Content |
|---|---|
| 1–4 | Hours and minutes, drawn with a clock face from `data/` (from EleksTubeHAX) or a built-in font |
| 5 | Forecast hour (`NOW`, or `TODAY` / `TOMORROW` above the hour) and its temperature |
| 6 | Rain/snow type, chance of precipitation and millimetres in that hour |

Displays 5 and 6 step through the current hour and the next 12, one hour every
5 seconds, always starting at `NOW`. The chance turns blue from 40 % (white for
snow). Updates are drawn off-screen and sent in one transfer, so nothing flashes.

Other features:

- **Time:** NTP, written back to the DS1302 RTC (kept in UTC, as in the C++
  firmware); POSIX time zone with automatic daylight saving time.
- **Weather:** [OpenWeatherMap One Call API 3.0](https://openweathermap.org/api/one-call-3)
  (hourly), fetched every 10 minutes.
- **WiFi:** push-button WPS (2.4 GHz only); credentials are kept in NVS.
- **Quiet hours** (default 22–7): displays dimmed, weather displays and LEDs off,
  no weather fetches.
- **LEDs behind the displays:** `on`, `off`, or `rain` (blue while the current
  hour may have rain or snow).
- **Settings page** at `http://ipstube.local/`.

## Setup

### Toolchain

The ESP32 is an Xtensa chip, which needs Espressif's Rust toolchain:

```sh
cargo install espup ldproxy espflash --locked
espup install
. ~/export-esp.sh        # in every new shell before building
```

The first build downloads ESP-IDF v5.3.3 into `.embuild/` and takes 10–20 minutes.

### Settings: `local.env`

Copy the template and fill it in:

```sh
cp local.env.example local.env
```

`local.env` is git-ignored; it holds your API key and passwords. Values are
compiled into the firmware. Environment variables of the same name take
precedence, and lines left at a `__placeholder__` count as not set. `build.rs`
checks the values, so a typo fails the build instead of the clock.

| Setting | Default | Meaning |
|---|---|---|
| `IPSTUBE_WEB_PASSWORD` | – | Password for the settings page; without it the page is off |
| `IPSTUBE_WIFI_SSID`, `IPSTUBE_WIFI_PASSWORD` | – | Optional fallback WiFi (normally WPS) |
| `IPSTUBE_NTP_SERVER` | `pool.ntp.org` | NTP server |
| `IPSTUBE_TZ` | `UTC0` | POSIX time zone, e.g. `CET-1CEST,M3.5.0,M10.5.0/3` |
| `IPSTUBE_OWM_API_KEY` | – | OpenWeatherMap key with the "One Call by Call" subscription |
| `IPSTUBE_OWM_LAT`, `IPSTUBE_OWM_LON` | `48.1486`, `17.1077` | Weather location (Bratislava) |
| `IPSTUBE_CLOCK_FACE` | `1` | `1`–`7` from `data/clockfaces.txt`, or `font` |
| `IPSTUBE_BACKLIGHTS` | `on` | `on`, `off` or `rain` |
| `IPSTUBE_QUIET_HOURS` | `22-7` | `START-END` local hours, or `none` |
| `IPSTUBE_NIGHT_BRIGHTNESS` | `20` | Display brightness in quiet hours, 0–255 |

The first four are fixed at build time. The others are only defaults: once a
value is saved on the settings page, the clock uses that one.

One Call 3.0 allows 1,000 free calls a day; the clock makes at most 144. Set a
daily limit in your OpenWeatherMap account so the card on file is never charged.

## Build and flash

```sh
cargo build --release
```

The IPSTube has no automatic reset, so put it into download mode by hand:

1. Unplug the USB cable.
2. Hold the button on the back (GPIO0) and plug the cable back in; the displays stay dark.
3. Release the button and flash (replace `<PORT>`, e.g. `/dev/ttyUSB0` or `COM5`):

```sh
espflash flash --chip esp32 --port <PORT> --before no-reset --after hard-reset \
  --flash-size 8mb --flash-mode dio --flash-freq 40mhz \
  target/xtensa-esp32-espidf/release/elekstubehax-ipstube
```

4. Unplug and plug in again **without** the button to start the new firmware.

The flash settings (DIO, 40 MHz) are required: the IPSTube's flash chip is
unstable with QIO/80 MHz.

Serial log (115200 baud), e.g. `espflash monitor --port <PORT>` or any terminal
program. It logs the start-up, WiFi, NTP syncs and weather fetches.

## First start

1. **WiFi:** without stored credentials the clock starts WPS by itself;
   displays 5 and 6 show `WPS`. Press the WPS button on your router within
   about two minutes (it must serve 2.4 GHz with WPA2). To run WPS again later,
   hold the clock's button for 3 seconds.
2. **Time:** the clock shows the RTC time at once and corrects it from NTP a few
   seconds after WiFi is up.
3. **Weather:** appears a few seconds later; `--` means no data yet (check the
   serial log for a `401` from OpenWeatherMap if it stays).

## Settings page

Open `http://ipstube.local/` (or `http://<clock IP>/`; the IP is in the serial
log), enter any user name and `IPSTUBE_WEB_PASSWORD`. You can change the clock
face, LED mode, quiet hours, night brightness, time zone, weather location and
API key. Changes are checked, apply at once and are kept in NVS across restarts
and new firmware; "Reset to local.env values" forgets them.

The API key is never shown on the page: an empty key field keeps the stored one.
The page uses plain HTTP, so the password and key cross your home network
unencrypted. `ipstube.local` needs mDNS on the client (built into macOS, iOS and
Windows; Avahi or systemd-resolved on Linux; often missing on Android).

## Going back to the C++ firmware

Flash the full image of the C++ firmware (`FW_IPSTube_v<version>.bin` from the
`firmware/` folder or the releases of EleksTubeHAX). This replaces the whole
flash, including the partition table and the stored settings:

```sh
esptool --port <PORT> --before no-reset write-flash 0x0 FW_IPSTube_v<version>.bin
```

Or restore a full backup made before the first Rust flash with
`esptool --port <PORT> --before no-reset read-flash 0 0x800000 backup.bin`.

## Code

| File | Purpose |
|---|---|
| `src/main.rs` | Hardware setup, display layout and the main loop |
| `src/canvas.rs` | Off-screen 135×240 buffer for flicker-free updates |
| `src/ds1302.rs` | Bit-banged DS1302 RTC driver |
| `src/backlights.rs` | WS2812 LEDs over RMT |
| `src/net.rs` | WiFi, WPS, SNTP, mDNS and the weather schedule |
| `src/weather.rs` | OpenWeatherMap One Call 3.0 client |
| `src/settings.rs` | Runtime settings and their NVS storage |
| `src/web.rs` | Settings page |
| `build.rs` | Reads `local.env`, checks settings, embeds the clock faces |
| `data/` | Clock faces from EleksTubeHAX: `clockfaces.txt` and `<face><digit>.bmp` |

Hardware notes found while porting:

- The six ST7789 controllers share SPI, DC and reset, and need **SPI mode 3**
  (as in TFT_eSPI); mode 0 leaves them dark.
- On these pins (GPIO32/33, through the GPIO matrix) ESP-IDF allows 40 MHz only
  in half-duplex mode; the displays are write-only anyway.
- The enable pin (GPIO4) is active low and dims all displays at once through PWM.
- WPS stores the router's channel as a hint, which makes the first connect after
  start-up time out; the firmware drops it at start-up.

## License

GPL-3.0-or-later, like EleksTubeHAX, from which this firmware is derived (see
`LICENSE`). The clock face images in `data/` come from EleksTubeHAX.
