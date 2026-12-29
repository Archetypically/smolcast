//! The window setup and uninstall run in (plan §16): an `eframe::App` of its
//! own, created before the palette's (setup) or instead of it (uninstall).
//! winit allows one event loop per process, so the palette never shares this
//! process: setup ends by starting the build that should run, which waits
//! for this one to exit (as the updater's relaunch does, §13).
//!
//! The window is the palette's shape and size, frameless, with Mica and
//! rounded corners where the palette has them, and it shows in the taskbar
//! like any installer.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use egui::{Context, ViewportCommand};

use crate::app::setup_view::{Action, Progress, SetupView};
use crate::app::{eframe_host, list, motion, theme};
use crate::core::config::{self, ColorTheme, TextSize};
use crate::win::icon::IconRgba;
use crate::win::persistence::StatePaths;
use crate::win::placement::PaletteWindow;
use crate::win::shell::{self, ComApartment};
use crate::win::{appearance, file_dialog, setup};

/// What the process does once the window has closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Start this exe in this one's place.
    Start(PathBuf),
    /// Uninstalled: delete this exe once the process exits, then the folder
    /// setup created, if any, when it is empty.
    RemoveSelf(Option<PathBuf>),
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
}

/// Show the setup or uninstall window until it closes.
pub fn run(mode: Mode, paths: StatePaths) -> Result<Outcome, String> {
    let (small, large) = {
        let exe = std::env::current_exe()
            .map(|exe| exe.to_string_lossy().into_owned())
            .unwrap_or_default();
        let _com = ComApartment::enter().ok();
        (
            shell::extract_icon(&exe, 44).ok(),
            shell::extract_icon(&exe, 96).ok(),
        )
    };
    let mica = appearance::mica_available();
    let title = match mode {
        Mode::Install => "smolcast Setup",
        Mode::Uninstall => "Uninstall smolcast",
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(title)
        .with_app_id("smolcast")
        .with_inner_size(theme::window_size(config::PaletteSize::Medium))
        .with_decorations(false)
        .with_resizable(false)
        .with_maximize_button(false)
        .with_transparent(mica);
    if let Some(icon) = &large {
        viewport = viewport.with_icon(icon_data(icon));
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport,
        centered: true,
        ..Default::default()
    };

    let outcome = Arc::new(Mutex::new(Outcome::Quit));
    let shared = outcome.clone();
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            Ok(Box::new(SetupApp::new(
                cc, mode, paths, mica, shared, small, large,
            )))
        }),
    )
    .map_err(|e| e.to_string())?;
    let outcome = outcome.lock().map(|o| o.clone()).unwrap_or(Outcome::Quit);
    Ok(outcome)
}

/// The window icon wants straight alpha; the shell gives premultiplied.
fn icon_data(icon: &IconRgba) -> egui::IconData {
    let rgba = icon
        .rgba_premultiplied
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| {
            let a = px[3];
            let straight = |c: u8| {
                if a == 0 {
                    0
                } else {
                    ((u16::from(c) * 255 + u16::from(a) / 2) / u16::from(a)).min(255) as u8
                }
            };
            [straight(px[0]), straight(px[1]), straight(px[2]), a]
        })
        .collect();
    egui::IconData {
        rgba,
        width: icon.width,
        height: icon.height,
    }
}

struct SetupApp {
    view: SetupView,
    mode: Mode,
    paths: StatePaths,
    mica: bool,
    /// The configured theme and its Mica opacity, for the panel fill.
    colors: (ColorTheme, Option<u8>),
    window: Option<PaletteWindow>,
    frame_theme: Option<egui::Theme>,
    outcome: Arc<Mutex<Outcome>>,
    /// The running install or uninstall.
    work: Option<Receiver<Progress>>,
    /// The installed exe, once install has finished.
    installed: Option<PathBuf>,
    browse: Option<Receiver<Result<Option<String>, String>>>,
}

impl SetupApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        mode: Mode,
        paths: StatePaths,
        mica: bool,
        outcome: Arc<Mutex<Outcome>>,
        small: Option<IconRgba>,
        large: Option<IconRgba>,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        // A config already there (setup asked for again) sets the colors.
        let settings = config::load(&paths.config)
            .map(|file| file.settings)
            .unwrap_or_default();
        eframe_host::install_fonts(ctx, &settings.font);
        let reduced = settings
            .reduce_motion
            .reduced(appearance::animations_enabled());
        theme::install(
            ctx,
            theme::Look {
                text: TextSize::Medium,
                reduced_motion: reduced,
                high_contrast: appearance::high_contrast(),
                appearance: settings.appearance,
                theme: settings.theme,
            },
        );
        motion::set_reduced(ctx, reduced);
        ctx.options_mut(|o| o.zoom_with_keyboard = false);

        let window = PaletteWindow::from_handle(cc);
        if let Some(window) = &window {
            appearance::style_window(window, mica);
        }
        let mut view = match mode {
            Mode::Install => SetupView::install(setup::default_dir(), setup::exe_size()),
            Mode::Uninstall => SetupView::uninstall(
                setup::is_installed_copy()
                    .then(setup::installed_location)
                    .flatten(),
            ),
        };
        let texture = |name: &str, icon: &Option<IconRgba>| {
            icon.as_ref()
                .map(|icon| list::icon_texture(ctx, name, icon))
        };
        view.set_icons(
            texture("setup-icon-small", &small),
            texture("setup-icon", &large),
        );
        Self {
            view,
            mode,
            paths,
            mica,
            colors: (settings.theme, settings.mica_opacity),
            window,
            frame_theme: None,
            outcome,
            work: None,
            installed: None,
            browse: None,
        }
    }

    /// Fade the content out, then close (see `ui`), with `outcome`.
    fn finish(&mut self, outcome: Outcome) {
        self.set_outcome(outcome);
        self.view.close();
    }

    fn poll(&mut self) {
        while let Some(progress) = self.work.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match &progress {
                Progress::Step(_) => {}
                Progress::Failed(_) => self.work = None,
                Progress::Finished(path) => {
                    self.work = None;
                    match self.mode {
                        Mode::Install => self.installed.clone_from(path),
                        // Once uninstall has removed the rest, however the
                        // window then closes (Done, Alt+F4, the taskbar), the
                        // exe goes too.
                        Mode::Uninstall => self.set_outcome(Outcome::RemoveSelf(path.clone())),
                    }
                }
            }
            self.view.progress(progress);
        }
        if let Some(result) = self.browse.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.browse = None;
            self.view.browsed(result);
        }
    }

    fn set_outcome(&self, outcome: Outcome) {
        if let Ok(mut slot) = self.outcome.lock() {
            *slot = outcome;
        }
    }

    fn act(&mut self, ctx: &Context, action: Action) {
        match action {
            Action::Install(choices) => {
                let (tx, rx) = mpsc::channel();
                let paths = self.paths.clone();
                let ctx = ctx.clone();
                self.work = Some(rx);
                let spawned = std::thread::Builder::new()
                    .name("smolcast-setup".into())
                    .spawn(move || {
                        let send = |progress| {
                            let _ = tx.send(progress);
                            ctx.request_repaint();
                        };
                        let result = setup::install(&choices, &paths, |step| {
                            send(Progress::Step(step));
                        });
                        send(match result {
                            Ok(exe) => Progress::Finished(Some(exe)),
                            Err(message) => Progress::Failed(message),
                        });
                    });
                if let Err(e) = spawned {
                    self.work = None;
                    self.view
                        .progress(Progress::Failed(format!("Could not start setup: {e}")));
                }
            }
            Action::Uninstall { remove_data } => {
                let (tx, rx) = mpsc::channel();
                let paths = self.paths.clone();
                let ctx = ctx.clone();
                self.work = Some(rx);
                let spawned = std::thread::Builder::new()
                    .name("smolcast-uninstall".into())
                    .spawn(move || {
                        let send = |progress| {
                            let _ = tx.send(progress);
                            ctx.request_repaint();
                        };
                        match setup::uninstall(&paths, remove_data, |step| {
                            send(Progress::Step(step));
                        }) {
                            Ok(created) => send(Progress::Finished(created)),
                            Err(message) => send(Progress::Failed(message)),
                        }
                    });
                if let Err(e) = spawned {
                    self.work = None;
                    self.view
                        .progress(Progress::Failed(format!("Could not start uninstall: {e}")));
                }
            }
            Action::KeepPortable => {
                setup::keep_portable();
                match std::env::current_exe() {
                    Ok(exe) => self.finish(Outcome::Start(exe)),
                    Err(_) => self.finish(Outcome::Quit),
                }
            }
            Action::Browse => {
                if self.browse.is_some() {
                    return;
                }
                let (tx, rx) = mpsc::channel();
                let owner = self.window.as_ref().map(PaletteWindow::raw);
                let start = self.view.dir().unwrap_or_default().to_owned();
                let ctx = ctx.clone();
                let spawned = std::thread::Builder::new()
                    .name("smolcast-folder-dialog".into())
                    .spawn(move || {
                        let result =
                            std::panic::catch_unwind(|| file_dialog::pick_folder(owner, &start))
                                .unwrap_or_else(|_| Err("The folder dialog failed.".to_owned()));
                        let _ = tx.send(result);
                        ctx.request_repaint();
                    });
                if spawned.is_ok() {
                    self.browse = Some(rx);
                }
            }
            Action::Finish { launch } => {
                match self.mode {
                    // The outcome was set when uninstall finished.
                    Mode::Uninstall => self.view.close(),
                    Mode::Install => {
                        let outcome = self
                            .installed
                            .clone()
                            .filter(|_| launch)
                            .map_or(Outcome::Quit, Outcome::Start);
                        self.finish(outcome);
                    }
                }
            }
            // After uninstall the outcome is already RemoveSelf; otherwise
            // it stays Quit.
            Action::Close => self.view.close(),
        }
    }
}

impl eframe::App for SetupApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        // No closing halfway through: Alt+F4 waits for the step to end.
        if ctx.input(|i| i.viewport().close_requested()) && self.view.busy() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        let theme = ctx.theme();
        if self.frame_theme != Some(theme)
            && let Some(window) = &self.window
        {
            appearance::set_dark(window, theme == egui::Theme::Dark);
            self.frame_theme = Some(theme);
        }
        let fill = if self.mica {
            theme::mica_fill(ui, self.colors.0, self.colors.1)
        } else {
            ui.visuals().panel_fill
        };
        let action = egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(fill))
            .show(ui, |ui| self.view.ui(ui))
            .inner;
        if let Some(action) = action {
            self.act(&ctx, action);
        }
        if self.view.closed() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.work.is_some() || self.browse.is_some() {
            // Results arrive with a repaint request; this keeps the spinner
            // turning between them.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.mica {
            [0.0; 4]
        } else {
            visuals.panel_fill.to_normalized_gamma_f32()
        }
    }
}
