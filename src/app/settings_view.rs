//! Settings form (plan §12.7): a structured editor for `[settings]` in
//! `config.toml`. The file stays the source of truth: Save asks the host to
//! write only the changed keys (`core::config_edit`) and then runs the normal
//! reload, so a saved form and a hand-edited file take the same path. Scripts
//! are edited in the file itself.

use std::path::Path;

use egui::{Key, Modifiers, RichText};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;

use crate::core::app_index::InstalledAppOption;
use crate::core::config::{
    Appearance, ClipboardSource, ColorTheme, MAX_CLIPBOARD_AGE_DAYS, MAX_CLIPBOARD_ENTRIES,
    MAX_CLIPBOARD_ITEM_BYTES, MAX_CLIPBOARD_TOTAL_BYTES, MAX_KEEP_STATE_SECS, MAX_MICA_OPACITY,
    MIN_CLIPBOARD_ENTRIES, MIN_CLIPBOARD_ITEM_BYTES, PaletteSize, ReduceMotion, SearchEngine,
    Settings, TextSize, matches_ignored_app, matches_ignored_entry,
};
use crate::core::tickers::{self, MAX_TICKERS};
use crate::core::update::Update;
use crate::win::{hotkey, package};

use super::model::UpdateStatus;
use super::theme;
use super::ticker_cards::{SymbolLookup, TickerCards};

const MIB: f64 = 1024.0 * 1024.0;

/// An update action requested from Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateAction {
    Check,
    Install,
    OpenNotes,
}

enum Status {
    Idle,
    Saving,
    Saved,
    Failed(String),
}

pub struct SettingsView {
    /// The accepted config's settings.
    saved: Settings,
    /// The form's current values.
    draft: Settings,
    status: Status,
    save_request: Option<Settings>,
    open_file: bool,
    record_request: bool,
    open_weather: bool,
    update_action: Option<UpdateAction>,
    /// The draft as it was when Escape was pressed with unsaved changes; a
    /// second press leaves and discards them unless the draft changed since.
    confirm_discard: Option<Settings>,
    /// Installed font families, listed off the UI thread each time the form
    /// opens; `None` until the first list arrives.
    font_families: Option<Vec<String>>,
    font_list_pending: bool,
    /// The window was created for Mica, so the opacity applies.
    mica: bool,
    /// Search query inside the Ignored apps dropdown.
    ignored_apps_search: String,
    /// Whether the Ignored apps dropdown was open on the last frame.
    ignored_apps_open: bool,
    /// Escape closed the Ignored apps dropdown; apply on the next `ui` pass.
    close_ignored_apps: bool,
    /// The user clicked Browse… beside Ignored apps.
    pick_ignored_app: bool,
    /// Search query inside the Snippets disabled apps dropdown.
    snippet_apps_search: String,
    /// Whether the Snippets disabled apps dropdown was open on the last frame.
    snippet_apps_open: bool,
    /// Escape closed the Snippets disabled apps dropdown; apply on next `ui`.
    close_snippet_apps: bool,
    /// Built-in supported apps formatted as picker options for Snippets.
    supported_snippet_apps: Vec<InstalledAppOption>,
    /// Symbol being typed in Settings > General > Stock tickers.
    ticker_input: String,
    /// Inline format/duplicate error for `ticker_input`.
    ticker_error: Option<String>,
    /// Symbol just added in Settings, to check against Yahoo Finance immediately.
    check_ticker: Option<String>,
}

impl SettingsView {
    pub fn new(settings: &Settings, mica: bool) -> Self {
        let supported_snippet_apps = crate::core::snippet_expand::SUPPORTED_APPS
            .iter()
            .map(|(exe, name)| InstalledAppOption {
                name: (*name).to_owned(),
                exe: (*exe).to_owned(),
            })
            .collect();
        Self {
            saved: settings.clone(),
            draft: settings.clone(),
            status: Status::Idle,
            save_request: None,
            open_file: false,
            record_request: false,
            open_weather: false,
            update_action: None,
            confirm_discard: None,
            font_families: None,
            font_list_pending: false,
            mica,
            ignored_apps_search: String::new(),
            ignored_apps_open: false,
            close_ignored_apps: false,
            pick_ignored_app: false,
            snippet_apps_search: String::new(),
            snippet_apps_open: false,
            close_snippet_apps: false,
            supported_snippet_apps,
            ticker_input: String::new(),
            ticker_error: None,
            check_ticker: None,
        }
    }

    /// Opening the view starts from the accepted settings. Returns whether
    /// to list the installed fonts again, which picks up fonts installed
    /// since the last list; the previous list shows meanwhile.
    pub fn open(&mut self) -> bool {
        if !matches!(self.status, Status::Saving) {
            self.draft = self.saved.clone();
            self.status = Status::Idle;
        }
        self.confirm_discard = None;
        self.ignored_apps_search.clear();
        self.ignored_apps_open = false;
        self.close_ignored_apps = false;
        self.pick_ignored_app = false;
        self.snippet_apps_search.clear();
        self.snippet_apps_open = false;
        self.close_snippet_apps = false;
        self.ticker_input.clear();
        self.ticker_error = None;
        self.check_ticker = None;
        !std::mem::replace(&mut self.font_list_pending, true)
    }

    /// The form's current values, which the palette's colors preview.
    pub fn draft(&self) -> &Settings {
        &self.draft
    }

    pub fn font_families_listed(&mut self, families: Vec<String>) {
        self.font_families = Some(families);
        self.font_list_pending = false;
    }

    /// The list could not be started; the next open retries.
    pub fn font_list_failed(&mut self) {
        self.font_list_pending = false;
    }

    /// Escape closes an open picker first, then asks once when unsaved changes
    /// would be discarded; true when it was handled here rather than leaving.
    pub fn escape(&mut self) -> bool {
        if self.ignored_apps_open {
            self.close_ignored_apps = true;
            return true;
        }
        if self.snippet_apps_open {
            self.close_snippet_apps = true;
            return true;
        }
        let dirty = self.draft != self.saved;
        let warned = self.confirm_discard.as_ref() == Some(&self.draft);
        if dirty && !warned && !matches!(self.status, Status::Saving) {
            self.confirm_discard = Some(self.draft.clone());
            return true;
        }
        false
    }

    /// A config was accepted (a save finished, or the file was reloaded).
    /// Unsaved edits survive an unrelated reload. Returns whether this
    /// completed a save from the form.
    pub fn config_accepted(&mut self, settings: &Settings) -> bool {
        let dirty = self.draft != self.saved;
        self.saved = settings.clone();
        if matches!(self.status, Status::Saving) {
            self.draft = settings.clone();
            self.status = Status::Saved;
            return true;
        }
        if !dirty {
            self.draft = settings.clone();
        }
        false
    }

    /// A save failed before or during the reload that applies it.
    pub fn save_failed(&mut self, message: String) {
        if matches!(self.status, Status::Saving) {
            self.status = Status::Failed(message);
        }
    }

    pub fn set_hotkey(&mut self, chord: String) {
        self.draft.summon_hotkey = chord;
    }

    pub fn add_ignored_app(&mut self, path: String) {
        let trimmed = path.trim();
        if !trimmed.is_empty() && !matches_ignored_app(trimmed, &self.draft.clipboard_ignored_apps)
        {
            self.draft.clipboard_ignored_apps.push(trimmed.to_owned());
        }
    }

    pub fn take_save_request(&mut self) -> Option<Settings> {
        self.save_request.take()
    }

    pub fn take_open_file(&mut self) -> bool {
        std::mem::take(&mut self.open_file)
    }

    pub fn take_record_request(&mut self) -> bool {
        std::mem::take(&mut self.record_request)
    }

    pub fn take_open_weather(&mut self) -> bool {
        std::mem::take(&mut self.open_weather)
    }

    pub fn take_pick_ignored_app(&mut self) -> bool {
        std::mem::take(&mut self.pick_ignored_app)
    }

    pub fn take_update_action(&mut self) -> Option<UpdateAction> {
        self.update_action.take()
    }

    pub fn take_check_ticker(&mut self) -> Option<String> {
        self.check_ticker.take()
    }

    /// Ctrl+S saves.
    pub fn handle_keys(&mut self, ui: &mut egui::Ui) {
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) {
            self.save();
        }
    }

    fn problem(&self) -> Option<String> {
        if let Err(e) = hotkey::check(&self.draft.summon_hotkey) {
            return Some(format!("Summon hotkey: {e}"));
        }
        // The path only appears in file errors; form errors drop the prefix.
        self.draft.validate(Path::new("")).err().map(|e| {
            let text = e.to_string();
            text.strip_prefix("invalid : ").unwrap_or(&text).to_owned()
        })
    }

    fn save(&mut self) {
        if self.draft != self.saved
            && self.problem().is_none()
            && !matches!(self.status, Status::Saving)
        {
            self.status = Status::Saving;
            self.save_request = Some(self.draft.clone());
        }
    }

    /// `weather_city` is the city whose weather shows, if any; the Weather
    /// view edits it. `tickers` provides lookup state so unknown symbols say so
    /// here. `installed_apps` backs the Clipboard ignored-apps picker.
    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        recording: bool,
        weather_city: Option<&str>,
        tickers: &TickerCards,
        update_status: UpdateStatus,
        available_update: Option<&Update>,
        installed_apps: &[InstalledAppOption],
    ) {
        let dirty = self.draft != self.saved;
        let draft = &mut self.draft;

        theme::section_label(ui, "General");
        form(ui, "general", |ui| {
            ui.label("Summon hotkey");
            ui.horizontal(|ui| {
                ui.add_enabled(
                    !recording,
                    egui::TextEdit::singleline(&mut draft.summon_hotkey).desired_width(200.0),
                );
                let label = if recording {
                    "Press keys… (Esc cancels)"
                } else {
                    "Record"
                };
                let response = ui.add(egui::Button::new(label).selected(recording));
                if response.clicked() && !recording {
                    self.record_request = true;
                    // A focused button would activate on Space/Enter.
                    response.surrender_focus();
                    ui.memory_mut(|m| m.stop_text_input());
                }
            });
            ui.end_row();

            ui.label("Startup");
            ui.checkbox(&mut draft.start_at_login, "Start smolcast when you sign in");
            ui.end_row();

            ui.label("Updates");
            // The Microsoft Store updates its own package (plan §15).
            if package::is_packaged() {
                ui.label("The Microsoft Store keeps smolcast up to date");
            } else {
                ui.vertical(|ui| {
                    ui.checkbox(
                        &mut draft.check_for_updates,
                        "Check GitHub for a new version once a day",
                    );
                    ui.horizontal(|ui| {
                        let check = ui.add_enabled(
                            update_status == UpdateStatus::Idle,
                            egui::Button::new("Check for updates"),
                        );
                        if check.clicked() {
                            self.update_action = Some(UpdateAction::Check);
                        }
                        match update_status {
                            UpdateStatus::Checking => {
                                theme::busy_small(ui, "Checking…");
                            }
                            UpdateStatus::Installing => {
                                let label = match available_update {
                                    Some(u) => format!("Downloading smolcast {}…", u.version),
                                    None => "Downloading update…".to_owned(),
                                };
                                theme::busy_small(ui, &label);
                            }
                            UpdateStatus::Idle => {
                                if let Some(update) = available_update {
                                    hint(ui, &format!("smolcast {} is available", update.version));
                                }
                            }
                        }
                    });
                    if update_status == UpdateStatus::Idle && available_update.is_some() {
                        ui.horizontal(|ui| {
                            let install = ui
                                .add_enabled(!dirty, egui::Button::new("Install and Restart"))
                                .on_hover_text(
                                    "Downloads the release from GitHub and restarts smolcast",
                                )
                                .on_disabled_hover_text("Save or revert your changes first");
                            if install.clicked() {
                                self.update_action = Some(UpdateAction::Install);
                            }
                            if ui.button("What's New").clicked() {
                                self.update_action = Some(UpdateAction::OpenNotes);
                            }
                        });
                    }
                });
            }
            ui.end_row();

            ui.label("Weather");
            ui.horizontal(|ui| {
                let label = match weather_city {
                    Some(_) => "Change…",
                    None => "Add a city…",
                };
                let open = ui
                    .add_enabled(!dirty, egui::Button::new(label))
                    .on_disabled_hover_text("Save or revert your changes first");
                if open.clicked() {
                    self.open_weather = true;
                }
                hint(
                    ui,
                    weather_city.unwrap_or("off; smolcast asks for no weather"),
                );
            });
            ui.end_row();

            ui.label("Stock tickers");
            tickers_editor(
                ui,
                &mut draft.tickers,
                weather_city.is_some(),
                tickers,
                &mut self.ticker_input,
                &mut self.ticker_error,
                &mut self.check_ticker,
            );
            ui.end_row();

            ui.label("Web search");
            choice(
                ui,
                "search_engine",
                COMBO_WIDTH,
                &mut draft.search_engine,
                SearchEngine::ALL,
                SearchEngine::name,
            );
            ui.end_row();

            if draft.search_engine == SearchEngine::Custom {
                ui.label("");
                ui.vertical(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.web_search_url)
                            .desired_width(COMBO_WIDTH + 80.0),
                    );
                    hint(ui, "%s is replaced by the query");
                });
                ui.end_row();
            }
        });

        section_gap(ui);
        theme::section_label(ui, "Palette");
        form(ui, "palette", |ui| {
            ui.label("Appearance");
            choice(
                ui,
                "appearance",
                SIZE_COMBO_WIDTH,
                &mut draft.appearance,
                Appearance::ALL,
                appearance_label,
            );
            ui.end_row();

            ui.label("Theme");
            theme_choice(ui, &mut draft.theme);
            ui.end_row();

            ui.label("Mica opacity");
            mica_opacity(ui, draft, self.mica);
            ui.end_row();

            ui.label("Window size");
            ui.horizontal(|ui| {
                choice(
                    ui,
                    "palette_size",
                    SIZE_COMBO_WIDTH,
                    &mut draft.palette_size,
                    PaletteSize::ALL,
                    palette_size_label,
                );
                hint(ui, "larger shows more results");
            });
            ui.end_row();

            ui.label("Text size");
            choice(
                ui,
                "text_size",
                SIZE_COMBO_WIDTH,
                &mut draft.text_size,
                TextSize::ALL,
                text_size_label,
            );
            ui.end_row();

            ui.label("Font");
            let families = self.font_families.as_deref();
            ui.horizontal(|ui| {
                font_choice(ui, &mut draft.font, families.unwrap_or_default());
                let font = draft.font.trim();
                match families {
                    None => hint(ui, "listing fonts…"),
                    Some(families)
                        if !font.is_empty()
                            && !families.iter().any(|f| f.eq_ignore_ascii_case(font)) =>
                    {
                        hint(ui, "not installed; using Segoe UI")
                    }
                    Some(_) => {}
                }
            });
            ui.end_row();

            ui.label("Reduce motion");
            ui.horizontal(|ui| {
                choice(
                    ui,
                    "reduce_motion",
                    SIZE_COMBO_WIDTH,
                    &mut draft.reduce_motion,
                    ReduceMotion::ALL,
                    reduce_motion_label,
                );
                hint(ui, "fades only, no sliding or zooming");
            });
            ui.end_row();

            ui.label("Keep state");
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut draft.keep_state_secs)
                        .range(0..=MAX_KEEP_STATE_SECS)
                        .suffix(" s"),
                );
                hint(ui, "after dismissing; 0 always starts fresh");
            });
            ui.end_row();
        });

        section_gap(ui);
        theme::section_label(ui, "Clipboard");
        form(ui, "clipboard", |ui| {
            ui.label("History");
            ui.checkbox(&mut draft.clipboard_capture, "Record clipboard history");
            ui.end_row();

            ui.label("Source");
            choice(
                ui,
                "clipboard_source",
                COMBO_WIDTH,
                &mut draft.clipboard_source,
                [
                    ClipboardSource::Auto,
                    ClipboardSource::Windows,
                    ClipboardSource::Smolcast,
                ],
                source_label,
            );
            ui.end_row();

            ui.label("Persistence");
            ui.checkbox(
                &mut draft.clipboard_persist,
                "Keep smolcast's history across restarts (encrypted)",
            );
            ui.end_row();

            ui.label("Forget after");
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut draft.clipboard_max_age_days)
                        .range(0..=MAX_CLIPBOARD_AGE_DAYS)
                        .suffix(" days"),
                );
                hint(ui, "0 keeps items until the limits below");
            });
            ui.end_row();

            ui.label("Max entries");
            ui.add(
                egui::DragValue::new(&mut draft.clipboard_max_entries)
                    .range(MIN_CLIPBOARD_ENTRIES..=MAX_CLIPBOARD_ENTRIES),
            );
            ui.end_row();

            ui.label("Max item size");
            mib_field(
                ui,
                &mut draft.clipboard_max_item_bytes,
                MIN_CLIPBOARD_ITEM_BYTES,
                MAX_CLIPBOARD_ITEM_BYTES,
            );
            ui.end_row();

            ui.label("Max total size");
            mib_field(
                ui,
                &mut draft.clipboard_max_total_bytes,
                MIN_CLIPBOARD_ITEM_BYTES,
                MAX_CLIPBOARD_TOTAL_BYTES,
            );
            ui.end_row();

            ui.label("Ignored apps");
            app_list_picker(
                ui,
                "clipboard_ignored_apps_popup",
                &mut draft.clipboard_ignored_apps,
                installed_apps,
                "ignored",
                "smolcast history only",
                "Search installed apps…",
                &mut self.ignored_apps_search,
                &mut self.ignored_apps_open,
                &mut self.close_ignored_apps,
                Some(&mut self.pick_ignored_app),
            );
            ui.end_row();
        });

        section_gap(ui);
        theme::section_label(ui, "Snippets");
        form(ui, "snippets", |ui| {
            ui.label("Expansion");
            ui.vertical(|ui| {
                ui.checkbox(
                    &mut draft.snippet_expansion,
                    "Expand snippet keywords as you type",
                );
                hint(
                    ui,
                    "reads text before the caret in supported apps via UI Automation",
                );
            });
            ui.end_row();

            ui.label("Disabled apps");
            app_list_picker(
                ui,
                "snippet_disabled_apps_popup",
                &mut draft.snippet_expansion_disabled_apps,
                &self.supported_snippet_apps,
                "disabled",
                "skip as-you-type expansion in these apps",
                "Search supported apps…",
                &mut self.snippet_apps_search,
                &mut self.snippet_apps_open,
                &mut self.close_snippet_apps,
                None,
            );
            ui.end_row();
        });

        section_gap(ui);
        self.actions_ui(ui);
    }

    /// Save and Revert with the form's status, then the config file link on
    /// the right.
    fn actions_ui(&mut self, ui: &mut egui::Ui) {
        let problem = self.problem();
        let dirty = self.draft != self.saved;
        let weak = ui.visuals().weak_text_color();
        let (text, color) = match (&problem, &self.status) {
            (Some(problem), _) => (problem.clone(), theme::ERROR),
            (None, Status::Saving) => ("Saving…".to_owned(), weak),
            (None, Status::Failed(e)) => (e.clone(), theme::ERROR),
            (None, Status::Saved) if !dirty => ("Saved.".to_owned(), weak),
            (None, _) if dirty && self.confirm_discard.as_ref() == Some(&self.draft) => (
                "Unsaved changes. Press Esc again to discard.".to_owned(),
                weak,
            ),
            (None, _) if dirty => ("Unsaved changes.".to_owned(), weak),
            (None, _) => (String::new(), weak),
        };
        ui.horizontal(|ui| {
            let saving = matches!(self.status, Status::Saving);
            let save = ui
                .add_enabled(
                    dirty && problem.is_none() && !saving,
                    egui::Button::new("Save"),
                )
                .on_hover_text("Ctrl+S");
            if save.clicked() {
                self.save();
            }
            if ui
                .add_enabled(dirty && !saving, egui::Button::new("Revert"))
                .clicked()
            {
                self.draft = self.saved.clone();
                self.status = Status::Idle;
                self.ticker_input.clear();
                self.ticker_error = None;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Edit config file…")
                    .on_hover_text("Scripts are configured in config.toml")
                    .clicked()
                {
                    self.open_file = true;
                }
                if !text.is_empty() {
                    ui.add(egui::Label::new(RichText::new(text).color(color).small()).truncate());
                }
            });
        });
    }
}

/// Label column width, shared by every section so their controls line up.
const LABEL_WIDTH: f32 = 112.0;
const COMBO_WIDTH: f32 = 240.0;
const SIZE_COMBO_WIDTH: f32 = 120.0;
/// Vertical gap between form rows.
const ROW_GAP: f32 = 6.0;

/// A two-column section: labels on the left, controls on the right.
fn form(ui: &mut egui::Ui, id: &str, add_rows: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .min_col_width(LABEL_WIDTH)
        .spacing([theme::GUTTER as f32, ROW_GAP])
        .show(ui, add_rows);
}

fn section_gap(ui: &mut egui::Ui) {
    ui.add_space(2.0 * theme::SECTION_GAP);
}

/// A gray note beside a setting; styled like a section label.
fn hint(ui: &mut egui::Ui, text: &str) {
    theme::section_label(ui, text);
}

/// A drop-down over `options`, showing `label` of the current value.
fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    width: f32,
    value: &mut T,
    options: impl IntoIterator<Item = T>,
    label: fn(T) -> &'static str,
) {
    egui::ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(label(*value))
        .show_ui(ui, |ui| {
            for option in options {
                ui.selectable_value(&mut *value, option, label(option));
            }
        });
}

/// A drop-down of the installed families, with Segoe UI as the default.
fn font_choice(ui: &mut egui::Ui, font: &mut String, families: &[String]) {
    const DEFAULT: &str = "Segoe UI (default)";
    let is_default = font.trim().is_empty();
    let selected = if is_default { DEFAULT } else { font.as_str() };
    egui::ComboBox::from_id_salt("font")
        .width(COMBO_WIDTH)
        .selected_text(selected)
        .height(320.0)
        .show_ui(ui, |ui| {
            if ui.selectable_label(is_default, DEFAULT).clicked() {
                font.clear();
            }
            for family in families {
                if ui.selectable_label(font == family, family).clicked() {
                    family.clone_into(font);
                }
            }
        });
}

/// A drop-down of the color themes, each led by a swatch of its variant
/// for the mode showing now.
fn theme_choice(ui: &mut egui::Ui, value: &mut ColorTheme) {
    egui::ComboBox::from_id_salt("theme")
        .width(SIZE_COMBO_WIDTH)
        .selected_text(theme_label(*value))
        .show_ui(ui, |ui| {
            for option in ColorTheme::ALL {
                let id = egui::IdSalt::new(("swatch", option as u8));
                let row = egui::Button::selectable(
                    *value == option,
                    (
                        egui::Atom::custom(id, egui::Vec2::splat(theme::SWATCH)),
                        theme_label(option),
                    ),
                )
                .atom_ui(ui);
                if let Some(rect) = row.rect(id) {
                    theme::swatch(ui, option, rect);
                }
                if row.response.clicked() {
                    *value = option;
                }
            }
        });
}

/// How much of the theme's background covers Mica: a slider with its
/// number, starting at the theme's default, and a way back to it.
fn mica_opacity(ui: &mut egui::Ui, draft: &mut Settings, mica: bool) {
    let own = theme::mica_opacity(draft.theme);
    ui.horizontal(|ui| {
        ui.add_enabled_ui(mica, |ui| {
            let mut opacity = draft.mica_opacity.unwrap_or(own);
            let slider = egui::Slider::new(&mut opacity, 0..=MAX_MICA_OPACITY).suffix("%");
            if ui.add(slider).changed() {
                draft.mica_opacity = Some(opacity);
            }
            if draft.mica_opacity.is_some() && ui.button("Reset").clicked() {
                draft.mica_opacity = None;
            }
        });
        if !mica {
            hint(ui, "Mica is off on this PC");
        } else if draft.mica_opacity.is_none() {
            hint(ui, "default");
        }
    });
}

fn theme_label(value: ColorTheme) -> &'static str {
    match value {
        ColorTheme::Default => "Default",
        ColorTheme::Claude => "Claude",
        ColorTheme::Slate => "Slate",
        ColorTheme::Sage => "Sage",
        ColorTheme::Mono => "Mono",
    }
}

fn appearance_label(value: Appearance) -> &'static str {
    match value {
        Appearance::System => "Follow Windows",
        Appearance::Light => "Light",
        Appearance::Dark => "Dark",
    }
}

fn source_label(source: ClipboardSource) -> &'static str {
    match source {
        ClipboardSource::Auto => "Automatic (Windows history if on)",
        ClipboardSource::Windows => "Windows clipboard history",
        ClipboardSource::Smolcast => "smolcast history",
    }
}

fn palette_size_label(size: PaletteSize) -> &'static str {
    match size {
        PaletteSize::Small => "Small",
        PaletteSize::Medium => "Medium",
        PaletteSize::Large => "Large",
    }
}

fn text_size_label(size: TextSize) -> &'static str {
    match size {
        TextSize::Small => "Small",
        TextSize::Medium => "Medium",
        TextSize::Large => "Large",
    }
}

fn reduce_motion_label(value: ReduceMotion) -> &'static str {
    match value {
        ReduceMotion::System => "Follow Windows",
        ReduceMotion::On => "On",
        ReduceMotion::Off => "Off",
    }
}

/// Edit a byte count in MiB. An untouched field keeps its exact byte value.
fn mib_field(ui: &mut egui::Ui, bytes: &mut usize, min: usize, max: usize) {
    let mut mib = *bytes as f64 / MIB;
    let response = ui.add(
        egui::DragValue::new(&mut mib)
            .range(min as f64 / MIB..=max as f64 / MIB)
            .speed(0.25)
            .max_decimals(2)
            .suffix(" MiB"),
    );
    if response.changed() {
        *bytes = (mib * MIB).round() as usize;
    }
}

/// A searchable dropdown palette of apps for `clipboard_ignored_apps` and
/// `snippet_expansion_disabled_apps`, with an optional Browse… button and
/// removable pills for the currently listed entries below it.
#[allow(clippy::too_many_arguments)]
fn app_list_picker(
    ui: &mut egui::Ui,
    popup_salt: &str,
    ignored: &mut Vec<String>,
    options: &[InstalledAppOption],
    plural_verb: &str,
    hint_text: &str,
    search_hint: &str,
    search: &mut String,
    is_open: &mut bool,
    close_popup: &mut bool,
    pick_app: Option<&mut bool>,
) {
    const PICKER_WIDTH: f32 = COMBO_WIDTH + 80.0;
    let popup_id = ui.make_persistent_id(popup_salt);
    if std::mem::take(close_popup) {
        egui::Popup::close_id(ui.ctx(), popup_id);
        search.clear();
    }

    ui.vertical(|ui| {
        let summary = match ignored.as_slice() {
            [] => "Select apps…".to_owned(),
            [only] => app_label(only, options).to_owned(),
            many => format!("{} apps {plural_verb}", many.len()),
        };
        let button = ui.horizontal(|ui| {
            let btn = ui.add_sized(
                [COMBO_WIDTH, ui.spacing().interact_size.y],
                egui::Button::new(summary).right_text("▾").truncate(),
            );
            if let Some(pick_app) = pick_app
                && ui
                    .button("Browse…")
                    .on_hover_text("Choose a portable or unlisted executable")
                    .clicked()
            {
                *pick_app = true;
            }
            btn
        });
        hint(ui, hint_text);

        let was_open = *is_open;
        egui::Popup::menu(&button.inner)
            .id(popup_id)
            .width(PICKER_WIDTH)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(ui.available_width());
                let search_box = ui.add(
                    egui::TextEdit::singleline(search)
                        .desired_width(f32::INFINITY)
                        .hint_text(search_hint),
                );
                if !was_open {
                    search_box.request_focus();
                }
                ui.separator();

                let query = search.trim().to_owned();
                let matches = filter_installed_apps(options, &query);
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if matches.is_empty() && query.is_empty() {
                            ui.label(RichText::new("No apps found.").weak());
                        }
                        for opt in &matches {
                            let mut checked = matches_ignored_app(&opt.exe, ignored);
                            let changed = ui
                                .horizontal(|ui| {
                                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                                    let mut toggled = ui.checkbox(&mut checked, "").changed();
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&opt.exe).weak().small(),
                                                )
                                                .truncate(),
                                            );
                                            ui.with_layout(
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add(
                                                            egui::Label::new(&opt.name)
                                                                .truncate()
                                                                .sense(egui::Sense::click()),
                                                        )
                                                        .clicked()
                                                    {
                                                        checked = !checked;
                                                        toggled = true;
                                                    }
                                                },
                                            );
                                        },
                                    );
                                    toggled
                                })
                                .inner;
                            if changed {
                                toggle_ignored_app(ignored, &opt.exe, checked);
                            }
                        }
                        let can_add_custom = !query.is_empty()
                            && !query.contains('\0')
                            && !matches_ignored_app(&query, ignored)
                            && !ignored.iter().any(|e| matches_ignored_entry(e, &query))
                            && !options
                                .iter()
                                .any(|opt| matches_ignored_entry(&opt.exe, &query));
                        if can_add_custom {
                            if !matches.is_empty() {
                                ui.separator();
                            }
                            if ui
                                .selectable_label(false, format!("+ Add \"{query}\""))
                                .clicked()
                            {
                                ignored.push(query);
                                search.clear();
                            }
                        }
                    });
            });
        // Check egui's popup memory after `.show`: `CloseOnClickOutside` closes
        // it for the next frame while still returning `Some` on this frame.
        let still_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
        *is_open = still_open;
        if was_open && !still_open {
            search.clear();
            ui.ctx().request_repaint();
        }

        if !ignored.is_empty() {
            ui.allocate_ui_with_layout(
                egui::vec2(PICKER_WIDTH, 0.0),
                egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true),
                |ui| {
                    let mut remove_index = None;
                    for (i, entry) in ignored.iter().enumerate() {
                        let label = app_label(entry, options);
                        if ui
                            .small_button(format!("{label}  ×"))
                            .on_hover_text(format!("Remove {entry}"))
                            .clicked()
                        {
                            remove_index = Some(i);
                        }
                    }
                    if let Some(i) = remove_index {
                        ignored.remove(i);
                    }
                },
            );
        }
    });
}

fn app_label<'a>(entry: &'a str, installed_apps: &'a [InstalledAppOption]) -> &'a str {
    if let Some(opt) = installed_apps
        .iter()
        .find(|opt| matches_ignored_entry(&opt.exe, entry))
    {
        return opt.name.as_str();
    }
    entry
        .rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(entry)
}

fn filter_installed_apps<'a>(
    installed_apps: &'a [InstalledAppOption],
    query: &str,
) -> Vec<&'a InstalledAppOption> {
    if query.is_empty() {
        return installed_apps.iter().collect();
    }
    let matcher = SkimMatcherV2::default();
    let mut scored: Vec<(i64, &InstalledAppOption)> = installed_apps
        .iter()
        .filter_map(|opt| {
            let best = matcher
                .fuzzy_match(&opt.name, query)
                .into_iter()
                .chain(matcher.fuzzy_match(&opt.exe, query))
                .max()?;
            Some((best, opt))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored.into_iter().map(|(_, opt)| opt).collect()
}

fn toggle_ignored_app(ignored: &mut Vec<String>, exe: &str, enabled: bool) {
    if enabled {
        if !matches_ignored_app(exe, ignored) {
            ignored.push(exe.to_owned());
        }
    } else {
        ignored.retain(|entry| !matches_ignored_entry(exe, entry));
    }
}

fn tickers_editor(
    ui: &mut egui::Ui,
    symbols: &mut Vec<String>,
    has_weather: bool,
    tickers: &TickerCards,
    input: &mut String,
    error: &mut Option<String>,
    check_ticker: &mut Option<String>,
) {
    ui.vertical(|ui| {
        if symbols.is_empty() {
            hint(ui, "off; smolcast asks for no prices");
        } else {
            let mut remove = None;
            for (idx, sym) in symbols.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.strong(sym);
                    match tickers.lookup_status(sym) {
                        SymbolLookup::Unknown => {
                            ui.label(
                                RichText::new("Unknown symbol")
                                    .color(theme::WARNING)
                                    .small(),
                            );
                        }
                        SymbolLookup::Loading => hint(ui, "checking…"),
                        SymbolLookup::Known(Some(name)) => {
                            ui.add(egui::Label::new(RichText::new(name).weak().small()).truncate());
                        }
                        SymbolLookup::Error(err) => {
                            ui.add(egui::Label::new(RichText::new(err).weak().small()).truncate());
                        }
                        SymbolLookup::Known(None) | SymbolLookup::Idle => {}
                    }
                    if ui
                        .small_button("×")
                        .on_hover_text(format!("Remove {sym}"))
                        .clicked()
                    {
                        remove = Some(idx);
                    }
                });
            }
            if let Some(idx) = remove {
                symbols.remove(idx);
                *error = None;
            }
        }

        if symbols.len() < MAX_TICKERS {
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(input)
                        .desired_width(110.0)
                        .hint_text("AAPL"),
                );
                let enter = edit.lost_focus()
                    && ui.input(|i| i.key_pressed(Key::Enter))
                    && !input.trim().is_empty();
                if edit.changed() {
                    *error = None;
                }
                let clicked = ui
                    .add_enabled(!input.trim().is_empty(), egui::Button::new("Add"))
                    .clicked();
                if enter || clicked {
                    let normalized = tickers::normalize_symbol(input);
                    if let Some(problem) = tickers::symbol_problem(&normalized) {
                        *error = Some(problem);
                    } else if symbols.iter().any(|s| s.eq_ignore_ascii_case(&normalized)) {
                        *error = Some(format!("{normalized} is already listed"));
                    } else {
                        symbols.push(normalized.clone());
                        *check_ticker = Some(normalized);
                        input.clear();
                        *error = None;
                    }
                }
            });
        }

        if let Some(err) = error.as_deref() {
            ui.label(RichText::new(err).color(theme::ERROR).small());
        } else if has_weather && symbols.len() >= MAX_TICKERS {
            hint(ui, "weather uses 1 of 3 card slots; the first 2 show");
        }
    });
}
