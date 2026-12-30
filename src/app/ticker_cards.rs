//! Stock ticker cards (plan §18, decision 049): state, refresh scheduling, and
//! card painting for the empty root list's shared card area.
//!
//! Backend-neutral like the other views. It raises requests for Yahoo Finance
//! and consumes `TickerReady` events. With no tickers it asks nothing; quotes
//! refresh on summon when at least 60 seconds old (`core::tickers::due`), and
//! never while the palette is hidden.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use egui::{Align2, Color32, FontId, Pos2, Rect, TextStyle, Vec2};

use crate::core::tickers::{self, Quote, QuoteCache};
use crate::win::persistence::unix_ms_now;
use crate::win::tickers::{TickerError, TickerRequest};

use super::{list, theme};

/// How Settings describes a symbol's lookup state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SymbolLookup<'a> {
    Unknown,
    Loading,
    Known(Option<&'a str>),
    Error(&'a str),
    Idle,
}

pub struct TickerCards {
    /// Accepted config symbols, normalized uppercase.
    symbols: Vec<String>,
    /// Latest quote per uppercase symbol.
    quotes: BTreeMap<String, Quote>,
    /// Symbols the provider reported as unknown (404 / Not Found).
    unknown: BTreeSet<String>,
    /// Last transient error per symbol.
    errors: BTreeMap<String, String>,
    /// In-flight requests by symbol.
    loading: BTreeMap<String, Instant>,
    /// When a quote was last asked for (Unix ms), per symbol.
    asked_ms: BTreeMap<String, i64>,
    /// Bumped when all tickers are cleared, so late answers are dropped.
    generation: u64,
    requests: Vec<TickerRequest>,
    /// Serialized `QuoteCache` to persist, or `Some(None)` to delete the file.
    cache: Option<Option<Vec<u8>>>,
}

impl TickerCards {
    pub fn new(symbols: &[String]) -> Self {
        let symbols = normalize_list(symbols);
        let empty = symbols.is_empty();
        Self {
            symbols,
            quotes: BTreeMap::new(),
            unknown: BTreeSet::new(),
            errors: BTreeMap::new(),
            loading: BTreeMap::new(),
            asked_ms: BTreeMap::new(),
            generation: 0,
            requests: Vec::new(),
            // Tickers removed from the file by hand leave their cache behind.
            cache: empty.then_some(None),
        }
    }

    /// Load cached quotes from the last run, keeping only configured symbols.
    pub fn set_cached(&mut self, cached: Option<QuoteCache>) {
        let Some(cached) = cached else {
            return;
        };
        let mut retained = BTreeMap::new();
        for sym in &self.symbols {
            if let Some(quote) = cached.quotes.get(sym) {
                retained.insert(sym.clone(), quote.clone());
            }
        }
        self.quotes = retained;
    }

    /// Symbols currently shown in the root card area, capped by `max_cards`.
    pub fn visible_symbols(&self, max_cards: usize) -> &[String] {
        let n = self.symbols.len().min(max_cards);
        &self.symbols[..n]
    }

    /// Lookup state for Settings to report unknown symbols (and names once known).
    pub fn lookup_status(&self, symbol: &str) -> SymbolLookup<'_> {
        let sym = tickers::normalize_symbol(symbol);
        if self.unknown.contains(&sym) {
            return SymbolLookup::Unknown;
        }
        if self.loading.contains_key(&sym) {
            return SymbolLookup::Loading;
        }
        if let Some(quote) = self.quotes.get(&sym) {
            return SymbolLookup::Known(quote.name.as_deref());
        }
        if let Some(err) = self.errors.get(&sym) {
            return SymbolLookup::Error(err.as_str());
        }
        SymbolLookup::Idle
    }

    pub fn take_requests(&mut self) -> Vec<TickerRequest> {
        std::mem::take(&mut self.requests)
    }

    pub fn take_cache(&mut self) -> Option<Option<Vec<u8>>> {
        self.cache.take()
    }

    // ---- events -----------------------------------------------------------

    /// The palette is being shown. Ask for any visible ticker whose quote is
    /// over 60 seconds old.
    pub fn on_summon(&mut self, max_cards: usize) {
        let now = unix_ms_now();
        let symbols: Vec<String> = self.visible_symbols(max_cards).to_vec();
        for sym in symbols {
            if self.unknown.contains(&sym) || self.loading.contains_key(&sym) {
                continue;
            }
            let fetched = self.quotes.get(&sym).map(|q| q.fetched_ms);
            let asked = self.asked_ms.get(&sym).copied();
            if tickers::due(now, fetched, asked) {
                self.ask(&sym, now);
            }
        }
    }

    /// Ask Yahoo Finance about one symbol right away (used when the user adds
    /// a symbol in Settings so an unknown symbol is flagged immediately).
    pub fn check_symbol(&mut self, raw: &str) {
        let sym = tickers::normalize_symbol(raw);
        if !tickers::is_valid_symbol(&sym) || self.loading.contains_key(&sym) {
            return;
        }
        // Clear any prior unknown/error state so a retry actually runs.
        self.unknown.remove(&sym);
        self.errors.remove(&sym);
        self.ask(&sym, unix_ms_now());
    }

    fn ask(&mut self, symbol: &str, now_ms: i64) {
        self.loading.insert(symbol.to_owned(), Instant::now());
        self.asked_ms.insert(symbol.to_owned(), now_ms);
        self.requests.push(TickerRequest {
            generation: self.generation,
            symbol: symbol.to_owned(),
        });
    }

    pub fn on_quote(
        &mut self,
        generation: u64,
        symbol: String,
        result: Result<Quote, TickerError>,
    ) {
        if generation != self.generation {
            return;
        }
        self.loading.remove(&symbol);
        match result {
            Ok(quote) => {
                self.unknown.remove(&symbol);
                self.errors.remove(&symbol);
                self.quotes.insert(symbol.clone(), quote);
                if self.symbols.contains(&symbol) {
                    self.queue_cache_save();
                }
            }
            Err(TickerError::UnknownSymbol) => {
                self.unknown.insert(symbol.clone());
                self.errors.remove(&symbol);
                if self.quotes.remove(&symbol).is_some() && !self.symbols.is_empty() {
                    self.queue_cache_save();
                }
            }
            Err(TickerError::Failed(message)) => {
                // Keep any previous quote so the card still shows the last
                // known price with its age while offline or rate-limited.
                self.errors.insert(symbol, message);
            }
        }
    }

    pub fn start_failed(&mut self, request: &TickerRequest, error: &str) {
        if request.generation != self.generation {
            return;
        }
        self.loading.remove(&request.symbol);
        self.errors.insert(request.symbol.clone(), error.to_owned());
    }

    /// Config was accepted (from Settings or a file reload).
    pub fn config_accepted(&mut self, symbols: &[String], visible: bool, max_cards: usize) {
        let next = normalize_list(symbols);
        let changed = next != self.symbols;
        self.symbols = next;

        if self.symbols.is_empty() {
            if changed || !self.quotes.is_empty() || !self.loading.is_empty() {
                self.generation += 1;
                self.quotes.clear();
                self.unknown.clear();
                self.errors.clear();
                self.loading.clear();
                self.asked_ms.clear();
                self.cache = Some(None);
            }
            return;
        }

        // Drop cached quotes for symbols that were removed.
        let before = self.quotes.len();
        self.quotes.retain(|k, _| self.symbols.contains(k));
        self.unknown.retain(|k| self.symbols.contains(k));
        self.errors.retain(|k, _| self.symbols.contains(k));
        self.asked_ms.retain(|k, _| self.symbols.contains(k));
        // Persist if symbols changed (including a quote pre-fetched by
        // `check_symbol` before Save) or if removed symbols dropped cached entries.
        if changed || self.quotes.len() != before {
            self.queue_cache_save();
        }

        if visible {
            let now = unix_ms_now();
            let to_fetch: Vec<String> = self
                .visible_symbols(max_cards)
                .iter()
                .filter(|sym| {
                    !self.quotes.contains_key(*sym)
                        && !self.unknown.contains(*sym)
                        && !self.loading.contains_key(*sym)
                })
                .cloned()
                .collect();
            for sym in to_fetch {
                self.ask(&sym, now);
            }
        }
    }

    fn queue_cache_save(&mut self) {
        let mut kept = BTreeMap::new();
        for sym in &self.symbols {
            if let Some(q) = self.quotes.get(sym) {
                kept.insert(sym.clone(), q.clone());
            }
        }
        if kept.is_empty() {
            self.cache = Some(None);
        } else {
            let doc = QuoteCache { quotes: kept };
            self.cache = serde_json::to_vec(&doc).ok().map(Some);
        }
    }

    // ---- card painting ----------------------------------------------------

    /// Paint one ticker card in `width` points. Returns whether it was clicked.
    pub fn card(&self, ui: &mut egui::Ui, symbol: &str, width: f32, selected: bool) -> bool {
        let (rect, response) = list::card_sized(ui, width, list::ROOT_CARD_HEIGHT, selected);
        let pad_x = if width < 210.0 {
            10.0
        } else {
            f32::from(theme::GUTTER)
        };
        let inner = rect.shrink2(Vec2::new(pad_x, 0.0));
        let strong = ui.visuals().text_color();
        // Match WeatherView::card: lift weak text 20% toward strong for 4.5:1 on card fill.
        let weak = ui.visuals().weak_text_color().lerp_to_gamma(strong, 0.2);
        let body = font(ui, TextStyle::Body);
        let small = font(ui, TextStyle::Small);
        let now = unix_ms_now();

        let Some(quote) = self.quotes.get(symbol) else {
            let (status, color) = if self.unknown.contains(symbol) {
                ("Unknown symbol", theme::WARNING)
            } else if let Some(err) = self.errors.get(symbol)
                && !self.loading.contains_key(symbol)
            {
                (err.as_str(), weak)
            } else {
                ("Getting price…", weak)
            };
            paint_two_lines(ui, inner, (symbol, body, strong), (status, small, color));
            return response.clicked();
        };

        let price = tickers::format_price(quote.price, &quote.currency);
        let stale = tickers::is_stale(now, quote.fetched_ms);
        let age_text = stale.then(|| tickers::age(now, quote.fetched_ms));

        if width >= 320.0 {
            // Wide (solo) card: symbol + name on left, price + change/age on right.
            let price_font = scaled_font(ui, TextStyle::Heading, 1.35);
            let drawn_price = ui.painter().text(
                Pos2::new(inner.right(), inner.center().y - 10.0),
                Align2::RIGHT_CENTER,
                &price,
                price_font,
                strong,
            );
            let mut right_edge = drawn_price.left();
            let detail = match (quote.change, quote.change_percent, &age_text) {
                (Some(d), Some(dp), Some(age)) => {
                    format!("{}  ·  {age}", tickers::format_change(d, dp))
                }
                (Some(d), Some(dp), None) => tickers::format_change(d, dp),
                (_, _, Some(age)) => age.clone(),
                _ => String::new(),
            };
            if !detail.is_empty() {
                let drawn_detail = ui.painter().text(
                    Pos2::new(inner.right(), inner.center().y + 13.0),
                    Align2::RIGHT_CENTER,
                    detail,
                    small.clone(),
                    strong,
                );
                right_edge = right_edge.min(drawn_detail.left());
            }
            let max_left = (right_edge - inner.left() - 12.0).max(40.0);
            let sym_font = scaled_font(ui, TextStyle::Body, 1.1);
            paint_truncated(
                ui,
                Pos2::new(inner.left(), inner.center().y - 10.0),
                &quote.symbol,
                sym_font,
                strong,
                max_left,
            );
            let sub = quote.name.as_deref().unwrap_or("Yahoo Finance");
            paint_truncated(
                ui,
                Pos2::new(inner.left(), inner.center().y + 13.0),
                sub,
                small,
                weak,
                max_left,
            );
        } else if width >= 205.0 {
            // Medium (2-card) layout: top row = symbol + age; bottom row = price + change.
            let mut top_right = inner.right();
            if let Some(age) = &age_text {
                let drawn = ui.painter().text(
                    Pos2::new(inner.right(), inner.center().y - 12.0),
                    Align2::RIGHT_CENTER,
                    age,
                    small.clone(),
                    weak,
                );
                top_right = drawn.left() - 6.0;
            }
            paint_truncated(
                ui,
                Pos2::new(inner.left(), inner.center().y - 12.0),
                &quote.symbol,
                body.clone(),
                strong,
                (top_right - inner.left()).max(32.0),
            );

            let change_text = match (quote.change, quote.change_percent) {
                (Some(d), Some(dp)) if width >= 245.0 => Some(tickers::format_change(d, dp)),
                (_, Some(dp)) => Some(tickers::format_percent(dp)),
                _ => None,
            };
            let mut bot_right = inner.right();
            if let Some(change) = change_text {
                let drawn = ui.painter().text(
                    Pos2::new(inner.right(), inner.center().y + 12.0),
                    Align2::RIGHT_CENTER,
                    change,
                    small,
                    strong,
                );
                bot_right = drawn.left() - 6.0;
            }
            let price_font = scaled_font(ui, TextStyle::Body, 1.2);
            paint_truncated(
                ui,
                Pos2::new(inner.left(), inner.center().y + 12.0),
                &price,
                price_font,
                strong,
                (bot_right - inner.left()).max(40.0),
            );
        } else {
            // Compact (3-card) layout: 3 tight lines or 2 lines + right-aligned age.
            let mut top_right = inner.right();
            if let Some(age) = &age_text {
                let drawn = ui.painter().text(
                    Pos2::new(inner.right(), inner.center().y - 20.0),
                    Align2::RIGHT_CENTER,
                    age,
                    small.clone(),
                    weak,
                );
                top_right = drawn.left() - 4.0;
            }
            paint_truncated(
                ui,
                Pos2::new(inner.left(), inner.center().y - 20.0),
                &quote.symbol,
                body,
                strong,
                (top_right - inner.left()).max(28.0),
            );
            let price_font = scaled_font(ui, TextStyle::Body, 1.15);
            paint_truncated(
                ui,
                Pos2::new(inner.left(), inner.center().y + 1.0),
                &price,
                price_font,
                strong,
                inner.width(),
            );
            if let Some(dp) = quote.change_percent {
                paint_truncated(
                    ui,
                    Pos2::new(inner.left(), inner.center().y + 21.0),
                    &tickers::format_percent(dp),
                    small,
                    strong,
                    inner.width(),
                );
            }
        }

        response.clicked()
    }
}

fn normalize_list(symbols: &[String]) -> Vec<String> {
    symbols
        .iter()
        .map(|s| tickers::normalize_symbol(s))
        .filter(|s| tickers::is_valid_symbol(s))
        .collect()
}

fn font(ui: &egui::Ui, style: TextStyle) -> FontId {
    ui.style()
        .text_styles
        .get(&style)
        .cloned()
        .unwrap_or_else(|| FontId::proportional(13.0))
}

fn scaled_font(ui: &egui::Ui, style: TextStyle, factor: f32) -> FontId {
    let mut f = font(ui, style);
    f.size *= factor;
    f
}

fn paint_two_lines(
    ui: &egui::Ui,
    inner: Rect,
    top: (&str, FontId, Color32),
    bottom: (&str, FontId, Color32),
) {
    paint_truncated(
        ui,
        Pos2::new(inner.left(), inner.center().y - 10.0),
        top.0,
        top.1,
        top.2,
        inner.width(),
    );
    paint_truncated(
        ui,
        Pos2::new(inner.left(), inner.center().y + 12.0),
        bottom.0,
        bottom.1,
        bottom.2,
        inner.width(),
    );
}

fn paint_truncated(
    ui: &egui::Ui,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) {
    let galley = theme::one_line(ui, text, font, color, max_width);
    let draw_pos = Pos2::new(pos.x, pos.y - galley.size().y / 2.0);
    ui.painter().galley(draw_pos, galley, color);
}
