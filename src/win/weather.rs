//! Weather requests to Open-Meteo (plan §17, decision 046).
//!
//! Each request is one short-lived thread that sends one GET and delivers one
//! event. There is no resident thread: the model asks when the palette is
//! summoned or the user searches for a city, so nothing runs while hidden.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::{self, JoinHandle};

use crate::app::model::{AppEvent, Wake};
use crate::core::weather::{self, City, Forecast, MAX_JSON_BYTES};
use crate::win::http::{self, HttpError};
use crate::win::persistence::unix_ms_now;

/// One question for Open-Meteo. The answer carries the same `generation`.
#[derive(Clone)]
pub enum WeatherRequest {
    Forecast {
        generation: u64,
        latitude: f64,
        longitude: f64,
    },
    Cities {
        generation: u64,
        query: String,
    },
}

/// Ask on a thread of its own.
pub fn spawn(
    request: WeatherRequest,
    cancel: Arc<AtomicBool>,
    wake: Wake,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("smolcast-weather".into())
        .spawn(move || {
            wake.send(match request {
                WeatherRequest::Forecast {
                    generation,
                    latitude,
                    longitude,
                } => AppEvent::ForecastReady {
                    generation,
                    result: forecast(latitude, longitude, &cancel),
                },
                WeatherRequest::Cities { generation, query } => AppEvent::CitiesFound {
                    generation,
                    result: cities(&query, &cancel),
                },
            });
        })
}

fn forecast(latitude: f64, longitude: f64, cancel: &AtomicBool) -> Result<Forecast, String> {
    let json = get(&weather::forecast_url(latitude, longitude), cancel)?;
    weather::parse_forecast(&json, latitude, longitude, unix_ms_now()).map_err(unreadable)
}

fn cities(query: &str, cancel: &AtomicBool) -> Result<Vec<City>, String> {
    let json = get(&weather::city_search_url(query), cancel)?;
    weather::parse_cities(&json).map_err(unreadable)
}

fn get(url: &str, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    http::get(url, "application/json", MAX_JSON_BYTES, cancel).map_err(|e| match e {
        HttpError::Status(429) => "Open-Meteo has had too many requests from this network.".into(),
        HttpError::Status(code) => format!("Open-Meteo answered with error {code}."),
        // WinHTTP's own messages are often empty.
        _ => "Could not reach Open-Meteo.".into(),
    })
}

fn unreadable(_: serde_json::Error) -> String {
    "Open-Meteo's answer could not be read.".into()
}
