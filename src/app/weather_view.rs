//! Weather (plan §17, decision 046): the card over the empty root list, the
//! forecast, and the city search that turns both on.
//!
//! Backend-neutral like the other views. It raises requests for Open-Meteo
//! and the answers arrive as events. With no city it asks nothing; a city
//! search is sent only by Enter, and a forecast only when the palette is
//! summoned and the last one is stale (`core::weather::due`).

use std::time::Instant;

use egui::{Align2, Color32, FontId, Key, Modifiers, Pos2, Rect, Response, RichText, Sense, Vec2};

use crate::core::config::{PaletteSize, TemperatureUnit, WeatherConfig};
use crate::core::list_cursor::ListCursor;
use crate::core::weather::{
    self, City, Day, Forecast, PROVIDER_CREDIT, PROVIDER_URL, Reading, Sky, Units,
};
use crate::win::persistence::unix_ms_now;
use crate::win::region::Region;
use crate::win::weather::WeatherRequest;

use super::theme::Glyph;
use super::{list, motion, theme, weather_icon};

/// City rows shown at once in a medium palette.
const MEDIUM_ROWS: usize = 6;
const GLYPH_PIN: Glyph = Glyph::new('\u{E707}', "📍");

/// A forecast this old says so on the card, in milliseconds.
const CARD_AGE_MS: i64 = 60 * 60 * 1000;

const CARD_ICON: f32 = 40.0;
/// This and the heights below fill a medium palette without growing it.
const HERO_HEIGHT: f32 = 74.0;
const HERO_ICON: f32 = 52.0;
/// One of the hero's facts ("Humidity" over "54%").
const FACT_WIDTH: f32 = 76.0;
const HOUR_HEIGHT: f32 = 76.0;
const HOUR_ICON: f32 = 24.0;
const DAY_HEIGHT: f32 = 26.0;
const DAY_ICON: f32 = 20.0;

/// The city search (§17).
#[derive(Default)]
struct Search {
    /// The newest search sent; answers to older ones are dropped.
    generation: u64,
    /// The query `cities` answer, or are about to.
    query: Option<String>,
    /// When the search still waiting for its answer was sent.
    since: Option<Instant>,
    cities: Vec<City>,
    error: Option<String>,
    cursor: ListCursor,
    /// Enter was pressed; [`WeatherView::search_ui`] acts on it, once the
    /// field has the letters typed just before.
    enter: bool,
}

impl Search {
    /// Forget the results and any answer still on its way.
    fn clear(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            ..Self::default()
        };
    }
}

pub struct WeatherView {
    /// The accepted config's city; `None` is off.
    city: Option<WeatherConfig>,
    region: Region,
    forecast: Option<Forecast>,
    /// The newest forecast asked for; a city change makes older answers stale.
    generation: u64,
    /// When the forecast still on its way was asked for.
    loading: Option<Instant>,
    /// When a forecast was last asked for (Unix ms), whatever came of it.
    asked_ms: Option<i64>,
    /// Why the last request failed.
    error: Option<String>,

    /// The city search is open: there is no city yet, or it is being changed.
    choosing: bool,
    search: Search,
    rows: usize,
    /// The hour the forecast's top shows; 0 is now.
    hour: usize,
    /// A change to the `[weather]` table is being saved.
    saving: bool,
    save_error: Option<String>,

    requests: Vec<WeatherRequest>,
    /// The forecast to keep on disk, or `None` inside to delete it.
    cache: Option<Option<Vec<u8>>>,
    edit: Option<Option<WeatherConfig>>,
}

impl WeatherView {
    pub fn new(city: Option<&WeatherConfig>) -> Self {
        Self {
            city: city.cloned(),
            region: Region::read(),
            forecast: None,
            generation: 0,
            loading: None,
            asked_ms: None,
            error: None,
            choosing: city.is_none(),
            search: Search::default(),
            rows: MEDIUM_ROWS,
            hour: 0,
            saving: false,
            save_error: None,
            requests: Vec::new(),
            // A city removed from the file by hand leaves its forecast behind.
            cache: city.is_none().then_some(None),
            edit: None,
        }
    }

    /// The forecast kept from the last run, if it is for this city.
    pub fn set_cached(&mut self, forecast: Option<Forecast>) {
        self.forecast = forecast.filter(|f| self.city.as_ref().is_some_and(|city| f.is_for(city)));
    }

    pub fn set_palette_size(&mut self, size: PaletteSize) {
        self.rows = theme::visible_rows(MEDIUM_ROWS, size);
    }

    pub fn is_on(&self) -> bool {
        self.city.is_some()
    }

    /// Whether the view shows its search field rather than the forecast.
    pub fn is_choosing(&self) -> bool {
        self.choosing
    }

    pub fn take_requests(&mut self) -> Vec<WeatherRequest> {
        std::mem::take(&mut self.requests)
    }

    pub fn take_cache(&mut self) -> Option<Option<Vec<u8>>> {
        self.cache.take()
    }

    /// The new `[weather]` table to save, or `None` inside to remove it.
    pub fn take_edit(&mut self) -> Option<Option<WeatherConfig>> {
        self.edit.take()
    }

    // ---- events -------------------------------------------------------------------

    /// The palette is being shown. The only time a forecast is asked for,
    /// besides adding a city and Try Again.
    pub fn on_summon(&mut self) {
        self.region = Region::read();
        if weather::due(
            unix_ms_now(),
            self.forecast.as_ref().map(|f| f.fetched_ms),
            self.asked_ms,
        ) {
            self.ask();
        }
    }

    fn ask(&mut self) {
        let Some(city) = &self.city else {
            return;
        };
        if self.loading.is_some() {
            return;
        }
        self.generation += 1;
        self.loading = Some(Instant::now());
        self.asked_ms = Some(unix_ms_now());
        self.requests.push(WeatherRequest::Forecast {
            generation: self.generation,
            latitude: city.latitude,
            longitude: city.longitude,
        });
    }

    pub fn on_forecast(&mut self, generation: u64, result: Result<Forecast, String>) {
        if generation != self.generation {
            return;
        }
        self.loading = None;
        match result {
            Ok(forecast) => {
                self.cache = serde_json::to_vec(&forecast).ok().map(Some);
                self.forecast = Some(forecast);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub fn on_cities(&mut self, generation: u64, result: Result<Vec<City>, String>) {
        if generation != self.search.generation {
            return;
        }
        self.search.since = None;
        match result {
            Ok(cities) => self.search.cities = cities,
            Err(e) => {
                // Enter sends it again.
                self.search.query = None;
                self.search.error = Some(e);
            }
        }
    }

    /// The host could not start the request's thread.
    pub fn start_failed(&mut self, request: &WeatherRequest, error: &str) {
        let error = format!("Could not start the request: {error}");
        match *request {
            WeatherRequest::Forecast { generation, .. } => self.on_forecast(generation, Err(error)),
            WeatherRequest::Cities { generation, .. } => self.on_cities(generation, Err(error)),
        }
    }

    /// A config was accepted. `visible` is whether the palette is showing;
    /// hidden, a new city waits for the next summon. Returns whether this
    /// completed a save from this view.
    pub fn config_accepted(&mut self, city: Option<&WeatherConfig>, visible: bool) -> bool {
        let place = |c: &WeatherConfig| (c.latitude, c.longitude);
        let moved = self.city.as_ref().map(place) != city.map(place);
        self.city = city.cloned();
        if moved {
            self.forecast = None;
            self.cache = Some(None);
            // An answer still on its way is for the old city.
            self.generation += 1;
            self.loading = None;
            self.asked_ms = None;
            self.error = None;
            self.hour = 0;
            if visible {
                self.ask();
            }
        }
        let saved = std::mem::take(&mut self.saving);
        if saved || moved {
            self.choosing = self.city.is_none();
            self.search.clear();
            self.save_error = None;
        }
        saved
    }

    pub fn save_failed(&mut self, message: String) {
        if std::mem::take(&mut self.saving) {
            self.save_error = Some(message);
        }
    }

    fn save(&mut self, city: Option<WeatherConfig>) {
        if !self.saving {
            self.saving = true;
            self.save_error = None;
            self.edit = Some(city);
        }
    }

    // ---- actions ------------------------------------------------------------------

    pub fn open(&mut self) {
        self.choosing = self.city.is_none();
        self.search.clear();
        self.hour = 0;
        self.save_error = None;
    }

    /// Escape while changing the city goes back to its forecast; true when
    /// it was handled here rather than leaving the view.
    pub fn escape(&mut self) -> bool {
        let back = self.choosing && self.city.is_some();
        if back {
            self.choosing = false;
            self.search.clear();
        }
        back
    }

    /// The footer's label for Enter.
    pub fn primary_action(&self) -> &'static str {
        if !self.choosing {
            "Change City"
        } else if self.search.cities.is_empty() {
            "Search"
        } else {
            "Add City"
        }
    }

    /// Returns true when the search field was just opened, to focus it.
    pub fn handle_keys(&mut self, ui: &mut egui::Ui) -> bool {
        if self.choosing {
            let (down, up, enter) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                )
            });
            self.search.cursor.step(self.search.cities.len(), down, up);
            self.search.enter = enter;
            return false;
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::U)) {
            self.set_units(match self.units() {
                Units::Fahrenheit => Units::Celsius,
                Units::Celsius => Units::Fahrenheit,
            });
        }
        if list::consume_shift_delete(ui) {
            self.save(None);
        }
        // A button reached with Tab keeps its own Enter and arrows.
        if ui.memory(|m| m.focused().is_some()) {
            return false;
        }
        let (left, right, enter) = ui.input_mut(|i| {
            (
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowRight),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        if self.forecast.is_some() {
            // Clamped to the hours there are when they are drawn.
            self.hour = (self.hour + right).saturating_sub(left);
        }
        enter && self.change_city()
    }

    /// Open the city search. Not while a save is on its way: it would close
    /// the search again when it lands.
    fn change_city(&mut self) -> bool {
        if self.saving {
            return false;
        }
        self.choosing = true;
        self.search.clear();
        self.save_error = None;
        true
    }

    /// Drop the results once the text is no longer what they are for.
    fn match_query(&mut self, query: &str) {
        let stale = |sent: &String| sent != query.trim();
        if self.search.query.as_ref().is_some_and(stale) {
            self.search.clear();
        }
    }

    fn send_search(&mut self, query: &str) {
        let query = query.trim();
        if query.is_empty() || self.search.query.is_some() {
            return;
        }
        self.search.clear();
        self.search.query = Some(query.to_owned());
        self.search.since = Some(Instant::now());
        self.requests.push(WeatherRequest::Cities {
            generation: self.search.generation,
            query: query.to_owned(),
        });
    }

    fn add(&mut self, city: City) {
        let unit = self.city.as_ref().map(|c| c.unit).unwrap_or_default();
        self.save(Some(WeatherConfig {
            city: city.name,
            region: city.region,
            latitude: city.latitude,
            longitude: city.longitude,
            unit,
        }));
    }

    fn units(&self) -> Units {
        match self.city.as_ref().map(|c| c.unit).unwrap_or_default() {
            TemperatureUnit::Fahrenheit => Units::Fahrenheit,
            TemperatureUnit::Celsius => Units::Celsius,
            TemperatureUnit::System if self.region.us_units => Units::Fahrenheit,
            TemperatureUnit::System => Units::Celsius,
        }
    }

    fn set_units(&mut self, units: Units) {
        if units == self.units() {
            return;
        }
        let Some(mut city) = self.city.clone() else {
            return;
        };
        city.unit = match units {
            Units::Fahrenheit => TemperatureUnit::Fahrenheit,
            Units::Celsius => TemperatureUnit::Celsius,
        };
        self.save(Some(city));
    }

    // ---- the root card ------------------------------------------------------------

    /// The card over the empty root list. Returns whether it was clicked.
    pub fn card(&self, ui: &mut egui::Ui, selected: bool) -> bool {
        self.card_in(ui, ui.available_width(), selected)
    }

    /// The weather card drawn in `width` points (full-width alone, or narrower
    /// when sharing the root card row with stock tickers).
    pub fn card_in(&self, ui: &mut egui::Ui, width: f32, selected: bool) -> bool {
        let Some(city) = &self.city else {
            return false;
        };
        let (rect, response) = list::card_sized(ui, width, list::ROOT_CARD_HEIGHT, selected);
        let pad_x = if width < 320.0 {
            10.0
        } else {
            f32::from(theme::GUTTER)
        };
        let inner = rect.shrink2(Vec2::new(pad_x, 0.0));
        let strong = ui.visuals().text_color();
        // The card's fill takes the gray text below 4.5:1; this gives it back.
        let weak = ui.visuals().weak_text_color().lerp_to_gamma(strong, 0.2);
        let (body, small) = (font(ui, egui::TextStyle::Body), small(ui));
        let Some(forecast) = &self.forecast else {
            let text = match &self.error {
                Some(error) if self.loading.is_none() => error.clone(),
                _ => "Getting the forecast…".to_owned(),
            };
            let lines = [(city.city.clone(), body, strong), (text, small, weak)];
            two_lines(ui, inner, inner.left(), inner.right(), lines);
            return response.clicked();
        };

        let now = unix_ms_now();
        let units = self.units();
        let hours = forecast.from_now(now);
        let reading = hours[0];
        let (sky, words) = weather::condition(reading.code);
        let compact = width < 420.0;
        let narrow = width < 320.0;
        let icon_edge = if narrow {
            28.0
        } else if compact {
            34.0
        } else {
            CARD_ICON
        };
        let icon = Rect::from_center_size(
            Pos2::new(inner.left() + icon_edge / 2.0, inner.center().y),
            Vec2::splat(icon_edge),
        );
        weather_icon::paint(ui.painter(), icon, sky, reading.daylight, strong);
        let temp_scale = if narrow {
            1.3
        } else if compact {
            1.45
        } else {
            1.6
        };
        let temperature = ui.painter().text(
            Pos2::new(
                icon.right() + if narrow { 8.0 } else { 12.0 },
                inner.center().y,
            ),
            Align2::LEFT_CENTER,
            units.temperature(reading.temperature),
            big(ui, temp_scale),
            strong,
        );

        let place = if now - forecast.fetched_ms < CARD_AGE_MS {
            city.city.clone()
        } else {
            format!("{}, {}", city.city, weather::age(now, forecast.fetched_ms))
        };
        let left = temperature.right() + if narrow { 10.0 } else { 14.0 };
        if narrow {
            // Narrow (sharing with 2 tickers): city & condition stacked beside
            // temp, with the required credit link tucked cleanly underneath.
            let lines = [(place, body, strong), (words.to_owned(), small, weak)];
            two_lines(ui, inner, left, inner.right(), lines);
            let _ = credit_link(ui, inner.right(), inner.bottom() - 8.0, weak);
            return response.clicked();
        }

        // The right side first; the words take what it leaves.
        let credit = credit_link(ui, inner.right(), inner.center().y + 11.0, weak);
        let mut right = credit.rect.left();
        if !compact && let Some(today) = forecast.days_from(now).next() {
            let high_low = format!(
                "High {}   Low {}",
                units.temperature(today.high),
                units.temperature(today.low)
            );
            let at = Pos2::new(inner.right(), inner.center().y - 9.0);
            let drawn =
                ui.painter()
                    .text(at, Align2::RIGHT_CENTER, high_low, small.clone(), strong);
            right = right.min(drawn.left());
        }
        let lines = [(words.to_owned(), body, strong), (place, small, weak)];
        two_lines(ui, inner, left, right - 12.0, lines);
        response.clicked()
    }

    // ---- the view -----------------------------------------------------------------

    /// Returns true when the search field was just opened, to focus it.
    pub fn ui(&mut self, ui: &mut egui::Ui, query: &str) -> bool {
        if self.choosing {
            self.search_ui(ui, query);
            return false;
        }
        let mut try_again = false;
        if let Some(forecast) = &self.forecast {
            let now = unix_ms_now();
            let hours = forecast.from_now(now);
            self.hour = self.hour.min(hours.len() - 1);
            theme::inset(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                self.hero_ui(ui, forecast, hours[self.hour], now);
            });
            ui.add_space(theme::SECTION_GAP);
            let clicked = self.hours_ui(ui, forecast, &hours);
            ui.add_space(theme::SECTION_GAP);
            theme::inset(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for day in forecast.days_from(now) {
                    day_ui(ui, day, forecast.day_name(day, now), self.units());
                }
            });
            if let Some(hour) = clicked {
                self.hour = hour;
            }
        } else {
            theme::inset(ui, |ui| {
                if let Some(since) = self.loading {
                    if theme::busy_due(ui, since) {
                        theme::busy(ui, "Getting the forecast…");
                    }
                } else if let Some(error) = &self.error {
                    ui.label(RichText::new(error).color(theme::WARNING));
                    try_again = ui.button("Try Again").clicked();
                }
            });
        }
        if try_again {
            self.ask();
        }
        ui.add_space(theme::SECTION_GAP);
        theme::inset(ui, |ui| self.actions_ui(ui))
    }

    /// Now, or the chosen hour, in large type, with the city and the facts.
    fn hero_ui(&self, ui: &mut egui::Ui, forecast: &Forecast, reading: &Reading, now: i64) {
        let Some(city) = &self.city else {
            return;
        };
        let size = Vec2::new(ui.available_width(), HERO_HEIGHT);
        let rect = ui.allocate_exact_size(size, Sense::hover()).0;
        let strong = ui.visuals().text_color();
        let weak = ui.visuals().weak_text_color();
        let (body, small) = (font(ui, egui::TextStyle::Body), small(ui));
        let units = self.units();
        let (sky, words) = weather::condition(reading.code);

        let icon = Rect::from_center_size(
            Pos2::new(rect.left() + HERO_ICON / 2.0, rect.center().y),
            Vec2::splat(HERO_ICON),
        );
        weather_icon::paint(ui.painter(), icon, sky, reading.daylight, strong);
        let temperature = ui.painter().text(
            Pos2::new(icon.right() + 14.0, rect.center().y),
            Align2::LEFT_CENTER,
            units.temperature(reading.temperature),
            big(ui, 2.4),
            strong,
        );

        let facts = [
            ("Feels like", units.temperature(reading.feels_like)),
            ("Humidity", format!("{}%", reading.humidity.round() as i64)),
            ("Wind", units.wind(reading.wind)),
        ];
        let facts_left = rect.right() - facts.len() as f32 * FACT_WIDTH;
        for (i, (name, value)) in facts.into_iter().enumerate() {
            let right = facts_left + (i + 1) as f32 * FACT_WIDTH;
            for (dy, text, font, color) in [
                (-9.0, value.as_str(), body.clone(), strong),
                (11.0, name, small.clone(), weak),
            ] {
                let at = Pos2::new(right, rect.center().y + dy);
                ui.painter()
                    .text(at, Align2::RIGHT_CENTER, text, font, color);
            }
        }

        let updating = self.loading.is_some_and(|since| theme::busy_due(ui, since));
        let age = weather::age(now, forecast.fetched_ms);
        let (status, color) = match &self.error {
            _ if updating => ("Updating…".to_owned(), weak),
            Some(error) => (format!("{error} Last updated {age}."), theme::WARNING),
            None => (format!("Updated {age}"), weak),
        };
        let left = temperature.right() + 16.0;
        let width = facts_left - left;
        let place = if city.region.is_empty() {
            city.city.clone()
        } else {
            format!("{}, {}", city.city, city.region)
        };
        for (dy, text, font, color) in [
            (-19.0, words, body, strong),
            (1.0, place.as_str(), small.clone(), weak),
            (19.0, status.as_str(), small, color),
        ] {
            let galley = theme::one_line(ui, text, font, color, width);
            let cut = galley.elided;
            let at = Pos2::new(left, rect.center().y + dy - galley.size().y / 2.0);
            let line = Rect::from_min_size(at, galley.size());
            ui.painter().galley(at, galley, color);
            if cut {
                ui.interact(line, ui.scope_id().with(text), Sense::hover())
                    .on_hover_text(text);
            }
        }
    }

    /// Now and the hours after it; Left, Right or a click picks one for the
    /// top of the view. Returns the one clicked.
    fn hours_ui(
        &self,
        ui: &mut egui::Ui,
        forecast: &Forecast,
        hours: &[&Reading],
    ) -> Option<usize> {
        let size = Vec2::new(ui.available_width(), HOUR_HEIGHT);
        let strip = ui.allocate_exact_size(size, Sense::hover()).0;
        let width = strip.width() / (1 + weather::HOURS_SHOWN) as f32;
        let strong = ui.visuals().text_color();
        let weak = ui.visuals().weak_text_color();
        let mut clicked = None;
        for (i, reading) in hours.iter().enumerate() {
            let cell = Rect::from_min_size(
                strip.min + Vec2::new(i as f32 * width, 0.0),
                Vec2::new(width, strip.height()),
            );
            let selected = i == self.hour;
            // No Tab stop: Left and Right move between the hours.
            let response = ui.interact(cell, ui.scope_id().with(("hour", i)), Sense::CLICK);
            let hover = motion::hover(ui, response.id, response.hovered() && !selected);
            if selected {
                let at = motion::glide(ui, ui.scope_id().with("hour"), cell);
                ui.painter().rect_filled(at, 8, theme::selected_fill(ui));
            } else {
                let fill = theme::hover_fill(ui).gamma_multiply(hover);
                ui.painter().rect_filled(cell, 8, fill);
            }
            if response.clicked() {
                clicked = Some(i);
            }
            let label = if i == 0 {
                "Now".to_owned()
            } else {
                forecast.hour_label(reading.time, self.region.twelve_hour)
            };
            let center = cell.center();
            let (sky, _) = weather::condition(reading.code);
            let icon = Rect::from_center_size(center, Vec2::splat(HOUR_ICON));
            weather_icon::paint(ui.painter(), icon, sky, reading.daylight, strong);
            let temperature = self.units().temperature(reading.temperature);
            for (dy, text, font, color) in [
                (
                    -25.0,
                    label,
                    small(ui),
                    if selected { strong } else { weak },
                ),
                (25.0, temperature, font(ui, egui::TextStyle::Body), strong),
            ] {
                let at = center + Vec2::new(0.0, dy);
                ui.painter()
                    .text(at, Align2::CENTER_CENTER, text, font, color);
            }
        }
        clicked
    }

    /// The unit, the city's buttons and the credit. Returns true when the
    /// search field was just opened.
    fn actions_ui(&mut self, ui: &mut egui::Ui) -> bool {
        if let Some(error) = &self.save_error {
            ui.label(RichText::new(error).color(theme::ERROR).small());
        }
        ui.horizontal(|ui| {
            // The chosen unit is gray like a selected row, not the accent.
            ui.visuals_mut().selection.bg_fill = theme::selected_fill(ui);
            for (units, label) in [(Units::Fahrenheit, "°F"), (Units::Celsius, "°C")] {
                let button = ui
                    .selectable_label(self.units() == units, label)
                    .on_hover_text("Ctrl+U");
                if button.clicked() {
                    self.set_units(units);
                }
            }
            let change =
                ui.button("Change City").on_hover_text("Enter").clicked() && self.change_city();
            let remove = ui
                .button("Remove City")
                .on_hover_text("Turns weather off (Shift+Delete)");
            if remove.clicked() {
                self.save(None);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let at = ui.available_rect_before_wrap();
                let weak = ui.visuals().weak_text_color();
                credit_link(ui, at.right(), at.center().y, weak);
            });
            change
        })
        .inner
    }

    fn search_ui(&mut self, ui: &mut egui::Ui, query: &str) {
        let enter = std::mem::take(&mut self.search.enter);
        self.match_query(query);
        if enter {
            match self.search.cities.get(self.search.cursor.selected).cloned() {
                Some(city) => self.add(city),
                None => self.send_search(query),
            }
        }
        let searching = self.search.since;
        let status = searching.filter(|&since| theme::busy_due(ui, since));
        theme::section_header(ui, "Cities", status.map(|_| "Searching…"));
        let mut chosen = None;
        if !self.search.cities.is_empty() {
            let cities = &self.search.cities;
            let visible = list::scroll(ui, &mut self.search.cursor, cities.len(), self.rows);
            for row in visible.clone() {
                let city = &cities[row];
                let leading = |ui: &mut egui::Ui| {
                    theme::glyph(ui, GLYPH_PIN, theme::ICON_SLOT);
                };
                let trailing = |ui: &mut egui::Ui| {
                    ui.label(RichText::new(&city.region).weak().small());
                };
                let selected = self.search.cursor.selected;
                let state = list::RowState::of(row, selected, &visible, cities.len());
                if list::row(ui, state, &city.name, leading, trailing).clicked() {
                    chosen = Some(city.clone());
                }
            }
        } else if searching.is_none() {
            theme::inset(ui, |ui| {
                if let Some(error) = &self.search.error {
                    ui.label(RichText::new(error).color(theme::WARNING));
                    ui.label(RichText::new("Press Enter to try again.").weak().small());
                } else if self.search.query.is_some() {
                    ui.label(RichText::new("No matches.").weak());
                    let hint = "Try the city's name on its own, or its postal code.";
                    ui.label(RichText::new(hint).weak().small());
                } else {
                    ui.label(RichText::new("Type a city or postal code, then press Enter.").weak());
                    let hint = if self.city.is_some() {
                        "Enter sends what you typed to Open-Meteo.com."
                    } else {
                        "Enter sends what you typed to Open-Meteo.com. Until you add a city, \
                         weather is off and smolcast asks for nothing."
                    };
                    ui.label(RichText::new(hint).weak().small());
                }
            });
        }
        if let Some(city) = chosen {
            self.add(city);
        }
        if let Some(error) = &self.save_error {
            theme::inset(ui, |ui| {
                ui.label(RichText::new(error).color(theme::ERROR).small());
            });
        }
        ui.add_space(theme::SECTION_GAP);
        theme::inset(ui, |ui| {
            let height = ui.spacing().interact_size.y;
            let size = Vec2::new(ui.available_width(), height);
            let rect = ui.allocate_exact_size(size, Sense::hover()).0;
            let weak = ui.visuals().weak_text_color();
            credit_link(ui, rect.right(), rect.center().y, weak);
        });
    }
}

/// One day: its name, the sky, the chance of rain, and the low and high.
fn day_ui(ui: &mut egui::Ui, day: &Day, name: &str, units: Units) {
    let size = Vec2::new(ui.available_width(), DAY_HEIGHT);
    let rect = ui.allocate_exact_size(size, Sense::hover()).0;
    let strong = ui.visuals().text_color();
    let weak = ui.visuals().weak_text_color();
    let (body, small) = (font(ui, egui::TextStyle::Body), small(ui));
    let painter = ui.painter();
    let y = rect.center().y;
    let (sky, words) = weather::condition(day.code);

    // The icon sits under the hero's temperature, past the longest weekday.
    let icon = Rect::from_center_size(Pos2::new(rect.left() + 110.0, y), Vec2::splat(DAY_ICON));
    weather_icon::paint(painter, icon, sky, true, strong);
    let left = |x: f32, text: &str, font: &FontId, color| {
        let at = Pos2::new(x, y);
        painter.text(at, Align2::LEFT_CENTER, text, font.clone(), color);
    };
    let right = |x: f32, text: &str, font: &FontId, color| {
        let at = Pos2::new(rect.right() - x, y);
        painter.text(at, Align2::RIGHT_CENTER, text, font.clone(), color);
    };
    left(rect.left(), name, &body, strong);
    left(icon.right() + 12.0, words, &small, weak);
    if let Some(chance) = day.rain_chance.filter(|&chance| chance >= 5.0) {
        let what = if sky == Sky::Snow { "snow" } else { "rain" };
        let chance = format!("{}% {what}", chance.round() as i64);
        right(108.0, &chance, &small, weak);
    }
    right(48.0, &units.temperature(day.low), &body, weak);
    right(0.0, &units.temperature(day.high), &body, strong);
}

/// The credit Open-Meteo's licence asks for beside its data, linked to its
/// site, with its right end and middle at the given point.
fn credit_link(ui: &mut egui::Ui, right: f32, y: f32, weak: Color32) -> Response {
    let galley = theme::one_line(ui, PROVIDER_CREDIT, small(ui), weak, f32::INFINITY);
    let min = Pos2::new(right - galley.size().x, y - galley.size().y / 2.0);
    let rect = Rect::from_min_size(min, galley.size());
    let response = ui
        .interact(
            rect.expand2(Vec2::new(4.0, 3.0)),
            ui.scope_id().with("weather-credit"),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Forecasts and city search, licensed under CC BY 4.0");
    let color = if response.hovered() || response.has_focus() {
        ui.visuals().text_color()
    } else {
        weak
    };
    ui.painter()
        .galley_with_override_text_color(min, galley, color);
    let line = egui::Stroke::new(1.0, color.gamma_multiply(0.5));
    ui.painter()
        .line_segment([rect.left_bottom(), rect.right_bottom()], line);
    if response.clicked() {
        crate::win::shell::open_uri(PROVIDER_URL);
    }
    response
}

/// Two lines centered in `rect`'s height, each cut with "…" to fit between
/// `left` and `right`.
fn two_lines(
    ui: &egui::Ui,
    rect: Rect,
    left: f32,
    right: f32,
    lines: [(String, FontId, Color32); 2],
) {
    for (dy, (text, font, color)) in [-9.0, 11.0].into_iter().zip(lines) {
        let galley = theme::one_line(ui, &text, font, color, right - left);
        let at = Pos2::new(left, rect.center().y + dy - galley.size().y / 2.0);
        ui.painter().galley(at, galley, color);
    }
}

fn font(ui: &egui::Ui, style: egui::TextStyle) -> FontId {
    style.resolve(ui.style())
}

fn small(ui: &egui::Ui) -> FontId {
    font(ui, egui::TextStyle::Small)
}

/// The search text's size, `scale` times larger, for a temperature.
fn big(ui: &egui::Ui, scale: f32) -> FontId {
    let heading = font(ui, egui::TextStyle::Heading).size;
    FontId::proportional((heading * scale).round())
}
