//! Emoji picker view (plan §9): keyword search over the pinned table, a
//! keyboard-navigable grid, and paste through the shared paste service.
//!
//! Backend-neutral: it raises a paste request with the exact sequence text;
//! the model owns the paste service. Glyphs are color bitmaps rasterized by
//! Windows (DirectWrite) on request for visible cells only, and cached in a
//! bounded texture set; the pasted codepoints are the contract.

use egui::{Key, Modifiers, RichText, TextureHandle, Vec2};

use crate::core::config::PaletteSize;
use crate::core::emoji::{self, Emoji};
use crate::core::emoji_data::GROUPS;
use crate::core::list_cursor::{self, ListCursor};
use crate::core::motion::POP_SECS;
use crate::core::request_cache::RequestCache;
use crate::win::icon::IconRgba;

use super::{list, motion, theme};

/// Grid rows shown at once in a medium palette.
const MEDIUM_ROWS: usize = 6;
const CELL: f32 = 44.0;
/// Space between grid cells.
const GRID_GAP: f32 = 2.0;
const GLYPH_SIZE: f32 = 28.0;
/// Glyph textures kept alive: a few grid pages at any display scale.
const GLYPH_CACHE_CAP: usize = 256;

/// A glyph the host should rasterize.
pub struct GlyphRequest {
    pub index: usize,
    pub text: &'static str,
    pub edge: u32,
}

pub struct EmojiView {
    /// Indices into `emoji::all()` for `results_for`.
    results: Vec<usize>,
    results_for: Option<String>,
    cursor: ListCursor,
    paste_request: Option<&'static str>,
    /// Rasterized glyphs by emoji table index.
    glyphs: RequestCache<usize, TextureHandle>,
    requests: Vec<GlyphRequest>,
    /// Grid shape, from the palette size.
    columns: usize,
    rows: usize,
}

impl Default for EmojiView {
    fn default() -> Self {
        Self::new()
    }
}

impl EmojiView {
    pub fn new() -> Self {
        Self {
            results: Vec::new(),
            results_for: None,
            cursor: ListCursor::default(),
            paste_request: None,
            glyphs: RequestCache::new(GLYPH_CACHE_CAP),
            requests: Vec::new(),
            columns: 12,
            rows: MEDIUM_ROWS,
        }
    }

    /// Columns fill the window's width; rows follow the list rows.
    pub fn set_palette_size(&mut self, size: PaletteSize) {
        self.columns = match size {
            PaletteSize::Small => 11,
            PaletteSize::Medium => 12,
            PaletteSize::Large => 15,
        };
        self.rows = theme::visible_rows(MEDIUM_ROWS, size);
        self.cursor.first_row = 0;
    }

    pub fn take_glyph_requests(&mut self) -> Vec<GlyphRequest> {
        std::mem::take(&mut self.requests)
    }

    pub fn on_glyph(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        edge: u32,
        result: Result<IconRgba, String>,
    ) {
        // Rendered before a scale change, or no longer wanted.
        if !self.glyphs.accept(&index, edge) {
            return;
        }
        match result {
            Ok(glyph) => {
                let texture = list::icon_texture(ctx, "emoji", &glyph);
                self.glyphs.insert(index, texture);
            }
            Err(_) => self.glyphs.fail(index),
        }
    }

    /// The texture for `index`, requesting it when missing.
    fn glyph(&mut self, index: usize) -> Option<TextureHandle> {
        let texture = self.glyphs.get(&index);
        if texture.is_none() && self.glyphs.begin(&index) {
            self.requests.push(GlyphRequest {
                index,
                text: emoji::all()[index].text,
                edge: self.glyphs.edge(),
            });
        }
        texture
    }

    pub fn open(&mut self) {
        self.cursor.reset();
        self.results_for = None;
    }

    /// The exact sequence to paste, once per commit.
    pub fn take_paste_request(&mut self) -> Option<&'static str> {
        self.paste_request.take()
    }

    /// Consume grid navigation keys before the search field sees them. Left and
    /// Right move within the grid, so the search cursor cannot be moved with
    /// them while the picker is open.
    pub fn handle_keys(&mut self, ui: &mut egui::Ui, paste_enabled: bool) {
        let (left, right, up, down, enter) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(Modifiers::NONE, Key::ArrowRight),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        let count = self.results.len();
        if count > 0 {
            if right {
                self.cursor.selected = (self.cursor.selected + 1).min(count - 1);
            }
            if left {
                self.cursor.selected = self.cursor.selected.saturating_sub(1);
            }
            if down {
                self.cursor.selected = (self.cursor.selected + self.columns).min(count - 1);
            }
            if up {
                self.cursor.selected = self.cursor.selected.saturating_sub(self.columns);
            }
        }
        if enter && paste_enabled {
            self.commit(self.cursor.selected);
        }
    }

    fn commit(&mut self, index: usize) {
        if let Some(&entry) = self.results.get(index) {
            self.paste_request = Some(emoji::all()[entry].text);
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, query: &str, paste_enabled: bool) {
        let query = query.trim();
        if self.results_for.as_deref() != Some(query) {
            self.results = emoji::search(query);
            self.results_for = Some(query.to_owned());
            self.cursor.reset();
        }
        if self.results.is_empty() {
            theme::inset(ui, |ui| {
                ui.label(RichText::new("No matching emoji.").weak())
            });
            return;
        }
        self.cursor.clamp_selected(self.results.len());

        // The wheel scrolls whole grid rows; the selection keeps its column.
        let step = list::wheel_rows(ui, CELL + GRID_GAP, &mut self.cursor.wheel);
        let grid_rows = self.results.len().div_ceil(self.columns);
        let column = self.cursor.selected % self.columns;
        let row = list_cursor::scroll_window(
            &mut self.cursor.first_row,
            self.cursor.selected / self.columns,
            grid_rows,
            self.rows,
            step,
        );
        self.cursor.selected = (row * self.columns + column).min(self.results.len() - 1);

        let row = self.cursor.selected / self.columns;
        list_cursor::keep_visible(row, &mut self.cursor.first_row, self.rows);

        let edge = ((GLYPH_SIZE * ui.ctx().pixels_per_point()).round() as u32).clamp(16, 128);
        self.glyphs.set_edge(edge);

        let table = emoji::all();
        let start = self.cursor.first_row * self.columns;
        let end = (start + self.rows * self.columns).min(self.results.len());
        let mut clicked = None;
        egui::Grid::new("emoji-grid")
            .spacing(Vec2::splat(GRID_GAP))
            .show(ui, |ui| {
                for offset in 0..end - start {
                    let index = start + offset;
                    let entry = self.results[index];
                    let glyph = self.glyph(entry);
                    if cell_ui(
                        ui,
                        &table[entry],
                        glyph.as_ref(),
                        index == self.cursor.selected,
                    )
                    .clicked()
                    {
                        clicked = Some(index);
                    }
                    if (offset + 1) % self.columns == 0 {
                        ui.end_row();
                    }
                }
            });
        if let Some(index) = clicked {
            self.cursor.selected = index;
            if paste_enabled {
                self.commit(index);
            }
        }

        ui.add_space(theme::SECTION_GAP);
        let selected_index = self.results[self.cursor.selected];
        let selected = &table[selected_index];
        let selected_glyph = self.glyph(selected_index);
        theme::inset(ui, |ui| {
            ui.horizontal(|ui| {
                let size = Vec2::splat(GLYPH_SIZE * 1.5);
                match &selected_glyph {
                    Some(texture) => {
                        ui.add(glyph_image(ui, selected, texture).fit_to_exact_size(size));
                    }
                    None => {
                        ui.allocate_exact_size(size, egui::Sense::hover());
                    }
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new(selected.name).strong());
                    ui.label(
                        RichText::new(format!(
                            "{} · {} of {}",
                            GROUPS[selected.group as usize],
                            self.cursor.selected + 1,
                            self.results.len()
                        ))
                        .weak()
                        .small(),
                    );
                });
            })
        });
    }
}

/// Symbols are rendered white and take the theme's text color here, so a
/// cached bitmap stays right when the appearance or theme changes.
fn glyph_image<'a>(ui: &egui::Ui, emoji: &Emoji, texture: &'a TextureHandle) -> egui::Image<'a> {
    let image = egui::Image::new(texture);
    if emoji.is_symbol() {
        image.tint(ui.visuals().text_color())
    } else {
        image
    }
}

fn cell_ui(
    ui: &mut egui::Ui,
    emoji: &Emoji,
    glyph: Option<&TextureHandle>,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(CELL), egui::Sense::click());
    // Tracked every frame, so a cell the keyboard leaves does not flash a
    // stale hover.
    let hover = motion::hover(ui, response.id, response.hovered() && !selected);
    if selected {
        let at = motion::glide(ui, ui.scope_id().with("selection"), rect);
        ui.painter().rect_filled(at, 8.0, theme::selected_fill(ui));
    } else {
        let fill = ui.visuals().widgets.hovered.weak_bg_fill;
        ui.painter()
            .rect_filled(rect, 8.0, fill.gamma_multiply(hover));
    }
    // Until its bitmap arrives (a few milliseconds) the cell stays empty;
    // drawing egui's own emoji font would flash tofu boxes.
    if let Some(texture) = glyph {
        // The selected glyph lifts a little.
        let pop = motion::movement(
            ui,
            response.id.with("pop"),
            selected,
            POP_SECS,
            egui::emath::easing::cubic_out,
        );
        let edge = GLYPH_SIZE * (1.0 + 0.08 * pop);
        let rect = egui::Rect::from_center_size(rect.center(), Vec2::splat(edge));
        glyph_image(ui, emoji, texture).paint_at(ui, rect);
    }
    response.on_hover_text(emoji.name)
}
