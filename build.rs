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
        "IPSTUBE_OWM_CITY",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let Ok(text) = std::fs::read_to_string("local.env") else { return };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim(), value.trim().trim_matches('"'));
            // Template placeholders (`__enter_..._here__`) count as not set.
            let placeholder = value.starts_with("__") && value.ends_with("__");
            if key.starts_with("IPSTUBE_") && !placeholder && std::env::var_os(key).is_none() {
                println!("cargo:rustc-env={key}={value}");
            }
        }
    }
}
