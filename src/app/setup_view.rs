//! Setup and uninstall pages (plan §16, decision 044), drawn in the
//! palette's own language: the header row, dissolving dividers, result rows
//! with the selection pip, and a footer whose actions carry their key caps.
//! The flow is the one Windows installers taught everyone (welcome, license,
//! location, options, progress, finish), with no page that asks nothing.
//!
//! The view only draws and collects choices; `setup_host` runs the work.

use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::emath::TSTransform;
use egui::{Align, FontId, Key, Layout, Modifiers, RichText, Sense, TextureHandle, Vec2};

use crate::core::motion::{self as timing, NAVIGATE};
use crate::core::setup::{self, FolderProblem, SetupPage};
use crate::win::setup::{InstallChoices, Step};

use super::list::{self, RowState};
use super::{motion, theme};

const LICENSE: &str = include_str!("../../LICENSE");
/// The welcome page's two rows.
const ROWS: usize = 2;
/// The license text's scrolling box, so the page keeps the window's height.
const LICENSE_HEIGHT: f32 = 236.0;
/// Steps the progress bar counts for an install.
const INSTALL_STEPS: f32 = 4.0;

/// What the host is asked to do after a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Install(InstallChoices),
    KeepPortable,
    Browse,
    /// Leave setup: open the installed copy when `launch`.
    Finish {
        launch: bool,
    },
    Uninstall {
        remove_data: bool,
    },
    Close,
}

/// How far the work has got, reported by the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Step(Step),
    Failed(String),
    /// Done: the installed exe after an install; after an uninstall, the
    /// install folder if setup created it.
    Finished(Option<PathBuf>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UninstallPage {
    Confirm,
    Removing,
    Removed,
    /// Uninstall was started from a copy that is not the installed one.
    NotInstalled,
}

enum Flow {
    Install {
        page: SetupPage,
        selected: usize,
        dir: String,
        start_menu: bool,
        desktop: bool,
        start_at_login: bool,
        launch: bool,
    },
    Uninstall {
        page: UninstallPage,
        dir: String,
        remove_data: bool,
    },
}

pub struct SetupView {
    flow: Flow,
    /// The app icon for the header's slot, and a larger one for Welcome.
    icon: Option<TextureHandle>,
    big_icon: Option<TextureHandle>,
    exe_bytes: u64,
    /// The step running now and how many came before it.
    step: Option<(Step, usize)>,
    error: Option<String>,
    /// When the page last changed, and whether forward, for the slide.
    navigated: Option<(Instant, bool)>,
    epoch_due: bool,
    /// Why the folder picker failed, shown on the Location page.
    browse_error: Option<String>,
    /// Tab this frame, taken on Welcome to move between its rows.
    tab: bool,
}

impl SetupView {
    /// Setup, offering `default_dir`.
    pub fn install(default_dir: String, exe_bytes: u64) -> Self {
        Self::new(
            Flow::Install {
                page: SetupPage::Welcome,
                selected: 0,
                dir: default_dir,
                start_menu: true,
                desktop: false,
                start_at_login: true,
                launch: true,
            },
            exe_bytes,
        )
    }

    /// Uninstall of the copy in `dir`; `None` when this copy is not installed.
    pub fn uninstall(dir: Option<String>) -> Self {
        let page = if dir.is_some() {
            UninstallPage::Confirm
        } else {
            UninstallPage::NotInstalled
        };
        Self::new(
            Flow::Uninstall {
                page,
                dir: dir.unwrap_or_default(),
                remove_data: false,
            },
            0,
        )
    }

    fn new(flow: Flow, exe_bytes: u64) -> Self {
        Self {
            flow,
            icon: None,
            big_icon: None,
            exe_bytes,
            step: None,
            error: None,
            navigated: None,
            epoch_due: false,
            browse_error: None,
            tab: false,
        }
    }

    pub fn set_icons(&mut self, small: Option<TextureHandle>, large: Option<TextureHandle>) {
        self.icon = small;
        self.big_icon = large;
    }

    /// The install folder as typed, for the folder picker to start in.
    pub fn dir(&self) -> Option<&str> {
        match &self.flow {
            Flow::Install { dir, .. } => Some(dir),
            Flow::Uninstall { .. } => None,
        }
    }

    /// What the folder picker returned: a folder (checked on Next like a
    /// typed one), nothing when cancelled, or why it failed.
    pub fn browsed(&mut self, result: Result<Option<String>, String>) {
        self.browse_error = None;
        match result {
            Ok(Some(chosen)) => {
                if let Flow::Install { dir, .. } = &mut self.flow {
                    *dir = chosen;
                }
            }
            Ok(None) => {}
            Err(message) => self.browse_error = Some(message),
        }
    }

    /// Whether work is running, so the window must not close.
    pub fn busy(&self) -> bool {
        matches!(
            self.flow,
            Flow::Install {
                page: SetupPage::Installing,
                ..
            } | Flow::Uninstall {
                page: UninstallPage::Removing,
                ..
            }
        ) && self.error.is_none()
    }

    pub fn progress(&mut self, progress: Progress) {
        match progress {
            Progress::Step(step) => {
                let done = self.step.map_or(0, |(_, done)| done + 1);
                self.step = Some((step, done));
            }
            Progress::Failed(message) => self.error = Some(message),
            Progress::Finished(_) => match &mut self.flow {
                Flow::Install { page, .. } => {
                    *page = SetupPage::Done;
                    self.navigated = Some((Instant::now(), true));
                }
                Flow::Uninstall { page, .. } => {
                    *page = UninstallPage::Removed;
                    self.navigated = Some((Instant::now(), true));
                }
            },
        }
    }

    /// Draw the window's content and return what the host should do.
    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        // Enter and Esc belong to the footer's actions, so take them before
        // any widget is made: egui would otherwise also read them as a press
        // of the focused checkbox or button. On Welcome, Tab moves between
        // the rows, not egui's focus.
        let welcome = matches!(
            self.flow,
            Flow::Install {
                page: SetupPage::Welcome,
                ..
            }
        );
        let (enter, esc) = ui.input_mut(|i| {
            self.tab = welcome && i.consume_key(Modifiers::NONE, Key::Tab);
            (
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        let mut action = None;
        let can_back = self.can_back();
        let back_pressed = self.header(ui, can_back, &mut action);
        theme::divider(ui);

        let (offset, opacity) = self.navigation(ui.ctx());
        // A new page starts a new motion epoch, so its selection appears in
        // place rather than gliding from the last page's.
        if std::mem::take(&mut self.epoch_due) {
            motion::new_epoch(ui.ctx());
        }
        let body_height = ui.available_height() - theme::FOOTER_HEIGHT - 1.0;
        egui::Frame::new()
            .inner_margin(egui::Margin::same(theme::BODY_MARGIN))
            .show(ui, |ui| {
                ui.set_min_height(body_height - 2.0 * f32::from(theme::BODY_MARGIN));
                let slide = TSTransform::from_translation(egui::vec2(offset, 0.0));
                ui.with_visual_transform(slide, |ui| {
                    ui.multiply_opacity(opacity);
                    self.body(ui, &mut action);
                });
            });

        let slack = (ui.available_height() - theme::FOOTER_HEIGHT - 1.0).max(0.0);
        ui.add_space(slack);
        theme::divider(ui);
        let (primary, secondary) = self.footer(ui);
        if primary || (enter && !self.busy()) {
            self.primary(&mut action);
        } else if secondary || back_pressed || (esc && !self.busy()) {
            self.secondary(&mut action);
        }
        action
    }

    fn can_back(&self) -> bool {
        match &self.flow {
            Flow::Install { page, .. } => page.back().is_some() || self.error.is_some(),
            Flow::Uninstall { .. } => false,
        }
    }

    fn navigation(&self, ctx: &egui::Context) -> (f32, f32) {
        let Some((at, forward)) = self.navigated else {
            return (0.0, 1.0);
        };
        let t = (at.elapsed().as_secs_f32() / NAVIGATE.as_secs_f32()).min(1.0);
        if t < 1.0 {
            ctx.request_repaint();
        }
        timing::navigate_look(t, forward, motion::reduced(ctx))
    }

    fn go(&mut self, to: SetupPage) {
        if let Flow::Install { page, .. } = &mut self.flow {
            let forward = to > *page;
            *page = to;
            self.navigated = Some((Instant::now(), forward));
            self.epoch_due = true;
        }
    }

    /// The header row: the back button or the app icon in the icon slot, the
    /// page title on the search text's column, the step, and Close. Dragging
    /// it moves the window. Returns whether Back was clicked.
    fn header(&self, ui: &mut egui::Ui, can_back: bool, action: &mut Option<Action>) -> bool {
        let mut back = false;
        let response = egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(theme::GUTTER, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_height(28.0);
                    if can_back && !self.busy() {
                        back = theme::back_button(ui).clicked();
                    } else {
                        self.icon(ui, theme::ICON_SLOT);
                    }
                    ui.add_space(theme::ICON_GAP - ui.spacing().item_spacing.x);
                    ui.label(RichText::new(self.title()).text_style(egui::TextStyle::Heading));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if close_button(ui, !self.busy()).clicked() {
                            *action = Some(Action::Close);
                        }
                        if let Some((n, of)) = self.step_number() {
                            ui.add_space(4.0);
                            ui.label(RichText::new(format!("Step {n} of {of}")).small().weak());
                        }
                    });
                });
            })
            .response;
        let drag = ui.interact(response.rect, ui.id().with("drag"), Sense::drag());
        if drag.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        back
    }

    fn icon(&self, ui: &mut egui::Ui, edge: f32) {
        match &self.icon {
            Some(texture) => list::icon(ui, texture, edge),
            None => {
                ui.allocate_exact_size(Vec2::splat(edge), Sense::hover());
            }
        }
    }

    fn title(&self) -> &'static str {
        if self.error.is_some() {
            return match self.flow {
                Flow::Install { .. } => "Setup could not finish",
                Flow::Uninstall { .. } => "Uninstall could not finish",
            };
        }
        match &self.flow {
            Flow::Install { page, .. } => match page {
                SetupPage::Welcome => "smolcast Setup",
                SetupPage::License => "License",
                SetupPage::Location => "Install Location",
                SetupPage::Options => "Options",
                SetupPage::Installing => "Installing",
                SetupPage::Done => "Ready",
            },
            Flow::Uninstall { page, .. } => match page {
                UninstallPage::Confirm | UninstallPage::NotInstalled => "Uninstall smolcast",
                UninstallPage::Removing => "Uninstalling",
                UninstallPage::Removed => "Uninstalled",
            },
        }
    }

    fn step_number(&self) -> Option<(u8, u8)> {
        match &self.flow {
            Flow::Install { page, .. } if self.error.is_none() => page.step(),
            _ => None,
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        if let Some(error) = &self.error {
            let lead = match self.flow {
                Flow::Install { .. } => {
                    "Nothing was lost, and running setup again finishes the job."
                }
                Flow::Uninstall { .. } => {
                    "Some of smolcast is still here. Uninstall it again from Settings > Apps \
                     > Installed apps to finish."
                }
            };
            theme::inset(ui, |ui| {
                ui.add_space(theme::SECTION_GAP);
                ui.label(lead);
                ui.add_space(theme::SECTION_GAP);
                ui.label(RichText::new(error).small().color(theme::ERROR));
            });
            return;
        }
        let exe_bytes = self.exe_bytes;
        let browse_error = self.browse_error.as_deref();
        let tab = self.tab;
        let step = self.step;
        let icon = self.big_icon.clone();
        match &mut self.flow {
            Flow::Install {
                page,
                selected,
                dir,
                start_menu,
                desktop,
                start_at_login,
                launch,
            } => match page {
                SetupPage::Welcome => welcome(ui, icon.as_ref(), selected, tab, action),
                SetupPage::License => license(ui),
                SetupPage::Location => location(ui, dir, exe_bytes, browse_error, action),
                SetupPage::Options => options(ui, start_menu, desktop, start_at_login),
                SetupPage::Installing => working(ui, step, INSTALL_STEPS),
                SetupPage::Done => done(ui, launch),
            },
            Flow::Uninstall {
                page,
                dir,
                remove_data,
            } => match page {
                UninstallPage::Confirm => confirm_uninstall(ui, dir, remove_data),
                UninstallPage::Removing => working(ui, step, 1.0),
                UninstallPage::Removed => removed(ui),
                UninstallPage::NotInstalled => not_installed(ui),
            },
        }
    }

    /// The footer: where you are on the left, the actions on the right.
    /// Returns whether the main and the second action were clicked.
    fn footer(&self, ui: &mut egui::Ui) -> (bool, bool) {
        let (primary, secondary) = self.actions();
        let mut clicked = (false, false);
        ui.horizontal(|ui| {
            ui.set_height(theme::FOOTER_HEIGHT);
            ui.add_space(f32::from(theme::GUTTER) - ui.spacing().item_spacing.x);
            ui.label(RichText::new("smolcast").small());
            ui.label(
                RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                    .small()
                    .weak(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(f32::from(theme::GUTTER) - ui.spacing().item_spacing.x);
                if self.busy() {
                    theme::action_busy(ui, "Working…");
                    return;
                }
                if let Some(label) = primary {
                    clicked.0 = footer_action(ui, label, &["Enter"]).clicked();
                }
                if let Some(label) = secondary {
                    ui.add_space(6.0);
                    clicked.1 = footer_action(ui, label, &["Esc"]).clicked();
                }
            });
        });
        clicked
    }

    /// The labels of the Enter and Esc actions on this page.
    fn actions(&self) -> (Option<&'static str>, Option<&'static str>) {
        if self.error.is_some() {
            return match self.flow {
                Flow::Install { .. } => (Some("Try Again"), Some("Back")),
                Flow::Uninstall { .. } => (Some("Close"), None),
            };
        }
        match &self.flow {
            Flow::Install { page, selected, .. } => match page {
                SetupPage::Welcome if *selected == 0 => (Some("Continue"), Some("Cancel")),
                SetupPage::Welcome => (Some("Run smolcast"), Some("Cancel")),
                SetupPage::License | SetupPage::Location => (Some("Next"), Some("Back")),
                SetupPage::Options => (Some("Install"), Some("Back")),
                SetupPage::Installing => (None, None),
                SetupPage::Done => (Some("Done"), None),
            },
            Flow::Uninstall { page, .. } => match page {
                UninstallPage::Confirm => (Some("Uninstall"), Some("Cancel")),
                UninstallPage::Removing => (None, None),
                UninstallPage::Removed => (Some("Done"), None),
                UninstallPage::NotInstalled => (Some("Close"), None),
            },
        }
    }

    /// Enter, or a click on the main action.
    fn primary(&mut self, action: &mut Option<Action>) {
        if self.error.is_some() {
            match &self.flow {
                Flow::Install { .. } => {
                    self.error = None;
                    self.step = None;
                    *action = self.install_action();
                }
                Flow::Uninstall { .. } => *action = Some(Action::Close),
            }
            return;
        }
        let mut install = false;
        let next = match &mut self.flow {
            Flow::Install {
                page,
                selected,
                dir,
                launch,
                ..
            } => match page {
                SetupPage::Welcome if *selected == 1 => {
                    *action = Some(Action::KeepPortable);
                    None
                }
                SetupPage::Location => match setup::check_install_dir(dir) {
                    Ok(checked) => {
                        *dir = checked;
                        page.next()
                    }
                    // The problem already shows under the field.
                    Err(_) => None,
                },
                SetupPage::Options => {
                    install = true;
                    page.next()
                }
                SetupPage::Done => {
                    *action = Some(Action::Finish { launch: *launch });
                    None
                }
                SetupPage::Installing => None,
                SetupPage::Welcome | SetupPage::License => page.next(),
            },
            Flow::Uninstall {
                page, remove_data, ..
            } => {
                match page {
                    UninstallPage::Confirm => {
                        *action = Some(Action::Uninstall {
                            remove_data: *remove_data,
                        });
                        *page = UninstallPage::Removing;
                        self.step = None;
                        self.navigated = Some((Instant::now(), true));
                    }
                    UninstallPage::Removed => *action = Some(Action::Finish { launch: false }),
                    UninstallPage::NotInstalled => *action = Some(Action::Close),
                    UninstallPage::Removing => {}
                }
                None
            }
        };
        if install {
            self.step = None;
            *action = self.install_action();
        }
        if let Some(next) = next {
            self.go(next);
        }
    }

    /// Esc, Back, or a click on the second action.
    fn secondary(&mut self, action: &mut Option<Action>) {
        if self.error.is_some() {
            match &self.flow {
                Flow::Install { .. } => {
                    self.error = None;
                    self.go(SetupPage::Options);
                }
                Flow::Uninstall { .. } => *action = Some(Action::Close),
            }
            return;
        }
        match &self.flow {
            Flow::Install { page, .. } => match page.back() {
                Some(previous) => self.go(previous),
                None if *page == SetupPage::Welcome => *action = Some(Action::Close),
                None => {}
            },
            Flow::Uninstall { page, .. } => {
                if matches!(page, UninstallPage::Confirm | UninstallPage::NotInstalled) {
                    *action = Some(Action::Close);
                }
            }
        }
    }

    fn install_action(&self) -> Option<Action> {
        match &self.flow {
            Flow::Install {
                dir,
                start_menu,
                desktop,
                start_at_login,
                ..
            } => Some(Action::Install(InstallChoices {
                dir: dir.clone(),
                start_menu: *start_menu,
                desktop: *desktop,
                start_at_login: *start_at_login,
            })),
            Flow::Uninstall { .. } => None,
        }
    }
}

/// A large heading, as the About page's name.
fn heading(ui: &mut egui::Ui, text: &str) {
    let size = egui::TextStyle::Heading.resolve(ui.style()).size;
    ui.label(
        RichText::new(text)
            .font(FontId::proportional((size * 1.4).round()))
            .strong(),
    );
}

fn lead(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).weak());
}

fn welcome(
    ui: &mut egui::Ui,
    icon: Option<&TextureHandle>,
    selected: &mut usize,
    tab: bool,
    action: &mut Option<Action>,
) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        ui.horizontal(|ui| {
            if let Some(icon) = icon {
                list::icon(ui, icon, 48.0);
                ui.add_space(6.0);
            }
            ui.vertical(|ui| {
                heading(ui, "Welcome to smolcast");
                lead(ui, "A small, fully native command palette for Windows.");
            });
        });
        ui.add_space(2.0 * theme::SECTION_GAP);
        ui.label(
            "Installing gives smolcast a home in your user folder: it opens from Start, \
             keeps starting when you sign in, and can be removed from Settings like any \
             other app. It takes a few seconds and needs no admin rights.",
        );
        ui.add_space(2.0 * theme::SECTION_GAP);
    });

    let (down, up) = ui.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
        )
    });
    if tab {
        *selected = (*selected + 1) % ROWS;
    }
    if down {
        *selected = (*selected + 1).min(ROWS - 1);
    }
    if up {
        *selected = selected.saturating_sub(1);
    }
    let rows = [
        (
            "Install smolcast",
            "Recommended",
            theme::Glyph::new('\u{E896}', "⬇"),
        ),
        (
            "Run without installing",
            "Portable",
            theme::Glyph::new('\u{E8B7}', "📁"),
        ),
    ];
    for (i, (name, trailing, glyph)) in rows.into_iter().enumerate() {
        let state = if i == *selected {
            RowState::Selected
        } else {
            RowState::Rest
        };
        let response = list::row(
            ui,
            state,
            name,
            |ui| {
                theme::glyph(ui, glyph, theme::ICON_SLOT);
            },
            |ui| {
                ui.label(RichText::new(trailing).weak());
            },
        );
        if response.hovered() && ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
            *selected = i;
        }
        if response.clicked() {
            *selected = i;
            if i == 1 {
                *action = Some(Action::KeepPortable);
            }
        }
    }
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        ui.label(
            RichText::new(if *selected == 0 {
                "Copies smolcast.exe and adds it to Start and Installed apps."
            } else {
                "Runs from this folder and leaves a smolcast.portable file beside it, so \
                 this page does not come back."
            })
            .small()
            .weak(),
        );
    });
}

fn license(ui: &mut egui::Ui) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        ui.label("smolcast is free and open source, under the MIT License.");
        ui.add_space(theme::SECTION_GAP);
        egui::Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .corner_radius(8)
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .max_height(LICENSE_HEIGHT)
                    .show(ui, |ui| {
                        ui.label(RichText::new(LICENSE.trim()).small());
                    });
            });
    });
}

fn location(
    ui: &mut egui::Ui,
    dir: &mut String,
    exe_bytes: u64,
    browse_error: Option<&str>,
    action: &mut Option<Action>,
) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        ui.label("smolcast will be installed in this folder:");
        ui.add_space(theme::SECTION_GAP);
        ui.horizontal(|ui| {
            let browse_width = 84.0;
            let field = egui::TextEdit::singleline(dir)
                .desired_width(ui.available_width() - browse_width - ui.spacing().item_spacing.x)
                .margin(egui::Margin::symmetric(8, 5));
            let response = ui.add(field);
            if !ui.memory(|m| m.focused().is_some()) {
                response.request_focus();
            }
            if ui
                .add_sized(Vec2::new(browse_width, 26.0), egui::Button::new("Browse…"))
                .clicked()
            {
                *action = Some(Action::Browse);
            }
        });
        ui.add_space(4.0);
        if let Some(error) = browse_error {
            ui.label(RichText::new(error).small().color(theme::WARNING));
        }
        match setup::check_install_dir(dir) {
            Err(FolderProblem::Empty) | Ok(_) => {}
            Err(problem) => {
                ui.label(
                    RichText::new(problem.to_string())
                        .small()
                        .color(theme::WARNING),
                );
            }
        }
        if let Ok(checked) = setup::check_install_dir(dir)
            && Path::new(&checked).join(setup::EXE_NAME).exists()
        {
            ui.label(
                RichText::new(
                    "smolcast is already here. Setup replaces it and keeps your settings.",
                )
                .small()
                .weak(),
            );
        }
        ui.add_space(2.0 * theme::SECTION_GAP);
        ui.label(
            RichText::new(
                "A folder in your user profile needs no admin rights. Updates install \
                 wherever smolcast is, so you can move it later.",
            )
            .small()
            .weak(),
        );
        ui.add_space(theme::SECTION_GAP);
        ui.label(
            RichText::new(format!("Space required: {}", setup::megabytes(exe_bytes)))
                .small()
                .weak(),
        );
    });
}

fn options(
    ui: &mut egui::Ui,
    start_menu: &mut bool,
    desktop: &mut bool,
    start_at_login: &mut bool,
) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        theme::section_label(ui, "Shortcuts");
        ui.add_space(2.0);
        ui.checkbox(start_menu, "Add smolcast to the Start menu");
        ui.add_space(2.0);
        ui.checkbox(desktop, "Add a desktop shortcut");
        ui.add_space(2.0 * theme::SECTION_GAP);
        theme::section_label(ui, "Startup");
        ui.add_space(2.0);
        ui.checkbox(start_at_login, "Start smolcast when you sign in");
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(
                RichText::new("It waits in the tray until you press")
                    .small()
                    .weak(),
            );
            for key in ["Ctrl", "Alt", "Space"] {
                theme::key_cap(ui, key);
            }
            ui.label(
                RichText::new("and uses no CPU while hidden.")
                    .small()
                    .weak(),
            );
        });
        ui.add_space(2.0 * theme::SECTION_GAP);
        ui.label(
            RichText::new("You can change all of these later in smolcast's settings.")
                .small()
                .weak(),
        );
    });
}

/// The progress page: the running step with its spinner, over a bar.
fn working(ui: &mut egui::Ui, step: Option<(Step, usize)>, steps: f32) {
    theme::inset(ui, |ui| {
        ui.add_space(3.0 * theme::SECTION_GAP);
        let label = step.map_or("Starting…", |(step, _)| step.label());
        theme::busy(ui, label);
        ui.add_space(theme::SECTION_GAP);
        let done = step.map_or(0.0, |(_, done)| done as f32 + 0.5);
        progress_bar(ui, (done / steps).clamp(0.0, 1.0));
    });
}

/// A thin rounded bar in the text color on a control-filled track: color
/// stays for status (DESIGN.md), so progress is drawn in ink, not accent.
fn progress_bar(ui: &mut egui::Ui, fraction: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3, ui.visuals().extreme_bg_color);
    let shown = ui
        .ctx()
        .animate_value_with_time(ui.id().with("progress"), fraction, 0.15);
    let mut fill = rect;
    fill.set_width(rect.width() * shown);
    painter.rect_filled(fill, 3, ui.visuals().text_color().gamma_multiply(0.7));
}

fn done(ui: &mut egui::Ui, launch: &mut bool) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        heading(ui, "smolcast is installed");
        ui.add_space(2.0 * theme::SECTION_GAP);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label("Press");
            for key in ["Ctrl", "Alt", "Space"] {
                theme::key_cap(ui, key);
            }
            ui.label("anywhere to open it.");
        });
        ui.add_space(theme::SECTION_GAP);
        lead(
            ui,
            "Find it in Start, and remove it from Settings > Apps > Installed apps.",
        );
        ui.add_space(3.0 * theme::SECTION_GAP);
        ui.checkbox(launch, "Open smolcast now");
    });
}

fn confirm_uninstall(ui: &mut egui::Ui, dir: &str, remove_data: &mut bool) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        heading(ui, "Uninstall smolcast?");
        ui.add_space(2.0 * theme::SECTION_GAP);
        ui.label(format!(
            "This removes smolcast from {dir}, with its shortcuts and its sign-in entry. \
             If smolcast is running, it closes first."
        ));
        ui.add_space(2.0 * theme::SECTION_GAP);
        ui.checkbox(
            remove_data,
            "Also delete my settings, snippets and clipboard history",
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("Leave this off to keep them for the next time you install smolcast.")
                .small()
                .weak(),
        );
    });
}

fn removed(ui: &mut egui::Ui) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        heading(ui, "smolcast is uninstalled");
        ui.add_space(2.0 * theme::SECTION_GAP);
        lead(
            ui,
            "smolcast.exe is deleted when this window closes. Thanks for giving it a try.",
        );
    });
}

fn not_installed(ui: &mut egui::Ui) {
    theme::inset(ui, |ui| {
        ui.add_space(theme::SECTION_GAP);
        heading(ui, "This copy isn't installed");
        ui.add_space(2.0 * theme::SECTION_GAP);
        lead(
            ui,
            "Uninstall works from the installed copy, through Settings > Apps > Installed \
             apps. A portable copy needs no uninstall: quit it from the tray and delete it.",
        );
    });
}

/// A footer action: its label and key caps, clickable as one, with the row
/// hover fill fading in behind it. For the footer's right-to-left layout.
fn footer_action(ui: &mut egui::Ui, label: &str, keys: &[&str]) -> egui::Response {
    // Reserve the fill's place under the label, then fill it once the
    // label's rect is known.
    let fill = ui.painter().add(egui::Shape::Noop);
    let inner = ui.scope(|ui| theme::action_hint(ui, label, keys));
    let rect = inner.response.rect.expand2(Vec2::new(6.0, 4.0));
    let response = ui.interact(rect, ui.id().with(label), Sense::click());
    let hover = motion::hover(ui, response.id, response.hovered());
    if hover > 0.0 {
        ui.painter().set(
            fill,
            egui::Shape::rect_filled(rect, 6, theme::hover_fill(ui).gamma_multiply(hover)),
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A painted × in a 28-point rounded square, like the back button.
fn close_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(28.0), sense);
    let visuals = ui.style().interact(&response);
    if response.hovered() && enabled {
        ui.painter().rect_filled(rect, 6, visuals.bg_fill);
    }
    let color = if enabled {
        visuals.fg_stroke.color
    } else {
        ui.visuals().weak_text_color()
    };
    let stroke = egui::Stroke::new(1.5, color);
    let c = rect.center();
    let d = 4.5;
    ui.painter()
        .line_segment([c + Vec2::new(-d, -d), c + Vec2::new(d, d)], stroke);
    ui.painter()
        .line_segment([c + Vec2::new(-d, d), c + Vec2::new(d, -d)], stroke);
    response
}
