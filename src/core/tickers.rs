//! Stock tickers (plan §18, decision 049): symbol validation, quote parsing,
//! freshness, and formatting.
//!
//! Windows-free and host-testable. The Windows side (`win/tickers.rs`) does
//! the HTTP. Nothing here runs until the user adds a ticker.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::weather;
use super::web::encode;

/// Maximum cards in the root card area, weather included.
pub const MAX_CARDS: usize = 3;
/// Maximum symbols saved in `[settings].tickers`.
pub const MAX_TICKERS: usize = MAX_CARDS;
/// Longest ticker symbol accepted (e.g. `BRK-B`, `7203.T`, `^GSPC`).
pub const MAX_SYMBOL_CHARS: usize = 16;

/// A quote this old is refreshed on the next summon.
const FRESH: Duration = Duration::from_secs(60);
/// Attempts are at least this far apart, so an offline PC does not ask on
/// every summon.
const RETRY: Duration = Duration::from_secs(60);
/// A quote this old shows its age on the card, in milliseconds.
pub const CARD_AGE_MS: i64 = 60 * 1000;
/// Largest answer accepted. A 1-day chart JSON is a few KB.
pub const MAX_JSON_BYTES: u64 = 256 * 1024;

/// A quote for one stock symbol, as kept in `tickers.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub currency: String,
    pub price: f64,
    /// Today's change in currency units, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<f64>,
    /// Today's percentage change, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_percent: Option<f64>,
    /// Unix milliseconds when this quote was fetched.
    pub fetched_ms: i64,
}

/// Cached quotes persisted in `%LOCALAPPDATA%\smolcast\tickers.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QuoteCache {
    #[serde(default)]
    pub quotes: BTreeMap<String, Quote>,
}

/// Normalize a user-typed ticker symbol: trim, strip a leading `$`, uppercase.
pub fn normalize_symbol(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix('$').unwrap_or(trimmed).trim();
    stripped.to_ascii_uppercase()
}

/// Whether `symbol` is a valid normalized stock symbol.
pub fn is_valid_symbol(symbol: &str) -> bool {
    symbol_problem(symbol).is_none()
}

/// Human-readable validation problem for a symbol, or `None` if valid.
pub fn symbol_problem(symbol: &str) -> Option<String> {
    if symbol.is_empty() {
        return Some("symbol must be nonempty".into());
    }
    if symbol.len() > MAX_SYMBOL_CHARS {
        return Some(format!("symbol exceeds {MAX_SYMBOL_CHARS} characters"));
    }
    let bytes = symbol.as_bytes();
    if !(bytes[0].is_ascii_alphanumeric() || bytes[0] == b'^') {
        return Some("symbol must start with a letter, digit, or '^'".into());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'^'))
    {
        return Some("symbol may only use letters, digits, '.', '-' or '^'".into());
    }
    None
}

/// Whether to ask for a quote now, given when the last one arrived and when
/// one was last asked for. A clock set back counts as due.
pub fn due(now_ms: i64, fetched_ms: Option<i64>, asked_ms: Option<i64>) -> bool {
    let past = |at: Option<i64>, wait: Duration| {
        at.is_none_or(|at| now_ms < at || now_ms - at >= wait.as_millis() as i64)
    };
    past(fetched_ms, FRESH) && past(asked_ms, RETRY)
}

/// True when the quote is no longer fresh and its card should show its age.
pub fn is_stale(now_ms: i64, fetched_ms: i64) -> bool {
    now_ms < fetched_ms || now_ms - fetched_ms >= CARD_AGE_MS
}

/// How long ago `fetched_ms` was: "just now", "3 min ago", "2 h ago".
pub fn age(now_ms: i64, fetched_ms: i64) -> String {
    weather::age(now_ms, fetched_ms)
}

/// Format a stock price with its currency symbol or code (e.g. `$338.66`,
/// `$1,234.56`, `€42.10`, `¥1,520`, `12.34 CAD`).
pub fn format_price(price: f64, currency: &str) -> String {
    let decimals = if matches!(currency, "JPY" | "KRW") {
        0
    } else if price.abs() > 0.0 && price.abs() < 1.0 {
        4
    } else {
        2
    };
    let num = format_grouped(price, decimals);
    match currency {
        "USD" => format!("${num}"),
        "EUR" => format!("€{num}"),
        "GBP" => format!("£{num}"),
        "JPY" => format!("¥{num}"),
        "" => num,
        other => format!("{num} {other}"),
    }
}

/// Format today's change and percent in normal text with a leading `+` or `-`
/// (e.g. `+4.74 (+1.38%)`, `-4.74 (-1.38%)`, `0.00 (0.00%)`).
pub fn format_change(change: f64, percent: f64) -> String {
    let change = zero_if_tiny(change, 0.005);
    let percent = zero_if_tiny(percent, 0.005);
    let sign = if change > 0.0 { "+" } else { "" };
    let pct_sign = if percent > 0.0 { "+" } else { "" };
    format!("{sign}{change:.2} ({pct_sign}{percent:.2}%)")
}

/// Compact percent-only change for narrow cards (e.g. `+1.38%`, `-1.38%`).
pub fn format_percent(percent: f64) -> String {
    let percent = zero_if_tiny(percent, 0.005);
    let sign = if percent > 0.0 { "+" } else { "" };
    format!("{sign}{percent:.2}%")
}

fn zero_if_tiny(value: f64, epsilon: f64) -> f64 {
    if value.abs() < epsilon { 0.0 } else { value }
}

/// Format a non-negative or signed number with comma thousands separators.
fn format_grouped(value: f64, decimals: usize) -> String {
    let negative = value < 0.0 && value.abs() >= 10f64.powi(-(decimals as i32)) * 0.5;
    let formatted = format!("{:.*}", decimals, value.abs());
    let (int_part, frac_part) = match formatted.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (formatted.as_str(), None),
    };
    let mut out = String::with_capacity(formatted.len() + int_part.len() / 3 + 1);
    if negative {
        out.push('-');
    }
    let bytes = int_part.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        let remaining = bytes.len() - idx;
        if idx > 0 && remaining.is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    if let Some(frac) = frac_part {
        out.push('.');
        out.push_str(frac);
    }
    out
}

// ---------------------------------------------------------------------------
// Price source: Yahoo Finance (v8/finance/chart)
//
// Isolated here so the provider can be swapped without touching the UI or
// config (decision 049).

/// Why a provider response could not be turned into a [`Quote`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    /// The provider answered that the symbol does not exist (or has no data).
    NotFound,
    /// The JSON was malformed or missing the price.
    Unreadable,
}

/// Primary and fallback quote URLs for `symbol`.
pub fn quote_urls(symbol: &str) -> [String; 2] {
    let encoded = encode(symbol);
    [
        format!("https://query1.finance.yahoo.com/v8/finance/chart/{encoded}?range=1d&interval=1d"),
        format!("https://query2.finance.yahoo.com/v8/finance/chart/{encoded}?range=1d&interval=1d"),
    ]
}

/// Browser page opened on Enter or click.
pub fn quote_page_url(symbol: &str) -> String {
    format!("https://finance.yahoo.com/quote/{}", encode(symbol))
}

#[derive(Deserialize)]
struct ChartResponse {
    chart: ChartBody,
}

#[derive(Deserialize)]
struct ChartBody {
    result: Option<Vec<ChartResult>>,
    error: Option<ChartError>,
}

#[derive(Deserialize)]
struct ChartError {
    code: Option<String>,
}

#[derive(Deserialize)]
struct ChartResult {
    meta: ChartMeta,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChartMeta {
    symbol: Option<String>,
    currency: Option<String>,
    short_name: Option<String>,
    long_name: Option<String>,
    regular_market_price: Option<f64>,
    chart_previous_close: Option<f64>,
    previous_close: Option<f64>,
    fullday_change: Option<f64>,
    fullday_change_percent: Option<f64>,
}

/// Parse a Yahoo Finance `v8/finance/chart` response into a [`Quote`].
pub fn parse_quote(
    json: &[u8],
    requested_symbol: &str,
    fetched_ms: i64,
) -> Result<Quote, ParseError> {
    let body: ChartResponse = serde_json::from_slice(json).map_err(|_| ParseError::Unreadable)?;
    if let Some(err) = body.chart.error {
        if err
            .code
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("Not Found"))
        {
            return Err(ParseError::NotFound);
        }
        return Err(ParseError::Unreadable);
    }
    let Some(first) = body.chart.result.and_then(|mut r| {
        if r.is_empty() {
            None
        } else {
            Some(r.swap_remove(0))
        }
    }) else {
        return Err(ParseError::NotFound);
    };
    let meta = first.meta;
    let price = meta
        .regular_market_price
        .filter(|p| p.is_finite() && *p >= 0.0)
        .ok_or(ParseError::Unreadable)?;

    let (change, change_percent) = match (
        meta.fullday_change.filter(|v| v.is_finite()),
        meta.fullday_change_percent.filter(|v| v.is_finite()),
    ) {
        (Some(d), Some(dp)) => (Some(d), Some(dp)),
        _ => {
            let prev = meta
                .previous_close
                .or(meta.chart_previous_close)
                .filter(|p| p.is_finite() && *p > 0.0);
            match prev {
                Some(prev) => {
                    let d = price - prev;
                    (Some(d), Some((d / prev) * 100.0))
                }
                None => (None, None),
            }
        }
    };

    let symbol = meta
        .symbol
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| requested_symbol.to_owned());
    let name = meta
        .short_name
        .or(meta.long_name)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let currency = meta
        .currency
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "USD".to_owned());

    Ok(Quote {
        symbol,
        name,
        currency,
        price,
        change,
        change_percent,
        fetched_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_validates_symbols() {
        assert_eq!(normalize_symbol(" aapl "), "AAPL");
        assert_eq!(normalize_symbol("$msft"), "MSFT");
        assert_eq!(normalize_symbol("brk-b"), "BRK-B");
        assert_eq!(normalize_symbol("^gspc"), "^GSPC");

        assert!(is_valid_symbol("AAPL"));
        assert!(is_valid_symbol("BRK-B"));
        assert!(is_valid_symbol("BRK.B"));
        assert!(is_valid_symbol("7203.T"));
        assert!(is_valid_symbol("^GSPC"));

        assert!(!is_valid_symbol(""));
        assert!(!is_valid_symbol("AAPL MSFT"));
        assert!(!is_valid_symbol("-AAPL"));
        assert!(!is_valid_symbol("AAPL/USD"));
        assert!(!is_valid_symbol("AAAAAAAAAAAAAAAAA")); // 17 chars
    }

    #[test]
    fn parses_yahoo_chart_quote() {
        let sample = br#"{
            "chart": {
                "result": [{
                    "meta": {
                        "currency": "USD",
                        "symbol": "AAPL",
                        "regularMarketPrice": 338.66,
                        "fulldayChange": -4.74,
                        "fulldayChangePercent": -1.38,
                        "chartPreviousClose": 343.4,
                        "shortName": "Apple Inc."
                    }
                }],
                "error": null
            }
        }"#;
        let quote = parse_quote(sample, "AAPL", 1_700_000_000_000).unwrap();
        assert_eq!(quote.symbol, "AAPL");
        assert_eq!(quote.name.as_deref(), Some("Apple Inc."));
        assert_eq!(quote.currency, "USD");
        assert!((quote.price - 338.66).abs() < 1e-9);
        assert!((quote.change.unwrap() - (-4.74)).abs() < 1e-9);
        assert!((quote.change_percent.unwrap() - (-1.38)).abs() < 1e-9);
        assert_eq!(quote.fetched_ms, 1_700_000_000_000);
    }

    #[test]
    fn computes_change_from_previous_close_when_fullday_absent() {
        let sample = br#"{
            "chart": {
                "result": [{
                    "meta": {
                        "currency": "USD",
                        "symbol": "MSFT",
                        "regularMarketPrice": 110.0,
                        "chartPreviousClose": 100.0
                    }
                }]
            }
        }"#;
        let quote = parse_quote(sample, "MSFT", 5000).unwrap();
        assert!((quote.change.unwrap() - 10.0).abs() < 1e-9);
        assert!((quote.change_percent.unwrap() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn detects_unknown_symbol_and_bad_json() {
        let not_found = br#"{
            "chart": {
                "result": null,
                "error": { "code": "Not Found", "description": "No data found" }
            }
        }"#;
        assert_eq!(parse_quote(not_found, "NOPE", 0), Err(ParseError::NotFound));
        assert_eq!(
            parse_quote(b"{not json", "NOPE", 0),
            Err(ParseError::Unreadable)
        );
    }

    #[test]
    fn freshness_and_retry_windows() {
        let t0 = 1_000_000;
        assert!(due(t0, None, None));
        assert!(!due(t0 + 59_999, Some(t0), Some(t0)));
        assert!(due(t0 + 60_000, Some(t0), Some(t0)));
        // Failed attempt blocks retries for 60s even when there is no cached quote.
        assert!(!due(t0 + 30_000, None, Some(t0)));
        assert!(due(t0 + 60_000, None, Some(t0)));
        // Clock set backwards counts as due.
        assert!(due(t0 - 1, Some(t0), Some(t0)));

        assert!(!is_stale(t0 + 59_999, t0));
        assert!(is_stale(t0 + 60_000, t0));
    }

    #[test]
    fn formats_prices_and_changes() {
        assert_eq!(format_price(338.66, "USD"), "$338.66");
        assert_eq!(format_price(1234.5, "USD"), "$1,234.50");
        assert_eq!(format_price(1234567.89, "EUR"), "€1,234,567.89");
        assert_eq!(format_price(1520.4, "JPY"), "¥1,520");
        assert_eq!(format_price(0.4567, "USD"), "$0.4567");
        assert_eq!(format_price(88.1, "CAD"), "88.10 CAD");

        assert_eq!(format_change(4.74, 1.38), "+4.74 (+1.38%)");
        assert_eq!(format_change(-4.74, -1.38), "-4.74 (-1.38%)");
        assert_eq!(format_change(-0.001, -0.001), "0.00 (0.00%)");
        assert_eq!(format_percent(1.38), "+1.38%");
        assert_eq!(format_percent(-1.38), "-1.38%");
        assert_eq!(format_percent(-0.001), "0.00%");
    }

    #[test]
    fn builds_encoded_urls() {
        let urls = quote_urls("^GSPC");
        assert!(urls[0].starts_with("https://query1.finance.yahoo.com/v8/finance/chart/%5EGSPC"));
        assert!(urls[1].starts_with("https://query2.finance.yahoo.com/v8/finance/chart/%5EGSPC"));
        assert_eq!(
            quote_page_url("BRK-B"),
            "https://finance.yahoo.com/quote/BRK-B"
        );
    }
}
