//! Passes `IPSTUBE_*` settings from the git-ignored `local.env` (KEY=VALUE per
//! line) to the firmware. Variables already set in the environment win.

fn main() {
    embuild::espidf::sysenv::output();

    println!("cargo:rerun-if-changed=local.env");
    for key in [
        "IPSTUBE_WIFI_SSID",
        "IPSTUBE_WIFI_PASSWORD",
        "IPSTUBE_TZ",
        "IPSTUBE_NTP_SERVER",
        "IPSTUBE_OWM_API_KEY",
        "IPSTUBE_OWM_LAT",
        "IPSTUBE_OWM_LON",
        "IPSTUBE_BACKLIGHTS",
        "IPSTUBE_QUIET_HOURS",
        "IPSTUBE_CLOCK_FACE",
        "IPSTUBE_NIGHT_BRIGHTNESS",
        "IPSTUBE_WEB_PASSWORD",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let checked = [
        "IPSTUBE_BACKLIGHTS",
        "IPSTUBE_QUIET_HOURS",
        "IPSTUBE_CLOCK_FACE",
        "IPSTUBE_NIGHT_BRIGHTNESS",
    ];
    let mut values: Vec<(&str, Option<String>)> = checked
        .iter()
        .map(|k| (*k, std::env::var(k).ok()))
        .collect();
    let text = std::fs::read_to_string("local.env").unwrap_or_default();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim(), value.trim().trim_matches('"'));
            // Template placeholders (`__enter_..._here__`) count as not set.
            let placeholder = value.starts_with("__") && value.ends_with("__");
            if key.starts_with("IPSTUBE_") && !placeholder && std::env::var_os(key).is_none() {
                println!("cargo:rustc-env={key}={value}");
                if let Some(slot) = values.iter_mut().find(|(k, _)| *k == key) {
                    slot.1 = Some(value.to_string());
                }
            }
        }
    }
    // Fail the build on a misspelled setting, instead of a boot loop on the clock.
    for (key, value) in &values {
        let Some(v) = value.as_deref() else { continue };
        let ok = match *key {
            "IPSTUBE_BACKLIGHTS" => matches!(v, "on" | "off" | "rain"),
            "IPSTUBE_CLOCK_FACE" => v == "font" || matches!(v.parse::<u8>(), Ok(1..=9)),
            "IPSTUBE_NIGHT_BRIGHTNESS" => v.parse::<u8>().is_ok(),
            _ => v == "none" || quiet_hours(v).is_some(),
        };
        if !ok {
            let expected = match *key {
                "IPSTUBE_BACKLIGHTS" => "'on', 'off' or 'rain'",
                "IPSTUBE_CLOCK_FACE" => "'font' or a clock face number from data/clockfaces.txt",
                "IPSTUBE_NIGHT_BRIGHTNESS" => "a display brightness 0..255",
                _ => "'none' or 'START-END' hours 0..23, e.g. '22-7'",
            };
            panic!("{key} must be {expected}, not '{v}'");
        }
    }
    clock_faces();
}

/// Writes `$OUT_DIR/clock_faces.rs` with every clock face of the repository
/// (`data/<face><digit>.bmp`, names from `data/clockfaces.txt`), checked here so
/// a broken image fails the build and not the clock.
fn clock_faces() {
    use embedded_graphics::{pixelcolor::Rgb565, prelude::OriginDimensions};

    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let data =
        std::fs::canonicalize("data").expect("the data/ folder with the clock faces is missing");
    let names_path = data.join("clockfaces.txt");
    println!("cargo:rerun-if-changed={}", names_path.display());
    let names = std::fs::read_to_string(&names_path).expect("data/clockfaces.txt is missing");
    let mut faces = Vec::new();
    for (i, name) in names
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .enumerate()
    {
        let face = i + 1;
        let mut files = Vec::new();
        for digit in 0..10 {
            let path = data.join(format!("{face}{digit}.bmp"));
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = std::fs::read(&path).unwrap_or_else(|e| {
                panic!("clock face {face}: cannot read {}: {e}", path.display())
            });
            let bmp = tinybmp::Bmp::<Rgb565>::from_slice(&bytes).unwrap_or_else(|e| {
                panic!(
                    "clock face {face}: {} is not a supported BMP: {e:?}",
                    path.display()
                )
            });
            let size = bmp.size();
            assert!(
                size.width <= 135 && size.height <= 240,
                "clock face {face}: {} is {}x{}, larger than the 135x240 display",
                path.display(),
                size.width,
                size.height
            );
            files.push(format!("include_bytes!({:?})", path.display().to_string()));
        }
        faces.push(format!("({:?}, [{}])", name, files.join(", ")));
    }
    let code = format!(
        "pub static CLOCK_FACES: &[(&str, [&[u8]; 10])] = &[{}];\n",
        faces.join(",\n")
    );
    std::fs::write(out.join("clock_faces.rs"), code).expect("cannot write clock_faces.rs");
}

/// Parses `START-END` (hours 0..=23); same rule as the firmware.
fn quiet_hours(v: &str) -> Option<(u8, u8)> {
    let (a, b) = v.split_once('-')?;
    let (a, b) = (a.trim().parse::<u8>().ok()?, b.trim().parse::<u8>().ok()?);
    (a < 24 && b < 24).then_some((a, b))
}
