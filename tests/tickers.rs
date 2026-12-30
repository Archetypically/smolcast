//! Stock tickers walk-through (plan §18, decision 049): the real exe with
//! tickers off, with 3 tickers, with weather + 2 tickers, and with a solo
//! ticker, driven with real keys like the smoke test (decision 029).
//!
//! Quotes are written before each start, so smolcast has nothing to ask Yahoo
//! Finance for and the test needs no network.
//!
//! Each state is saved as a picture in `ticker-screens/`, in the light and
//! then the dark Windows theme. It only runs where
//! `SMOLCAST_SMOKE_DESKTOP=disposable` says the machine is throwaway. Run it
//! with `cargo test --release --target x86_64-pc-windows-msvc --test tickers -- --ignored`.

#![cfg(windows)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RIGHT, VK_UP};

use common::*;
use smolcast::core::tickers::{Quote, QuoteCache};
use smolcast::core::weather::{Day, Forecast, Reading};

const SCREENS: &str = "ticker-screens";
/// The first scan of the Start menu, so pictures show a full list.
const SCAN: Duration = Duration::from_secs(4);

const BASE_SETTINGS: &str = "schema_version = 1\n\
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
fn tickers_are_off_until_added() {
    common::run(SCREENS, || {
        for (theme, dark) in [("light", false), ("dark", true)] {
            set_dark_apps(dark);
            off(theme);
            three_tickers(theme);
            weather_and_tickers(theme);
            solo_ticker(theme);
        }
    });
}

fn off(theme: &str) {
    // Even if a leftover tickers.json is on disk, starting with no tickers
    // configured deletes it and shows no ticker card.
    reset("", None, Some(sample_quotes(unix_ms_now())));
    let palette = launch();
    palette.picture(&format!("{theme}-1-off"));
    wait_until("leftover tickers.json to be deleted", || {
        !tickers_file().exists()
    });
}

fn three_tickers(theme: &str) {
    let extra = "tickers = [\"AAPL\", \"MSFT\", \"NVDA\"]\n";
    let now = unix_ms_now();
    reset(extra, None, Some(sample_quotes(now)));
    let palette = launch();
    palette.picture(&format!("{theme}-2-three-tickers"));

    // Up from the first entry reaches the card row; Right moves to the next card.
    key(VK_UP);
    thread::sleep(SETTLE);
    palette.picture(&format!("{theme}-3-first-selected"));
    key(VK_RIGHT);
    thread::sleep(SETTLE);
    palette.picture(&format!("{theme}-4-second-selected"));
}

fn weather_and_tickers(theme: &str) {
    let extra = format!(
        "tickers = [\"AAPL\", \"MSFT\"]\n\
         [weather]\ncity = \"Boston\"\nregion = \"Massachusetts, United States\"\n\
         latitude = {LATITUDE}\nlongitude = {LONGITUDE}\n"
    );
    let now = unix_ms_now();
    reset(&extra, Some(sample_forecast(now)), Some(sample_quotes(now)));
    let palette = launch();
    palette.picture(&format!("{theme}-5-weather-and-tickers"));
}

fn solo_ticker(theme: &str) {
    let extra = "tickers = [\"AAPL\"]\n";
    let now = unix_ms_now();
    reset(extra, None, Some(sample_quotes(now)));
    let palette = launch();
    palette.picture(&format!("{theme}-6-solo-ticker"));
}

fn launch() -> Window {
    let palette = Window::launch(
        Command::new(env!("CARGO_BIN_EXE_smolcast")),
        "smolcast",
        SCREENS,
    );
    palette.click(200, 24);
    thread::sleep(SCAN);
    palette
}

fn reset(extra_config: &str, forecast: Option<Forecast>, quotes: Option<QuoteCache>) {
    let (roaming, local_tickers, local_weather) = (config_file(), tickers_file(), weather_file());
    for file in [&roaming, &local_tickers] {
        let dir = file.parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(roaming, format!("{BASE_SETTINGS}{extra_config}")).unwrap();
    if let Some(f) = forecast {
        std::fs::write(local_weather, serde_json::to_vec(&f).unwrap()).unwrap();
    }
    if let Some(q) = quotes {
        std::fs::write(local_tickers, serde_json::to_vec(&q).unwrap()).unwrap();
    }
}

fn config_file() -> PathBuf {
    app_data().join("smolcast").join("config.toml")
}

fn tickers_file() -> PathBuf {
    local_app_data().join("smolcast").join("tickers.json")
}

fn weather_file() -> PathBuf {
    local_app_data().join("smolcast").join("weather.json")
}

fn unix_ms_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn sample_quotes(fetched_ms: i64) -> QuoteCache {
    let mut quotes = BTreeMap::new();
    quotes.insert(
        "AAPL".into(),
        Quote {
            symbol: "AAPL".into(),
            name: Some("Apple Inc.".into()),
            currency: "USD".into(),
            price: 338.66,
            change: Some(-4.74),
            change_percent: Some(-1.38),
            fetched_ms,
        },
    );
    quotes.insert(
        "MSFT".into(),
        Quote {
            symbol: "MSFT".into(),
            name: Some("Microsoft Corporation".into()),
            currency: "USD".into(),
            price: 462.15,
            change: Some(6.20),
            change_percent: Some(1.36),
            fetched_ms,
        },
    );
    quotes.insert(
        "NVDA".into(),
        Quote {
            symbol: "NVDA".into(),
            name: Some("NVIDIA Corporation".into()),
            currency: "USD".into(),
            price: 148.90,
            change: Some(3.12),
            change_percent: Some(2.14),
            fetched_ms,
        },
    );
    QuoteCache { quotes }
}

fn sample_forecast(now: i64) -> Forecast {
    const HOUR: i64 = 60 * 60;
    let this_hour = now / 1000 / HOUR;
    let utc_offset = (13 - this_hour.rem_euclid(24)) * HOUR;
    let today = (now / 1000 + utc_offset).div_euclid(24 * HOUR);
    let reading = Reading {
        time: this_hour * HOUR,
        temperature: 2.0,
        feels_like: -2.0,
        humidity: 55.0,
        wind: 12.0,
        code: 2,
        daylight: true,
    };
    Forecast {
        latitude: LATITUDE,
        longitude: LONGITUDE,
        fetched_ms: now,
        utc_offset,
        current: reading.clone(),
        hours: vec![reading],
        days: vec![Day {
            date: today,
            low: -5.0,
            high: 4.0,
            rain_chance: Some(20.0),
            code: 2,
        }],
    }
}
