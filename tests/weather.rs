//! Weather walk-through (plan §17, decision 046): the real exe with weather
//! off, then with a city, driven with real keys like the smoke test
//! (decision 029). It checks that weather stays off until there is a city,
//! that the card opens the forecast, and that changing the unit and removing
//! the city reach `config.toml` and `weather.json`.
//!
//! The city and a fresh forecast are written before the start, so smolcast
//! has nothing to ask Open-Meteo for and the test needs no network.
//!
//! Each state is saved as a picture in `weather-screens/`, in the light and
//! then the dark Windows theme. It only runs where
//! `SMOLCAST_SMOKE_DESKTOP=disposable` says the machine is throwaway. Run it
//! with `cargo test --release --target x86_64-pc-windows-msvc --test weather -- --ignored`.

#![cfg(windows)]

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_RIGHT, VK_SHIFT, VK_U, VK_UP,
};

use common::*;
use smolcast::core::weather::{Day, Forecast, Reading};

const SCREENS: &str = "weather-screens";
/// The first scan of the Start menu, so pictures show a full list.
const SCAN: Duration = Duration::from_secs(4);

const SETTINGS: &str = "schema_version = 1\n\
     [settings]\n\
     summon_hotkey = \"control+alt+Space\"\n\
     clipboard_capture = false\n\
     clipboard_max_entries = 100\n\
     clipboard_max_item_bytes = 8388608\n\
     clipboard_max_total_bytes = 67108864\n\
     reduce_motion = \"on\"\n\
     check_for_updates = false\n";
const LATITUDE: f64 = 42.35843;
const LONGITUDE: f64 = -71.05977;

#[test]
#[ignore = "drives the desktop; CI runs it with --ignored"]
fn weather_is_off_until_a_city_is_added() {
    common::run(SCREENS, || {
        for (theme, dark) in [("light", false), ("dark", true)] {
            set_dark_apps(dark);
            off(theme);
            with_a_city(theme);
        }
    });
}

fn off(theme: &str) {
    reset(None);
    let palette = launch();
    palette.picture(&format!("{theme}-1-off"));
    type_text("weather");
    thread::sleep(SETTLE);
    palette.next(&format!("{theme}-2-add-a-city"));
    assert!(!forecast_file().exists(), "a forecast without a city");
}

fn with_a_city(theme: &str) {
    let city = format!(
        "[weather]\ncity = \"Boston\" # home\nregion = \"Massachusetts, United States\"\n\
         latitude = {LATITUDE}\nlongitude = {LONGITUDE}\n"
    );
    reset(Some(&city));
    let palette = launch();
    palette.picture(&format!("{theme}-3-root-card"));

    // Up from the first entry reaches the card.
    key(VK_UP);
    thread::sleep(SETTLE);
    palette.picture(&format!("{theme}-4-card-selected"));
    palette.next(&format!("{theme}-5-forecast"));
    for _ in 0..3 {
        key(VK_RIGHT);
    }
    thread::sleep(SETTLE);
    palette.picture(&format!("{theme}-6-later-hour"));

    chord(VK_CONTROL, VK_U);
    wait_until("the unit to be saved", || config().contains("unit = "));
    assert!(
        config().contains("# home"),
        "the comment went: {}",
        config()
    );
    thread::sleep(SETTLE);
    palette.picture(&format!("{theme}-7-other-unit"));

    // Change City, and back without changing it.
    palette.next(&format!("{theme}-8-change-city"));
    key(VK_ESCAPE);
    thread::sleep(SETTLE);

    chord(VK_SHIFT, VK_DELETE);
    wait_until("the city to be removed", || !config().contains("[weather]"));
    wait_until("the forecast to be deleted", || !forecast_file().exists());
}

fn launch() -> Window {
    let palette = Window::launch(
        Command::new(env!("CARGO_BIN_EXE_smolcast")),
        "smolcast",
        SCREENS,
    );
    // Back into the search field.
    palette.click(200, 24);
    thread::sleep(SCAN);
    palette
}

/// Fresh state, with `city` (a `[weather]` table) and its forecast if given.
fn reset(city: Option<&str>) {
    let (roaming, local) = (config_file(), forecast_file());
    for file in [&roaming, &local] {
        let dir = file.parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(roaming, format!("{SETTINGS}{}", city.unwrap_or_default())).unwrap();
    if city.is_some() {
        std::fs::write(local, serde_json::to_vec(&forecast()).unwrap()).unwrap();
    }
}

fn config_file() -> PathBuf {
    app_data().join("smolcast").join("config.toml")
}

fn config() -> String {
    std::fs::read_to_string(config_file()).unwrap()
}

fn forecast_file() -> PathBuf {
    local_app_data().join("smolcast").join("weather.json")
}

/// A winter afternoon in Boston, whatever the time is now.
fn forecast() -> Forecast {
    const HOUR: i64 = 60 * 60;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // The offset that makes it 1 PM in the city.
    let this_hour = now / 1000 / HOUR;
    let utc_offset = (13 - this_hour.rem_euclid(24)) * HOUR;
    let today = (now / 1000 + utc_offset).div_euclid(24 * HOUR);
    let codes = [3, 2, 71, 73, 73, 75, 71, 3, 1, 0, 0, 0];
    let reading = |hour: i64| Reading {
        time: (this_hour + hour) * HOUR,
        temperature: 1.5 - 0.6 * hour as f64,
        feels_like: -3.0 - 0.7 * hour as f64,
        humidity: (54 + 3 * hour) as f64,
        wind: 14.0 + hour as f64,
        code: codes[hour as usize],
        daylight: hour < 4,
    };
    let day = |(date, (low, high, rain, code)): (i64, (f64, f64, f64, u8))| Day {
        date: today + date,
        low,
        high,
        rain_chance: Some(rain),
        code,
    };
    let days = [
        (-6.0, 2.0, 80.0, 73),
        (-9.0, -1.0, 10.0, 0),
        (-3.0, 4.0, 0.0, 2),
        (2.0, 9.0, 65.0, 61),
        (1.0, 6.0, 40.0, 45),
    ];
    Forecast {
        latitude: LATITUDE,
        longitude: LONGITUDE,
        fetched_ms: now,
        utc_offset,
        current: reading(0),
        hours: (0..codes.len() as i64).map(reading).collect(),
        days: (0..).zip(days).map(day).collect(),
    }
}
