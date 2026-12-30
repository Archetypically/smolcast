//! Stock quote requests to Yahoo Finance (plan §18, decision 049).
//!
//! Each request is one short-lived thread that sends one GET (with a fallback
//! from `query1` to `query2`) and delivers one event. There is no resident
//! thread: the model asks on summon when a quote is stale or when a symbol is
//! added, so nothing runs while hidden.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::{self, JoinHandle};

use crate::app::model::{AppEvent, Wake};
use crate::core::tickers::{self, MAX_JSON_BYTES, ParseError, Quote};
use crate::win::http::{self, HttpError};
use crate::win::persistence::unix_ms_now;

/// One quote request. The answer carries the same `generation` and `symbol`.
#[derive(Clone, Debug)]
pub struct TickerRequest {
    pub generation: u64,
    pub symbol: String,
}

/// Why a quote request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TickerError {
    /// The provider reported that this symbol does not exist.
    UnknownSymbol,
    /// Network, rate-limit, or parse error.
    Failed(String),
}

impl std::fmt::Display for TickerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TickerError::UnknownSymbol => f.write_str("Unknown symbol."),
            TickerError::Failed(message) => f.write_str(message),
        }
    }
}

/// Ask on a thread of its own.
pub fn spawn(
    request: TickerRequest,
    cancel: Arc<AtomicBool>,
    wake: Wake,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("smolcast-ticker".into())
        .spawn(move || {
            let result = fetch(&request.symbol, &cancel);
            wake.send(AppEvent::TickerReady {
                generation: request.generation,
                symbol: request.symbol,
                result,
            });
        })
}

fn fetch(symbol: &str, cancel: &AtomicBool) -> Result<Quote, TickerError> {
    let urls = tickers::quote_urls(symbol);
    let mut last_err = None;
    for url in &urls {
        match http::get(url, "application/json", MAX_JSON_BYTES, cancel) {
            Ok(json) => {
                return tickers::parse_quote(&json, symbol, unix_ms_now()).map_err(|e| match e {
                    ParseError::NotFound => TickerError::UnknownSymbol,
                    ParseError::Unreadable => {
                        TickerError::Failed("Yahoo Finance's answer could not be read.".into())
                    }
                });
            }
            Err(HttpError::Status(404)) => return Err(TickerError::UnknownSymbol),
            Err(HttpError::Cancelled) => return Err(TickerError::Failed("Cancelled.".into())),
            Err(e) => last_err = Some(e),
        }
    }
    Err(match last_err {
        Some(HttpError::Status(429)) => {
            TickerError::Failed("Yahoo Finance has had too many requests.".into())
        }
        Some(HttpError::Status(code)) => {
            TickerError::Failed(format!("Yahoo Finance answered with error {code}."))
        }
        _ => TickerError::Failed("Could not reach Yahoo Finance.".into()),
    })
}
