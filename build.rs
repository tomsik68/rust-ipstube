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
    let face = values
        .iter()
        .find(|(k, _)| *k == "IPSTUBE_CLOCK_FACE")
        .and_then(|(_, v)| v.clone())
        .unwrap_or_else(|| "1".to_string());
    clock_face(&face);
}

/// Writes `$OUT_DIR/clock_face.rs` with the digit images of clock face `face`
/// (`data/<face><digit>.bmp`, as in the C++ firmware), or none for `font`.
fn clock_face(face: &str) {
    use embedded_graphics::{pixelcolor::Rgb565, prelude::OriginDimensions};

    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let code = if face == "font" {
        "pub static CLOCK_FACE: Option<[&[u8]; 10]> = None;\n".to_string()
    } else {
        let data =
            std::fs::canonicalize("../../data").expect("the repository's data/ folder is missing");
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
        format!(
            "pub static CLOCK_FACE: Option<[&[u8]; 10]> = Some([{}]);\n",
            files.join(", ")
        )
    };
    std::fs::write(out.join("clock_face.rs"), code).expect("cannot write clock_face.rs");
}

/// Parses `START-END` (hours 0..=23); same rule as the firmware.
fn quiet_hours(v: &str) -> Option<(u8, u8)> {
    let (a, b) = v.split_once('-')?;
    let (a, b) = (a.trim().parse::<u8>().ok()?, b.trim().parse::<u8>().ok()?);
    (a < 24 && b < 24).then_some((a, b))
}
