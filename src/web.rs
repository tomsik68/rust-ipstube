//! Settings page at `http://ipstube.local/`, protected by HTTP Basic Auth with
//! `IPSTUBE_WEB_PASSWORD` (any user name). Changes apply at once and are kept in NVS.

use std::sync::Arc;

use base64::Engine;
use esp_idf_svc::http::server::{Configuration, EspHttpConnection, EspHttpServer, Request};
use esp_idf_svc::http::Method;
use esp_idf_svc::io::Write;

use crate::net::Shared;
use crate::settings::{self, Backlights, ClockFace, Settings, Store};

/// Largest form body accepted.
const MAX_BODY: usize = 2048;

pub fn start(shared: Arc<Shared>, store: Arc<Store>) -> anyhow::Result<EspHttpServer<'static>> {
    let mut server = EspHttpServer::new(&Configuration {
        stack_size: 10 * 1024,
        ..Default::default()
    })?;

    let (get_shared, post_shared, post_store) = (shared.clone(), shared, store);
    server.fn_handler("/", Method::Get, move |req| -> anyhow::Result<()> {
        if !authorized(&req) {
            return deny(req);
        }
        let s = get_shared.settings()?;
        respond(req, &page(&s, None))
    })?;
    server.fn_handler("/", Method::Post, move |mut req| -> anyhow::Result<()> {
        if !authorized(&req) {
            return deny(req);
        }
        let mut body = Vec::new();
        let mut chunk = [0u8; 256];
        loop {
            let n = req.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
            if body.len() > MAX_BODY {
                anyhow::bail!("form too large");
            }
        }
        let form: Vec<(String, String)> = String::from_utf8_lossy(&body)
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| (url_decode(k), url_decode(v)))
            .collect();

        let message = if form.iter().any(|(k, _)| k == "reset") {
            post_store.reset()?;
            post_shared.replace_settings(post_store.load()?)?;
            log::info!("web: settings reset to the build values");
            "Settings reset to the values from local.env.".to_string()
        } else {
            let mut s = post_shared.settings()?;
            let mut errors = Vec::new();
            for (key, value) in &form {
                if key == "owm_key" && value.is_empty() {
                    continue; // empty = keep the stored key
                }
                if let Err(e) = s.set(key, value) {
                    errors.push(e);
                }
            }
            if errors.is_empty() {
                post_store.save(&s)?;
                post_shared.replace_settings(s)?;
                log::info!("web: settings saved");
                "Saved.".to_string()
            } else {
                format!("Not saved: {}", errors.join("; "))
            }
        };
        let s = post_shared.settings()?;
        respond(req, &page(&s, Some(&message)))
    })?;
    log::info!("web: settings page at http://ipstube.local/");
    Ok(server)
}

fn authorized(req: &Request<&mut EspHttpConnection>) -> bool {
    let Some(credentials) = req
        .header("Authorization")
        .and_then(|h| h.strip_prefix("Basic "))
        .and_then(|b64| {
            base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .ok()
        })
    else {
        return false;
    };
    let password = credentials
        .splitn(2, |&b| b == b':')
        .nth(1)
        .unwrap_or_default();
    // Compare without an early exit, so the time taken does not reveal a matching prefix.
    let expected = settings::WEB_PASSWORD.as_bytes();
    password.len() == expected.len()
        && password
            .iter()
            .zip(expected)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn deny(req: Request<&mut EspHttpConnection>) -> anyhow::Result<()> {
    let mut resp = req.into_response(
        401,
        Some("Unauthorized"),
        &[("WWW-Authenticate", "Basic realm=\"IPSTube\"")],
    )?;
    resp.write_all(b"Password required")?;
    Ok(())
}

fn respond(req: Request<&mut EspHttpConnection>, html: &str) -> anyhow::Result<()> {
    let mut resp = req.into_response(
        200,
        None,
        &[
            ("Content-Type", "text/html; charset=utf-8"),
            ("Cache-Control", "no-store"),
        ],
    )?;
    resp.write_all(html.as_bytes())?;
    Ok(())
}

/// Decodes `application/x-www-form-urlencoded` text (`+` and `%XX`).
fn url_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        char::from(b).to_digit(16).map(|d| d as u8)
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => match (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            ) {
                (Some(hi), Some(lo)) => {
                    out.push(hi << 4 | lo);
                    i += 2;
                }
                _ => out.push(b'%'), // not an escape: keep it as typed
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn option(value: &str, label: &str, selected: bool) -> String {
    format!(
        "<option value=\"{}\"{}>{}</option>",
        esc(value),
        if selected { " selected" } else { "" },
        esc(label)
    )
}

fn page(s: &Settings, message: Option<&str>) -> String {
    let leds: String = Backlights::ALL
        .iter()
        .map(|b| {
            let label = match b {
                Backlights::On => "On",
                Backlights::Off => "Off",
                Backlights::Rain => "Blue when it rains or snows this hour",
            };
            option(b.as_str(), label, *b == s.backlights)
        })
        .collect();
    let mut faces = option("font", "Built-in font", s.clock_face == ClockFace::Font);
    for (i, (name, _)) in crate::CLOCK_FACES.iter().enumerate() {
        faces += &option(
            &(i + 1).to_string(),
            name,
            s.clock_face == ClockFace::Image(i),
        );
    }
    let key_hint = if s.owm_api_key.is_empty() {
        "not set"
    } else {
        "set; leave empty to keep it"
    };
    let message = message.map_or_else(String::new, |m| format!("<p class=\"msg\">{}</p>", esc(m)));
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>IPSTube</title><style>
body{{font-family:system-ui,sans-serif;max-width:32rem;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}}
label{{display:block;margin:1rem 0 .3rem}}input,select{{width:100%;padding:.5rem;box-sizing:border-box;background:#222;color:#eee;border:1px solid #444;border-radius:4px}}
small{{color:#999}}button{{margin-top:1.5rem;padding:.6rem 1.2rem;border:0;border-radius:4px;background:#e8792b;color:#111;font-weight:bold}}
button.secondary{{background:#333;color:#eee}}.msg{{padding:.6rem;background:#223;border-left:3px solid #e8792b}}h1{{color:#e8792b}}
</style></head><body><h1>IPSTube</h1>{message}
<form method="post">
<label>Clock face (displays 1-4)</label><select name="clock_face">{faces}</select>
<label>LEDs behind the displays</label><select name="backlights">{leds}</select>
<label>Quiet hours</label><input name="quiet_hours" value="{quiet}"><small>START-END in local hours, e.g. 22-7, or none. LEDs and weather displays off, displays dimmed, no weather fetches.</small>
<label>Night brightness</label><input name="night_bright" type="number" min="0" max="255" value="{night}"><small>0..255 during quiet hours; 0 turns the displays off.</small>
<label>Time zone</label><input name="tz" value="{tz}"><small>POSIX rule, e.g. CET-1CEST,M3.5.0,M10.5.0/3</small>
<label>Weather location</label><input name="owm_lat" value="{lat}" placeholder="latitude"><input name="owm_lon" value="{lon}" placeholder="longitude" style="margin-top:.4rem">
<label>OpenWeatherMap API key</label><input name="owm_key" type="password" autocomplete="off" placeholder="{key_hint}"><small>Needs the One Call 3.0 subscription.</small>
<button type="submit">Save</button></form>
<form method="post"><button class="secondary" name="reset" value="1" type="submit">Reset to local.env values</button></form>
</body></html>"#,
        quiet = esc(&s.get("quiet_hours")),
        night = s.night_brightness,
        tz = esc(&s.tz),
        lat = esc(&s.owm_lat),
        lon = esc(&s.owm_lon),
    )
}
