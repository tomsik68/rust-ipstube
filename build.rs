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
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let Ok(text) = std::fs::read_to_string("local.env") else {
        check_backlights(std::env::var("IPSTUBE_BACKLIGHTS").ok().as_deref());
        return;
    };
    let mut backlights = std::env::var("IPSTUBE_BACKLIGHTS").ok();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim(), value.trim().trim_matches('"'));
            // Template placeholders (`__enter_..._here__`) count as not set.
            let placeholder = value.starts_with("__") && value.ends_with("__");
            if key.starts_with("IPSTUBE_") && !placeholder && std::env::var_os(key).is_none() {
                println!("cargo:rustc-env={key}={value}");
                if key == "IPSTUBE_BACKLIGHTS" {
                    backlights = Some(value.to_string());
                }
            }
        }
    }
    check_backlights(backlights.as_deref());
}

/// Fails the build on a misspelled `IPSTUBE_BACKLIGHTS`, instead of a boot loop on the clock.
fn check_backlights(value: Option<&str>) {
    if let Some(v) = value.filter(|v| !matches!(*v, "on" | "off")) {
        panic!("IPSTUBE_BACKLIGHTS must be 'on' or 'off', not '{v}'");
    }
}
