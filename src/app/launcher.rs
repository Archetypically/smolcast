//! Launcher state (plan §6): the current index, ranking, selection, bounded
//! icon textures, scan scheduling, and launch/usage bookkeeping.
//!
//! Backend-neutral like `model`: it never starts threads. It raises requests
//! (`take_*`) that the host executes and consumes the resulting `AppEvent`s.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Key, Modifiers, Pos2, Rect, RichText, Sense, TextureHandle, Vec2};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;

use std::collections::BTreeMap;

use crate::core::app_index::{
    AppId, Command, IndexedApp, InstalledAppOption, LaunchSpec, SystemAction, builtin_commands,
    installed_app_options, quicklink_entries, script_entries,
};
use crate::core::calc::{self, Answer};
use crate::core::config::{PaletteSize, QuicklinkConfig, ScriptConfig, SearchEngine};
use crate::core::favorites::{Favorites, MAX_FAVORITES};
use crate::core::hidden::Hidden;
use crate::core::list_cursor::{self, ListCursor};
use crate::core::matcher::{Ranked, rank};
use crate::core::quicklink;
use crate::core::request_cache::RequestCache;
use crate::core::usage::Usage;
use crate::core::web;
use crate::win::icon::IconRgba;
use crate::win::package;
use crate::win::persistence::{Stored, unix_ms_now};
use crate::win::shell::{BrokenShortcut, LaunchError, ScanOutcome};

use super::notice::{Notice, NoticeStore, Severity, op};
use super::theme::Glyph;
use super::{list, theme};

/// A summon rescans only when the last completed scan is older than this (§1.4).
const RESCAN_AFTER: Duration = Duration::from_secs(5 * 60);
/// Application icon textures kept alive (§6.4).
const ICON_CACHE_CAP: usize = 128;
/// Result rows shown at once in a medium palette.
const MEDIUM_ROWS: usize = 7;
/// Row icon edge in points.
const ICON_POINTS: f32 = theme::ICON_SLOT;
/// The search glyph: the Search Files command and the file fallback row.
const GLYPH_SEARCH: Glyph = Glyph::new('\u{E721}', "🔍");
const GLYPH_GLOBE: Glyph = Glyph::new('\u{E774}', "🌐");

/// A row below the ranked entries that hands the query to something else.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Fallback {
    /// Search the web for it.
    Web(String),
    /// Search file names for it (§6.6).
    Files(String),
}

/// A launch the host should start.
pub struct LaunchRequest {
    /// Matches the launch's result to this request (`launch_seq`).
    pub seq: u64,
    pub app_id: AppId,
    pub spec: LaunchSpec,
    /// Run it as administrator, behind Windows' own prompt (§6.7).
    pub elevated: bool,
}

/// An icon the host should extract.
pub struct IconRequest {
    pub app_id: AppId,
    pub icon_key: String,
    pub size: u32,
}

/// One card in the root card area above Favorites/Suggestions (§17, §18).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootCard {
    Command(Command),
    Ticker(String),
}

/// The launcher's state loaded from disk at startup.
pub struct LauncherStores {
    pub usage: Stored<Usage>,
    pub favorites: Stored<Favorites>,
    pub hidden: Stored<Hidden>,
}

pub struct Launcher {
    apps: Vec<IndexedApp>,
    usage: Usage,
    usage_generation: u64,

    /// True once any scan delivered apps; before that only commands and
    /// scripts are listed.
    indexed: bool,
    /// Latest scan result; `apps` is this plus commands, scripts and
    /// quicklinks.
    scanned: Vec<IndexedApp>,
    /// Deduplicated, sorted installed `.exe` apps for Settings > Clipboard.
    installed_options: Vec<InstalledAppOption>,
    scripts: Vec<IndexedApp>,
    quicklinks: Vec<IndexedApp>,
    ranked: Vec<Ranked>,
    /// Query the current `ranked` was computed for; `None` forces a re-rank.
    ranked_for: Option<String>,
    cursor: ListCursor,

    generation: u64,
    scan_active: bool,
    rescan_queued: bool,
    last_scan_finished: Option<Instant>,
    /// Broken Start Menu shortcuts from the last scan, offered for removal.
    broken: Vec<BrokenShortcut>,
    /// The broken set the user chose to ignore; the offer returns when the
    /// set changes.
    ignored_broken: Vec<PathBuf>,
    recycle_request: Option<Vec<PathBuf>>,
    recycling: bool,

    scan_request: Option<u64>,
    launch_request: Option<LaunchRequest>,
    /// Numbers launch requests, so a late result from an earlier summon's
    /// launch of the same app is not taken for this one.
    launch_seq: u64,
    /// The launch the palette waits on: its request number, the app, and
    /// since when.
    launch_pending: Option<(u64, AppId, Instant)>,
    open_command: Option<Command>,
    icon_requests: Vec<IconRequest>,
    usage_snapshot: Option<(u64, Vec<u8>)>,
    /// Pinned entries, listed first under "Favorites" on an empty query.
    favorites: Favorites,
    /// False when the file on disk could not be read: changes stay in
    /// memory rather than replace it (`persistence::Stored`).
    usage_writable: bool,
    favorites_writable: bool,
    /// The favorites document to save after a change.
    favorites_snapshot: Option<Vec<u8>>,
    /// How many of `ranked`'s leading entries are favorites (empty query
    /// only; 0 while searching).
    favorite_rows: usize,
    /// Entries left out of the root list, listed by the Hidden Entries view.
    hidden: Hidden,
    hidden_writable: bool,
    /// The hidden-entries document to save after a change.
    hidden_snapshot: Option<Vec<u8>>,
    /// Selection and scroll in the Hidden Entries view, and the query
    /// they are for.
    hidden_cursor: ListCursor,
    hidden_query: String,
    /// A notice for the model to show (favorites full, an entry hidden).
    notice: Option<Notice>,
    icons: RequestCache<AppId, TextureHandle>,
    /// Result rows shown at once, from the palette size.
    rows: usize,
    /// The calculator's answer for the query; when present it is row 0,
    /// above the ranked apps.
    answer: Option<Answer>,
    /// Cards over the empty root list (weather and/or stock tickers, up to
    /// `MAX_CARDS`; §17, §18). Row 0 of an empty query selects among them.
    cards: Vec<RootCard>,
    /// Which card in `cards` is highlighted when row 0 is selected.
    card_index: usize,
    /// The query is empty, so favorites and the cards show.
    query_empty: bool,
    /// Select the first entry once the list is ranked: a summon or a new
    /// query. The card above it waits for Up, so Enter still does what it
    /// did before there was a card.
    select_first: bool,
    /// The answer the user chose; the model pastes it.
    paste_answer: Option<String>,
    /// The web search fallback's engine, and the template for a custom one.
    search_engine: SearchEngine,
    custom_search_url: String,
    /// Rows after the ranked entries: a web search and a file search for
    /// any query (decision 022).
    fallbacks: Vec<Fallback>,
    /// A search URL the user chose; the model opens it in the browser.
    open_url: Option<String>,
    /// A file search the user chose; the model opens the Files view on it.
    open_files: Option<String>,
    /// The quicklink typed as a keyword (`gh rust`): its index in `apps`
    /// and the query after it. It leads the ranked entries.
    keyword_query: Option<(usize, String)>,
    /// A new root query for the model to put in the search field.
    set_query: Option<String>,
    /// The system action waiting for a second Enter (`SystemAction::confirms`).
    confirming: Option<AppId>,
}

impl Launcher {
    /// Starts with the persisted usage and requests the startup scan.
    pub fn new(
        stores: LauncherStores,
        scripts: &BTreeMap<String, ScriptConfig>,
        quicklinks: &BTreeMap<String, QuicklinkConfig>,
    ) -> Self {
        let scripts = script_entries(scripts);
        let quicklinks = quicklink_entries(quicklinks);
        let LauncherStores {
            usage,
            favorites,
            hidden,
        } = stores;
        let mut launcher = Self {
            apps: Vec::new(),
            usage_writable: usage.writable,
            favorites_writable: favorites.writable,
            favorites: favorites.value,
            favorites_snapshot: None,
            favorite_rows: 0,
            hidden_writable: hidden.writable,
            hidden: hidden.value,
            hidden_snapshot: None,
            hidden_cursor: ListCursor::default(),
            hidden_query: String::new(),
            notice: None,
            indexed: false,
            scanned: Vec::new(),
            installed_options: Vec::new(),
            scripts,
            quicklinks,
            usage: usage.value,
            usage_generation: 0,
            ranked: Vec::new(),
            ranked_for: None,
            cursor: ListCursor::default(),
            generation: 0,
            scan_active: false,
            rescan_queued: false,
            last_scan_finished: None,
            broken: Vec::new(),
            ignored_broken: Vec::new(),
            recycle_request: None,
            recycling: false,
            scan_request: None,
            launch_request: None,
            launch_seq: 0,
            launch_pending: None,
            open_command: None,
            icon_requests: Vec::new(),
            usage_snapshot: None,
            icons: RequestCache::new(ICON_CACHE_CAP),
            rows: MEDIUM_ROWS,
            answer: None,
            cards: Vec::new(),
            card_index: 0,
            query_empty: true,
            select_first: true,
            paste_answer: None,
            search_engine: SearchEngine::default(),
            custom_search_url: web::DEFAULT_SEARCH_URL.to_owned(),
            fallbacks: Vec::new(),
            open_url: None,
            open_files: None,
            keyword_query: None,
            set_query: None,
            confirming: None,
        };
        // No scan has run yet, so the list is just commands, scripts and
        // quicklinks.
        launcher.rebuild();
        launcher.request_scan();
        launcher
    }

    // ---- scheduling -----------------------------------------------------------

    /// Tray Refresh and startup. At most one scan runs; a request during a scan
    /// queues exactly one follow-up.
    pub fn request_scan(&mut self) {
        if self.scan_active {
            self.rescan_queued = true;
            return;
        }
        self.generation += 1;
        self.scan_active = true;
        self.scan_request = Some(self.generation);
    }

    /// Summon rescans only a stale index; no periodic hidden wake exists (§1.4).
    /// A launch still pending from the last summon no longer blocks Enter, and
    /// its late result does not hide this one.
    pub fn on_summon(&mut self) {
        self.launch_pending = None;
        if !self.scan_active
            && self
                .last_scan_finished
                .is_some_and(|t| t.elapsed() > RESCAN_AFTER)
        {
            self.request_scan();
        }
    }

    /// The host could not start the scan thread.
    pub fn scan_start_failed(&mut self, generation: u64, notices: &mut NoticeStore, e: &str) {
        if generation == self.generation {
            self.scan_active = false;
            self.last_scan_finished = Some(Instant::now());
        }
        notices.push(Notice::new(
            Severity::Warning,
            op::LAUNCHER,
            format!("Could not start the app scan: {e}"),
        ));
    }

    pub fn on_index_ready(
        &mut self,
        generation: u64,
        result: Result<ScanOutcome, LaunchError>,
        notices: &mut NoticeStore,
    ) {
        // Only the newest issued scan may replace the index.
        if generation != self.generation {
            return;
        }
        self.scan_active = false;
        // Re-rank even on failure: the web fallback waits on the first scan.
        self.ranked_for = None;
        self.last_scan_finished = Some(Instant::now());
        match result {
            Ok(outcome) => {
                // Offered for removal by `broken_shortcuts_ui`.
                self.broken = outcome.broken_shortcuts;
                self.scanned = outcome.apps;
                self.installed_options = installed_app_options(&self.scanned);
                self.indexed = true;
                self.rebuild();
                // Icons of apps that left the index are no longer requested;
                // the LRU evicts them. Failed lookups are retried next index.
                self.icons.retry_failed();
            }
            Err(e) => notices.push(
                Notice::new(
                    Severity::Warning,
                    op::LAUNCHER,
                    format!("App scan failed: {e}"),
                )
                .with_optional_code(e.code),
            ),
        }
        if std::mem::take(&mut self.rescan_queued) {
            self.request_scan();
        }
    }

    /// Installed `.exe` apps from the latest scan, for Settings > Clipboard.
    pub fn installed_apps(&self) -> &[InstalledAppOption] {
        &self.installed_options
    }

    pub fn on_icon_ready(
        &mut self,
        ctx: &egui::Context,
        app_id: AppId,
        icon_key: &str,
        size: u32,
        result: Result<IconRgba, LaunchError>,
    ) {
        // A script's interpreter can change while its icon is extracted; the
        // reissued request for the new key is the one to keep.
        if !self
            .apps
            .iter()
            .any(|a| a.id == app_id && a.icon_key == icon_key)
        {
            // Allow a fresh request; at worst one icon is extracted twice.
            self.icons.cancel(&app_id, size);
            return;
        }
        // Extracted before a DPI change, or no longer wanted.
        if !self.icons.accept(&app_id, size) {
            return;
        }
        match result {
            Ok(icon) => {
                let texture = list::icon_texture(ctx, "app-icon", &icon);
                self.icons.insert(app_id, texture);
            }
            Err(_) => self.icons.fail(app_id),
        }
    }

    /// Returns true when the palette should hide: a launch it started
    /// succeeded. A script hotkey's launch, or one from before this summon,
    /// leaves the palette as it is.
    pub fn on_launch_finished(
        &mut self,
        seq: u64,
        app_id: AppId,
        result: Result<(), LaunchError>,
        notices: &mut NoticeStore,
    ) -> bool {
        let pending = self
            .launch_pending
            .as_ref()
            .is_some_and(|(pending, _, _)| *pending == seq);
        if pending {
            self.launch_pending = None;
        }
        match result {
            Ok(()) => {
                // Usage increments only after the shell accepted the launch (§6.3).
                self.record_usage(&app_id);
                pending
            }
            // Declining Windows' administrator prompt is a choice, not a failure.
            Err(e) if e.is_cancelled() => false,
            Err(e) => {
                let name = self
                    .apps
                    .iter()
                    .find(|a| a.id == app_id)
                    .map_or("the app", |a| a.display_name.as_str());
                notices.push(
                    Notice::new(
                        Severity::Error,
                        op::LAUNCHER,
                        format!("Could not launch {name}: {e}"),
                    )
                    .with_optional_code(e.code),
                );
                false
            }
        }
    }

    pub fn set_search_engine(&mut self, engine: SearchEngine, custom_url: &str) {
        self.search_engine = engine;
        self.custom_search_url = custom_url.to_owned();
    }

    /// A web search the user chose, to open in the default browser.
    pub fn take_open_url(&mut self) -> Option<String> {
        self.open_url.take()
    }

    /// A file search the user chose from the fallback row.
    pub fn take_open_files(&mut self) -> Option<String> {
        self.open_files.take()
    }

    /// A query to put in the search field: a quicklink's keyword, ready
    /// for its query.
    pub fn take_set_query(&mut self) -> Option<String> {
        self.set_query.take()
    }

    /// Set the cards over the empty list (weather and/or stock tickers).
    /// The selection stays on the entry it was on.
    pub fn set_cards(&mut self, cards: Vec<RootCard>) {
        let before = self.lead_rows();
        self.cards = cards;
        if self.cards.is_empty() {
            self.card_index = 0;
        } else {
            self.card_index = self.card_index.min(self.cards.len() - 1);
        }
        self.cursor.selected = (self.cursor.selected + self.lead_rows()).saturating_sub(before);
    }

    /// Whether the card row shows for the current query.
    pub fn shows_cards(&self) -> bool {
        !self.cards.is_empty() && self.query_empty
    }

    pub fn cards(&self) -> &[RootCard] {
        &self.cards
    }

    /// The index of the selected card in `cards()`, if the card row is selected.
    pub fn selected_card(&self) -> Option<usize> {
        (self.shows_cards() && self.cursor.selected == 0)
            .then_some(self.card_index.min(self.cards.len().saturating_sub(1)))
    }

    /// Card `index` was clicked.
    pub fn open_card(&mut self, index: usize) {
        if index < self.cards.len() {
            self.card_index = index;
            self.cursor.selected = 0;
            self.confirming = None;
            self.commit(0);
        }
    }

    pub fn set_palette_size(&mut self, size: PaletteSize) {
        self.rows = theme::visible_rows(MEDIUM_ROWS, size);
    }

    /// Replace the configured scripts after a config reload (§10.3).
    pub fn set_scripts(&mut self, scripts: &BTreeMap<String, ScriptConfig>) {
        let scripts = script_entries(scripts);
        // An edited interpreter changes the icon: forget only the scripts whose
        // icon key changed (or that are gone), so unrelated saves don't flash.
        // A result still in flight for the old key is dropped on arrival.
        let stale: HashSet<AppId> = self
            .scripts
            .iter()
            .filter(|old| {
                !scripts
                    .iter()
                    .any(|new| new.id == old.id && new.icon_key == old.icon_key)
            })
            .map(|old| old.id.clone())
            .collect();
        self.icons.retain(|id| !stale.contains(id));
        self.scripts = scripts;
        self.rebuild();
    }

    /// Replace the configured quicklinks after a config reload (§10.7).
    pub fn set_quicklinks(&mut self, quicklinks: &BTreeMap<String, QuicklinkConfig>) {
        self.quicklinks = quicklink_entries(quicklinks);
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.apps = self.scanned.clone();
        self.apps.extend(builtin_commands(!package::is_packaged()));
        self.apps.extend(self.scripts.iter().cloned());
        self.apps.extend(self.quicklinks.iter().cloned());
        self.ranked_for = None;
    }

    /// Run a script by id (§10.3): from its hotkey, without opening the
    /// palette, or from the script view (`from_palette`), whose palette hides
    /// once the spawn succeeds.
    /// `extra` are arguments typed for this run, appended as their own
    /// elements after the configured ones.
    pub fn run_script(
        &mut self,
        id: &str,
        notices: &mut NoticeStore,
        from_palette: bool,
        extra: Vec<String>,
    ) {
        let app_id = AppId::Script { id: id.to_owned() };
        match self.scripts.iter().find(|s| s.id == app_id) {
            // One request slot: replacing a launch the host has not taken yet
            // would drop it and leave `launch_pending` set for good. A palette
            // run also never replaces another launch's pending state.
            Some(_)
                if self.launch_request.is_some()
                    || (from_palette && self.launch_pending.is_some()) =>
            {
                notices.push(Notice::new(
                    Severity::Info,
                    op::LAUNCHER,
                    format!("Script \"{id}\" did not run: another launch was starting. Try again."),
                ));
            }
            Some(script) => {
                let mut spec = script.launch.clone();
                if let LaunchSpec::Script(spec) = &mut spec {
                    spec.args.extend(extra);
                }
                self.request_launch(app_id, spec, false, from_palette);
            }
            None => notices.push(Notice::new(
                Severity::Warning,
                op::LAUNCHER,
                format!("Script \"{id}\" is no longer configured."),
            )),
        }
    }

    fn record_usage(&mut self, app_id: &AppId) {
        self.usage.record_launch(app_id, unix_ms_now());
        self.usage_generation += 1;
        if self.usage_writable {
            self.usage_snapshot = Some((self.usage_generation, self.usage.encode()));
        }
        self.ranked_for = None;
    }

    pub fn launch_start_failed(&mut self, notices: &mut NoticeStore, e: &str) {
        self.launch_pending = None;
        notices.push(Notice::new(
            Severity::Error,
            op::LAUNCHER,
            format!("Could not start the launch: {e}"),
        ));
    }

    /// Forget a system action waiting for its second Enter.
    pub fn cancel_confirmation(&mut self) {
        self.confirming = None;
    }

    /// Selection returns to the top on every show.
    pub fn reset_view(&mut self) {
        self.cursor.reset();
        self.card_index = 0;
        self.select_first = true;
        self.ranked_for = None;
        self.confirming = None;
    }

    // ---- host requests ----------------------------------------------------------

    pub fn take_scan_request(&mut self) -> Option<u64> {
        self.scan_request.take()
    }

    /// A built-in command the user chose; the model opens its view.
    pub fn take_open_command(&mut self) -> Option<Command> {
        self.open_command.take()
    }

    /// Broken shortcuts the user chose to move to the Recycle Bin.
    pub fn take_recycle_request(&mut self) -> Option<Vec<PathBuf>> {
        self.recycle_request.take()
    }

    /// The Recycle Bin move finished; rescan so the index and the offer
    /// reflect what is left.
    pub fn on_shortcuts_recycled(
        &mut self,
        result: Result<bool, LaunchError>,
        notices: &mut NoticeStore,
    ) {
        self.recycling = false;
        match result {
            Ok(true) => {}
            Ok(false) => notices.push(Notice::new(
                Severity::Info,
                op::LAUNCHER,
                "Some broken shortcuts were not removed.",
            )),
            Err(e) => notices.push(
                Notice::new(
                    Severity::Warning,
                    op::LAUNCHER,
                    format!("Could not remove broken shortcuts: {e}"),
                )
                .with_optional_code(e.code),
            ),
        }
        self.request_scan();
    }

    /// The broken-shortcut offer under the root list: what is broken, and
    /// buttons to move those shortcuts to the Recycle Bin or ignore them.
    pub fn broken_shortcuts_ui(&mut self, ui: &mut egui::Ui) {
        // Compared in place: this runs every frame, and paths are cloned only
        // when a button takes them.
        if self.broken.is_empty()
            || self
                .broken
                .iter()
                .map(|b| &b.path)
                .eq(self.ignored_broken.iter())
        {
            return;
        }
        ui.separator();
        let count = self.broken.len();
        let shown = self
            .broken
            .iter()
            .take(3)
            .map(|b| b.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let more = if count > 3 {
            format!(" and {} more", count - 3)
        } else {
            String::new()
        };
        let lead = if count == 1 {
            "1 Start Menu shortcut points to an app that is no longer installed".to_owned()
        } else {
            format!("{count} Start Menu shortcuts point to apps that are no longer installed")
        };
        let detail = self
            .broken
            .iter()
            .map(|b| b.path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        ui.label(
            RichText::new(format!("{lead}: {shown}{more}."))
                .weak()
                .small(),
        )
        .on_hover_text(detail);
        ui.horizontal(|ui| {
            if self.recycling {
                theme::busy(ui, "Moving to Recycle Bin…");
                return;
            }
            if ui
                .button("Move to Recycle Bin")
                .on_hover_text("Restore them from the Recycle Bin if needed")
                .clicked()
            {
                self.recycling = true;
                self.recycle_request = Some(self.broken.iter().map(|b| b.path.clone()).collect());
            }
            if ui.button("Ignore").clicked() {
                self.ignored_broken = self.broken.iter().map(|b| b.path.clone()).collect();
            }
        });
    }

    /// A calculator answer to paste into the previous window.
    pub fn take_paste_answer(&mut self) -> Option<String> {
        self.paste_answer.take()
    }

    /// Queue a launch for the host; `wait` makes the palette wait on it.
    fn request_launch(&mut self, app_id: AppId, spec: LaunchSpec, elevated: bool, wait: bool) {
        self.launch_seq += 1;
        let seq = self.launch_seq;
        if wait {
            self.launch_pending = Some((seq, app_id.clone(), Instant::now()));
        }
        self.launch_request = Some(LaunchRequest {
            seq,
            app_id,
            spec,
            elevated,
        });
    }

    pub fn take_launch_request(&mut self) -> Option<LaunchRequest> {
        self.launch_request.take()
    }

    pub fn take_icon_requests(&mut self) -> Vec<IconRequest> {
        std::mem::take(&mut self.icon_requests)
    }

    pub fn take_usage_snapshot(&mut self) -> Option<(u64, Vec<u8>)> {
        self.usage_snapshot.take()
    }

    pub fn take_favorites_snapshot(&mut self) -> Option<Vec<u8>> {
        self.favorites_snapshot.take()
    }

    pub fn take_hidden_snapshot(&mut self) -> Option<Vec<u8>> {
        self.hidden_snapshot.take()
    }

    pub fn take_notice(&mut self) -> Option<Notice> {
        self.notice.take()
    }

    /// Whether the root list leads with a "Favorites" section.
    pub fn shows_favorites(&self) -> bool {
        self.favorite_rows > 0
    }

    // ---- favorites --------------------------------------------------------------

    /// The ranked entry on list row `row`, if that row is one (not a card or
    /// a fallback).
    fn ranked_at(&self, row: usize) -> Option<&Ranked> {
        self.ranked.get(row.checked_sub(self.lead_rows())?)
    }

    /// The app on list row `row`, if that row is an app (not a card or a
    /// fallback).
    fn app_at(&self, row: usize) -> Option<&IndexedApp> {
        self.apps.get(self.ranked_at(row)?.index)
    }

    /// The fallback on list row `row`, if that row is one.
    fn fallback_at(&self, row: usize) -> Option<&Fallback> {
        let index = row.checked_sub(self.lead_rows() + self.ranked.len())?;
        self.fallbacks.get(index)
    }

    /// The query typed after the keyword of the quicklink at `apps[index]`.
    fn keyword_query_for(&self, index: usize) -> Option<&str> {
        self.keyword_query
            .as_ref()
            .filter(|(at, _)| *at == index)
            .map(|(_, query)| query.as_str())
    }

    /// Whether the row is a quicklink that still needs its query typed.
    fn needs_query(&self, row: usize) -> bool {
        let Some(ranked) = self.ranked_at(row) else {
            return false;
        };
        matches!(
            &self.apps[ranked.index].launch,
            LaunchSpec::Quicklink { target } if quicklink::takes_query(target)
        ) && self.keyword_query_for(ranked.index).is_none()
    }

    /// Favorites whose app is in the index right now.
    fn shown_favorites(&self) -> usize {
        self.favorites
            .ids()
            .iter()
            .filter(|id| self.apps.iter().any(|a| &a.id == *id))
            .count()
    }

    fn toggle_favorite(&mut self, row: usize) {
        let Some(id) = self.app_at(row).map(|a| a.id.clone()) else {
            return;
        };
        if self.favorites.contains(&id) {
            self.favorites.remove(&id);
        } else if self.favorites.add(id, self.shown_favorites()).is_err() {
            self.notice = Some(Notice::new(
                Severity::Info,
                op::LAUNCHER,
                format!("Favorites hold up to {MAX_FAVORITES}; remove one first."),
            ));
            return;
        }
        self.favorites_changed();
    }

    /// Move the favorite on `row` one place, keeping it selected.
    fn move_favorite(&mut self, row: usize, up: bool) {
        let Some(id) = self.app_at(row).map(|a| a.id.clone()) else {
            return;
        };
        let apps = &self.apps;
        let shown = |x: &AppId| apps.iter().any(|a| &a.id == x);
        if self.favorites.shift(&id, up, shown) {
            self.cursor.selected = if up { row.saturating_sub(1) } else { row + 1 };
            self.favorites_changed();
        }
    }

    fn favorites_changed(&mut self) {
        if self.favorites_writable {
            self.favorites_snapshot = Some(self.favorites.encode());
        }
        self.rerank_in_place();
    }

    /// Re-rank for the same query, keeping the selection.
    fn rerank_in_place(&mut self) {
        let query = self.ranked_for.clone().unwrap_or_default();
        self.rank_now(&query);
    }

    // ---- hidden entries -----------------------------------------------------------

    /// Whether the entry can be hidden: everything but the view that
    /// unhides, so hidden entries can always be brought back.
    fn hideable(id: &AppId) -> bool {
        *id != Command::HiddenEntries.id()
    }

    /// Take the entry on `row` out of the root list. A favorite stops being
    /// one, so it does not hold a place among the 5.
    fn hide(&mut self, row: usize) {
        let Some(app) = self.app_at(row) else {
            return;
        };
        if !Self::hideable(&app.id) {
            return;
        }
        let (id, name) = (app.id.clone(), app.display_name.clone());
        if self.favorites.contains(&id) {
            self.favorites.remove(&id);
            if self.favorites_writable {
                self.favorites_snapshot = Some(self.favorites.encode());
            }
        }
        self.notice = Some(Notice::new(
            Severity::Info,
            op::LAUNCHER,
            format!("Hid \u{201C}{name}\u{201D}. Manage Hidden Entries brings it back."),
        ));
        self.hidden.hide(id, name);
        self.hidden_changed();
        self.rerank_in_place();
    }

    fn hidden_changed(&mut self) {
        if self.hidden_writable {
            self.hidden_snapshot = Some(self.hidden.encode());
        }
    }

    /// Open the Hidden Entries view at its first row.
    pub fn open_hidden(&mut self) {
        self.hidden_cursor.reset();
    }

    /// Indices into the hidden entries matching `query`, in the order hidden.
    /// A new query starts the selection from the top.
    fn hidden_matches(&mut self, query: &str) -> Vec<usize> {
        let query = query.trim();
        if self.hidden_query != query {
            self.hidden_query = query.to_owned();
            self.hidden_cursor.reset();
        }
        let matcher = SkimMatcherV2::default();
        (0..self.hidden.entries().len())
            .filter(|&i| {
                query.is_empty() || matcher.fuzzy_match(&self.hidden_name(i), query).is_some()
            })
            .collect()
    }

    /// A hidden entry's current name, or the one it had when hidden while
    /// it is not in the index.
    fn hidden_name(&self, i: usize) -> String {
        let entry = &self.hidden.entries()[i];
        self.apps
            .iter()
            .find(|a| a.id == entry.id)
            .map_or_else(|| entry.name.clone(), |a| a.display_name.clone())
    }

    fn unhide(&mut self, i: usize) {
        let id = self.hidden.entries()[i].id.clone();
        self.hidden.unhide(&id);
        self.hidden_changed();
        // The root list re-ranks when shown again.
        self.ranked_for = None;
    }

    /// Up, Down and Enter (unhide) in the Hidden Entries view.
    pub fn hidden_keys(&mut self, ui: &mut egui::Ui, query: &str) {
        let (down, up, enter) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        let matches = self.hidden_matches(query);
        self.hidden_cursor.step(matches.len(), down, up);
        if enter && let Some(&i) = matches.get(self.hidden_cursor.selected) {
            self.unhide(i);
        }
    }

    /// The Hidden Entries view: every hidden entry, unhidden by Enter or a
    /// click.
    pub fn hidden_ui(&mut self, ui: &mut egui::Ui, query: &str) {
        let matches = self.hidden_matches(query);
        theme::section_header(ui, "Hidden", None);
        if matches.is_empty() {
            theme::inset(ui, |ui| {
                let text = if self.hidden.entries().is_empty() {
                    "Nothing is hidden."
                } else {
                    "No matches."
                };
                ui.label(RichText::new(text).weak());
                ui.label(
                    RichText::new(
                        "Hide an entry from its right-click menu or with Ctrl+Shift+H. \
                         Enter here brings it back.",
                    )
                    .weak()
                    .small(),
                );
            });
            return;
        }
        self.hidden_cursor.clamp_selected(matches.len());
        let visible = list::scroll(ui, &mut self.hidden_cursor, matches.len(), self.rows);
        let icon_px = (ICON_POINTS * ui.ctx().pixels_per_point()).round() as u32;
        self.icons.set_edge(list::icon_request_edge(icon_px));
        let mut clicked = None;
        for row in visible.clone() {
            let i = matches[row];
            let entry = &self.hidden.entries()[i];
            let index = self.apps.iter().position(|a| a.id == entry.id);
            let icon = index.and_then(|index| self.icon_for(index));
            let launch = index.map(|index| &self.apps[index].launch);
            let kind = launch.map_or("Not installed", kind_label);
            let name = self.hidden_name(i);
            let leading = |ui: &mut egui::Ui| entry_leading(ui, icon.as_ref(), launch);
            let trailing = |ui: &mut egui::Ui| {
                ui.label(RichText::new(kind).weak().small());
            };
            let state =
                list::RowState::of(row, self.hidden_cursor.selected, &visible, matches.len());
            if list::row(ui, state, &name, leading, trailing).clicked() {
                clicked = Some(i);
            }
        }
        if let Some(i) = clicked {
            self.unhide(i);
        }
    }

    /// The icon of `apps[index]`, requested from the host when missing.
    fn icon_for(&mut self, index: usize) -> Option<TextureHandle> {
        let app = &self.apps[index];
        let icon = self.icons.get(&app.id);
        if icon.is_none() && !app.icon_key.is_empty() && self.icons.begin(&app.id) {
            self.icon_requests.push(IconRequest {
                app_id: app.id.clone(),
                icon_key: app.icon_key.clone(),
                size: self.icons.edge(),
            });
        }
        icon
    }

    /// What a running scan is doing, for the section header.
    pub fn scan_status(&self) -> Option<&'static str> {
        match (self.scan_active, self.indexed) {
            (false, _) => None,
            (true, false) => Some("Indexing apps…"),
            (true, true) => Some("Refreshing apps…"),
        }
    }

    /// When the launch the shell has not answered yet started.
    pub fn launching_since(&self) -> Option<Instant> {
        self.launch_pending.as_ref().map(|(_, _, since)| *since)
    }

    /// The footer's label for Enter on the selected row.
    pub fn primary_action(&self) -> &'static str {
        if self.answer.is_some() && self.cursor.selected == 0 {
            return "Paste Answer";
        }
        if let Some(index) = self.selected_card() {
            return match self.cards.get(index) {
                Some(RootCard::Command(_)) => "Open Command",
                Some(RootCard::Ticker(_)) => "Open in Browser",
                None => "Open",
            };
        }
        match self.fallback_at(self.cursor.selected) {
            Some(Fallback::Web(_)) => return "Search Web",
            Some(Fallback::Files(_)) => return "Search Files",
            None => {}
        }
        if self.needs_query(self.cursor.selected) {
            return "Type Query";
        }
        let Some(app) = self.app_at(self.cursor.selected) else {
            return "Open";
        };
        match &app.launch {
            LaunchSpec::Command(_) => "Open Command",
            LaunchSpec::Script(_) => "Run Script",
            LaunchSpec::System(_) if self.confirming.as_ref() == Some(&app.id) => "Confirm",
            LaunchSpec::System(_) => "Run Command",
            LaunchSpec::Quicklink { .. } => "Open Quicklink",
            LaunchSpec::Shortcut { .. }
            | LaunchSpec::Packaged { .. }
            | LaunchSpec::Executable { .. } => "Open Application",
        }
    }

    // ---- UI ---------------------------------------------------------------------

    /// Consume navigation keys before the search field sees them.
    pub fn handle_keys(&mut self, ui: &mut egui::Ui) {
        let (down, up, enter) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        let count = self.row_count();
        self.cursor.step(count, down, up);
        if self.selected_card().is_some() && self.cards.len() > 1 {
            let (left, right) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                    i.consume_key(Modifiers::NONE, Key::ArrowRight),
                )
            });
            if left {
                self.card_index = self.card_index.saturating_sub(1);
            }
            if right && self.card_index + 1 < self.cards.len() {
                self.card_index += 1;
            }
        }
        if down || up {
            self.confirming = None;
        }
        if enter {
            self.commit(self.cursor.selected);
        }
        // Tab completes a quicklink's keyword so its query can be typed.
        if self.needs_query(self.cursor.selected)
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab))
        {
            self.commit(self.cursor.selected);
        }
        let shift_ctrl = Modifiers::CTRL | Modifiers::SHIFT;
        // The Start menu's own shortcut for it.
        if ui.input_mut(|i| i.consume_key(shift_ctrl, Key::Enter)) {
            self.run_as_admin(self.cursor.selected);
        }
        // Raycast's favorite shortcuts, with Ctrl for Cmd.
        let (toggle, move_up, move_down, hide) = ui.input_mut(|i| {
            (
                i.consume_key(shift_ctrl, Key::F),
                i.consume_key(shift_ctrl, Key::ArrowUp),
                i.consume_key(shift_ctrl, Key::ArrowDown),
                i.consume_key(shift_ctrl, Key::H),
            )
        });
        if toggle {
            self.toggle_favorite(self.cursor.selected);
        }
        if hide {
            self.hide(self.cursor.selected);
        }
        let on_favorite = self
            .cursor
            .selected
            .checked_sub(self.lead_rows())
            .is_some_and(|row| row < self.favorite_rows);
        if on_favorite && (move_up || move_down) {
            self.move_favorite(self.cursor.selected, move_up);
        }
    }

    /// 1 when a card row occupies row 0: the calculator's answer, or for an
    /// empty query the cards set by `set_cards`.
    fn lead_rows(&self) -> usize {
        usize::from(self.answer.is_some() || self.shows_cards())
    }

    fn row_count(&self) -> usize {
        self.lead_rows() + self.list_len()
    }

    /// Rows in the scrolling list: the ranked entries, then the fallbacks.
    fn list_len(&self) -> usize {
        self.ranked.len() + self.fallbacks.len()
    }

    /// Rank apps and evaluate the calculator for `query`, once per change.
    /// The model calls it before drawing the section header, which depends
    /// on whether there is an answer.
    pub fn refresh(&mut self, query: &str) {
        if self.ranked_for.as_deref() != Some(query) {
            if self.ranked_for.is_some() {
                // The query changed (not just the index): start from the top.
                self.cursor.reset();
                self.card_index = 0;
                self.select_first = true;
                self.confirming = None;
            }
            self.rank_now(query);
            if std::mem::take(&mut self.select_first) && self.shows_cards() {
                self.cursor.selected = 1;
            }
        }
    }

    fn rank_now(&mut self, query: &str) {
        self.ranked = rank(
            query,
            &self.apps,
            &self.usage,
            &self.favorites,
            unix_ms_now(),
        );
        self.ranked
            .retain(|r| !self.hidden.contains(&self.apps[r.index].id));
        let trimmed = query.trim();
        self.query_empty = trimmed.is_empty();
        // An empty query leads with the favorites, in the user's order.
        self.favorite_rows = 0;
        if trimmed.is_empty() {
            let mut leading = Vec::new();
            for id in self.favorites.ids() {
                if let Some(at) = self
                    .ranked
                    .iter()
                    .position(|r| &self.apps[r.index].id == id)
                {
                    leading.push(self.ranked.remove(at));
                }
            }
            self.favorite_rows = leading.len();
            leading.append(&mut self.ranked);
            self.ranked = leading;
        }
        // A quicklink's keyword followed by a query (`gh rust egui`) puts
        // that quicklink first, ready to open with the query.
        self.keyword_query = quicklink::split_keyword(trimmed).and_then(|(keyword, rest)| {
            let index = self.apps.iter().position(|app| {
                matches!(&app.id, AppId::Quicklink { id } if id.eq_ignore_ascii_case(keyword))
                    && !self.hidden.contains(&app.id)
                    && matches!(&app.launch, LaunchSpec::Quicklink { target }
                        if quicklink::takes_query(target))
            })?;
            Some((index, rest.to_owned()))
        });
        if let Some((index, _)) = &self.keyword_query {
            let ranked = match self.ranked.iter().position(|r| r.index == *index) {
                Some(at) => self.ranked.remove(at),
                None => Ranked {
                    index: *index,
                    fuzzy_score: 0,
                    combined_score: 0,
                },
            };
            self.ranked.insert(0, ranked);
        }
        self.answer = calc::evaluate(query);
        // Fallbacks, like Raycast's: the web and file names, after the
        // results of any query that is not a calculation or a quicklink's
        // (decision 022). Not during the first scan, when the app may
        // simply not be indexed yet.
        let first_scan = !self.indexed && self.scan_active;
        self.fallbacks.clear();
        if !trimmed.is_empty()
            && !first_scan
            && self.answer.is_none()
            && self.keyword_query.is_none()
        {
            self.fallbacks.push(Fallback::Web(trimmed.to_owned()));
            self.fallbacks.push(Fallback::Files(trimmed.to_owned()));
        }
        self.ranked_for = Some(query.to_owned());
    }

    pub fn has_answer(&self) -> bool {
        self.answer.is_some()
    }

    pub fn results_ui(&mut self, ui: &mut egui::Ui, query: &str) {
        self.refresh(query);
        let total = self.row_count();
        self.cursor.clamp_selected(total);

        if total == 0 {
            // The header already shows a running scan.
            let text = if !self.indexed && self.scan_active {
                "No matches yet."
            } else {
                "No matches."
            };
            theme::inset(ui, |ui| ui.label(RichText::new(text).weak()));
            return;
        }

        // A card stays put above the list, which scrolls in the rows the card
        // (and under an answer, the "Results" header) leaves.
        let offset = self.lead_rows();
        let list_len = self.list_len();
        // Favorites and the other suggestions are split by a "Suggestions"
        // header, which takes one row.
        let split = self.favorite_rows > 0 && self.ranked.len() > self.favorite_rows;
        // Fallbacks after results sit under their own header, which also
        // takes a row. With no results they are the results: no header.
        let fallback_header = !self.ranked.is_empty() && !self.fallbacks.is_empty();
        let taken = if self.answer.is_some() {
            CARD_ROWS
        } else {
            usize::from(self.shows_cards()) * list::ROOT_CARD_ROWS
                + usize::from(split || fallback_header)
        };
        let list_rows = self.rows.saturating_sub(taken).max(1);
        let step = list::wheel_rows(ui, theme::ROW_STRIDE, &mut self.cursor.wheel);
        if self.cursor.selected >= offset {
            let row = list_cursor::scroll_window(
                &mut self.cursor.first_row,
                self.cursor.selected - offset,
                list_len,
                list_rows,
                step,
            );
            self.cursor.selected = row + offset;
            list_cursor::keep_visible(
                self.cursor.selected - offset,
                &mut self.cursor.first_row,
                list_rows,
            );
        } else {
            // The card stays selected; only the list scrolls.
            list_cursor::scroll_window(
                &mut self.cursor.first_row,
                self.cursor.selected,
                list_len,
                list_rows,
                step,
            );
        }
        let end = (self.cursor.first_row + list_rows).min(list_len);
        let icon_px = (ICON_POINTS * ui.ctx().pixels_per_point()).round() as u32;
        self.icons.set_edge(list::icon_request_edge(icon_px));

        let mut clicked = None;
        if let Some(answer) = &self.answer {
            if answer_card(ui, answer, self.cursor.selected == 0).clicked() {
                clicked = Some(0);
            }
            if list_len > 0 {
                theme::section_header(ui, "Results", None);
            }
        }
        let mut menu = None;
        let mut menu_opened = None;
        let shown = self.cursor.first_row..end;
        // While the card is selected no list row is.
        let selected = self
            .cursor
            .selected
            .checked_sub(offset)
            .unwrap_or(usize::MAX);
        for row in self.cursor.first_row + offset..end + offset {
            if split && row - offset == self.favorite_rows {
                theme::section_header(ui, "Suggestions", None);
            }
            if fallback_header && row - offset == self.ranked.len() {
                theme::section_header(ui, &fallback_title(query), None);
            }
            let state = list::RowState::of(row - offset, selected, &shown, list_len);
            if let Some(fallback) = self.fallback_at(row) {
                if self.fallback_row(ui, fallback, state).clicked() {
                    clicked = Some(row);
                }
                continue;
            }
            let index = self.ranked[row - offset].index;
            let id = &self.apps[index].id;
            let favorite = self.favorites.contains(id);
            let hideable = Self::hideable(id);
            let in_favorites = row - offset < self.favorite_rows;
            let icon = self.icon_for(index);
            let app = &self.apps[index];
            let can_elevate = app.launch.can_elevate();

            let launching = self
                .launch_pending
                .as_ref()
                .is_some_and(|(_, id, _)| *id == app.id);
            let confirming = self.confirming.as_ref() == Some(&app.id);
            let leading = |ui: &mut egui::Ui| entry_leading(ui, icon.as_ref(), Some(&app.launch));
            // The right column is the entry type (§5.4); while searching, a
            // favorite says so, since it is not in its own section then. A
            // system action waiting for its second Enter says that instead.
            let kind = if launching {
                RichText::new("Launching…").weak()
            } else if confirming {
                RichText::new("Press Enter again to confirm").color(theme::WARNING)
            } else if favorite && self.favorite_rows == 0 {
                RichText::new(format!("Favorite · {}", kind_label(&app.launch))).weak()
            } else {
                RichText::new(kind_label(&app.launch)).weak()
            };
            let trailing = |ui: &mut egui::Ui| {
                ui.label(kind.small());
            };
            // A quicklink typed as a keyword shows the query it will open.
            let name = match self.keyword_query_for(index) {
                Some(query) => format!("{} \u{201C}{query}\u{201D}", app.display_name),
                None => app.display_name.clone(),
            };
            let response = list::row(ui, state, &name, leading, trailing);
            if response.clicked() {
                clicked = Some(row);
            }
            if response.secondary_clicked() {
                menu_opened = Some(row);
            }
            response.context_menu(|ui| {
                if can_elevate {
                    let run =
                        egui::Button::new("Run as Administrator").shortcut_text("Ctrl+Shift+Enter");
                    if ui.add(run).clicked() {
                        menu = Some((row, RowAction::RunAsAdmin));
                    }
                }
                let toggle = if favorite {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                };
                let shortcut = "Ctrl+Shift+F";
                if ui
                    .add(egui::Button::new(toggle).shortcut_text(shortcut))
                    .clicked()
                {
                    menu = Some((row, RowAction::Toggle));
                }
                if in_favorites {
                    let up = egui::Button::new("Move Up").shortcut_text("Ctrl+Shift+Up");
                    if ui.add(up).clicked() {
                        menu = Some((row, RowAction::Up));
                    }
                    let down = egui::Button::new("Move Down").shortcut_text("Ctrl+Shift+Down");
                    if ui.add(down).clicked() {
                        menu = Some((row, RowAction::Down));
                    }
                }
                if hideable {
                    let hide = egui::Button::new("Hide").shortcut_text("Ctrl+Shift+H");
                    if ui.add(hide).clicked() {
                        menu = Some((row, RowAction::Hide));
                    }
                }
            });
        }
        // The menu shows shortcuts that act on the selected row, so opening it
        // selects its row.
        if let Some(row) = menu_opened
            && row != self.cursor.selected
        {
            self.confirming = None;
            self.cursor.selected = row;
        }
        if let Some((row, action)) = menu {
            self.cursor.selected = row;
            match action {
                RowAction::RunAsAdmin => self.run_as_admin(row),
                RowAction::Toggle => self.toggle_favorite(row),
                RowAction::Up => self.move_favorite(row, true),
                RowAction::Down => self.move_favorite(row, false),
                RowAction::Hide => self.hide(row),
            }
        } else if let Some(row) = clicked {
            if row != self.cursor.selected {
                self.confirming = None;
            }
            self.cursor.selected = row;
            self.commit(row);
        }
    }

    /// A web or file search row for the typed query.
    fn fallback_row(
        &self,
        ui: &mut egui::Ui,
        fallback: &Fallback,
        state: list::RowState,
    ) -> egui::Response {
        let (name, kind) = match fallback {
            Fallback::Web(query) => {
                let name = match self.search_engine {
                    SearchEngine::Custom => format!("Search the web for \u{201C}{query}\u{201D}"),
                    engine => format!("Search {} for \u{201C}{query}\u{201D}", engine.name()),
                };
                (name, "Web Search")
            }
            Fallback::Files(query) => {
                (format!("Search Files for \u{201C}{query}\u{201D}"), "Files")
            }
        };
        let glyph = match fallback {
            Fallback::Web(_) => GLYPH_GLOBE,
            Fallback::Files(_) => GLYPH_SEARCH,
        };
        let leading = |ui: &mut egui::Ui| {
            theme::glyph(ui, glyph, ICON_POINTS);
        };
        let trailing = |ui: &mut egui::Ui| {
            ui.label(RichText::new(kind).weak().small());
        };
        list::row(ui, state, &name, leading, trailing)
    }

    fn commit(&mut self, row: usize) {
        if self.launch_pending.is_some() {
            return; // one launch at a time; the result is on its way
        }
        if let Some(answer) = &self.answer
            && row == 0
        {
            self.paste_answer = Some(answer.result.clone());
            return;
        }
        if row == 0 && self.shows_cards() {
            if let Some(card) = self.cards.get(self.card_index) {
                match card {
                    RootCard::Command(cmd) => self.open_command = Some(*cmd),
                    RootCard::Ticker(symbol) => {
                        self.open_url = Some(crate::core::tickers::quote_page_url(symbol));
                    }
                }
            }
            return;
        }
        match self.fallback_at(row) {
            Some(Fallback::Web(query)) => {
                let template = self.search_engine.template_or(&self.custom_search_url);
                self.open_url = Some(web::search_url(template, query));
                return;
            }
            Some(Fallback::Files(query)) => {
                self.open_files = Some(query.clone());
                return;
            }
            None => {}
        }
        let Some(index) = self.ranked_at(row).map(|ranked| ranked.index) else {
            return;
        };
        let app = &self.apps[index];
        let (app_id, mut spec) = (app.id.clone(), app.launch.clone());
        match &spec {
            LaunchSpec::Command(command) => {
                // Opening a command view counts as a use for ranking.
                self.open_command = Some(*command);
                self.record_usage(&app_id);
                return;
            }
            LaunchSpec::System(action)
                if action.confirms() && self.confirming.as_ref() != Some(&app_id) =>
            {
                self.confirming = Some(app_id);
                return;
            }
            LaunchSpec::Quicklink { target } if quicklink::takes_query(target) => {
                let Some(query) = self.keyword_query_for(index) else {
                    // Put the keyword in the search field; the query comes next.
                    if let AppId::Quicklink { id } = &app_id {
                        self.set_query = Some(format!("{id} "));
                    }
                    return;
                };
                spec = LaunchSpec::Quicklink {
                    target: quicklink::expand(target, query),
                };
            }
            _ => {}
        }
        self.confirming = None;
        self.request_launch(app_id, spec, false, true);
    }

    /// Run the program on `row` as administrator (§6.7). Rows Windows cannot
    /// elevate do nothing, rather than start without the rights asked for.
    fn run_as_admin(&mut self, row: usize) {
        if self.launch_pending.is_some() {
            return;
        }
        let Some(app) = self.app_at(row).filter(|app| app.launch.can_elevate()) else {
            return;
        };
        let (app_id, spec) = (app.id.clone(), app.launch.clone());
        self.confirming = None;
        self.request_launch(app_id, spec, true, true);
    }
}

/// The fallback section's header: `Search for "query"`, the query cut
/// with "…" so the header stays one line.
fn fallback_title(query: &str) -> String {
    const MAX_CHARS: usize = 40;
    let query = query.trim();
    let shown: String = query.chars().take(MAX_CHARS).collect();
    let ellipsis = if query.chars().count() > MAX_CHARS {
        "…"
    } else {
        ""
    };
    format!("Search for \u{201C}{shown}{ellipsis}\u{201D}")
}

/// An action chosen from a row's context menu.
enum RowAction {
    RunAsAdmin,
    Toggle,
    Up,
    Down,
    Hide,
}

/// A row's leading icon, or its kind's glyph until the icon loads; `launch`
/// is `None` for a hidden entry that is not installed.
fn entry_leading(ui: &mut egui::Ui, icon: Option<&TextureHandle>, launch: Option<&LaunchSpec>) {
    match (icon, launch) {
        (Some(texture), _) => list::icon(ui, texture, ICON_POINTS),
        (None, Some(LaunchSpec::Command(command))) => {
            theme::glyph(ui, command_glyph(*command), ICON_POINTS);
        }
        (None, Some(LaunchSpec::System(action))) => {
            theme::glyph(ui, system_glyph(*action), ICON_POINTS);
        }
        (None, Some(LaunchSpec::Quicklink { .. })) => {
            theme::glyph(ui, Glyph::new('\u{E71B}', "🔗"), ICON_POINTS);
        }
        (None, Some(LaunchSpec::Script(_))) => {
            theme::glyph(ui, Glyph::new('\u{E768}', "▶"), ICON_POINTS);
        }
        (None, _) => {
            ui.allocate_exact_size(Vec2::splat(ICON_POINTS), Sense::hover());
        }
    }
}

/// List rows the calculator card and the "Results" header below it replace.
const CARD_ROWS: usize = 3;
/// The card fills those rows exactly, so the window keeps its height.
const CARD_HEIGHT: f32 =
    CARD_ROWS as f32 * theme::ROW_STRIDE - theme::SECTION_HEADER_HEIGHT - theme::SPACING;
/// Space each side of the arrow between the card's halves.
const CARD_ARROW_GAP: f32 = 24.0;

/// Raycast's calculator card: the input and the result side by side in
/// large text, each over a gray unit caption, with an arrow between them.
fn answer_card(ui: &mut egui::Ui, answer: &Answer, selected: bool) -> egui::Response {
    let (rect, response) = list::card(ui, CARD_HEIGHT, selected);
    let caption_fill = ui.visuals().widgets.inactive.bg_fill;
    let text = ui.visuals().text_color();
    let weak = ui.visuals().weak_text_color();
    let heading = egui::TextStyle::Heading.resolve(ui.style()).size;
    let big = egui::FontId::proportional((heading * 1.4).round());
    let small = egui::TextStyle::Small.resolve(ui.style());

    let painter = ui.painter();
    let half = rect.width() / 2.0;
    let sides = [
        (&answer.input, answer.input_label),
        (&answer.result, answer.result_label),
    ];
    for (i, (value, label)) in sides.into_iter().enumerate() {
        let side = Rect::from_min_size(
            rect.min + Vec2::new(i as f32 * half, 0.0),
            Vec2::new(half, rect.height()),
        )
        .shrink2(Vec2::new(CARD_ARROW_GAP, 0.0));
        let value = theme::one_line(ui, value, big.clone(), text, side.width());
        let caption = theme::one_line(ui, label, small.clone(), weak, side.width() - 12.0);
        let pill = caption.size() + Vec2::new(12.0, 4.0);
        let gap = 6.0;
        let top = side.center().y - (value.size().y + gap + pill.y) / 2.0;
        let value_x = side.center().x - value.size().x / 2.0;
        let pill_rect = Rect::from_min_size(
            Pos2::new(side.center().x - pill.x / 2.0, top + value.size().y + gap),
            pill,
        );
        painter.galley(Pos2::new(value_x, top), value, text);
        if !label.is_empty() {
            painter.rect_filled(pill_rect, 4, caption_fill);
            painter.galley(pill_rect.center() - caption.size() / 2.0, caption, weak);
        }
    }

    // A painted arrow, so it does not depend on the font having one.
    let c = rect.center();
    let stroke = egui::Stroke::new(1.5, weak);
    painter.line_segment([c + Vec2::new(-6.0, 0.0), c + Vec2::new(6.0, 0.0)], stroke);
    painter.line_segment([c + Vec2::new(6.0, 0.0), c + Vec2::new(2.0, -4.0)], stroke);
    painter.line_segment([c + Vec2::new(6.0, 0.0), c + Vec2::new(2.0, 4.0)], stroke);
    response
}

fn kind_label(launch: &LaunchSpec) -> &'static str {
    match launch {
        LaunchSpec::Shortcut { .. }
        | LaunchSpec::Packaged { .. }
        | LaunchSpec::Executable { .. } => "Application",
        LaunchSpec::Command(_) => "Command",
        LaunchSpec::Script(_) => "Script",
        LaunchSpec::System(_) => "System",
        LaunchSpec::Quicklink { .. } => "Quicklink",
    }
}

/// Windows icon-font glyphs (Segoe Fluent Icons / MDL2 codepoints), as the
/// Start menu and Settings use them.
fn command_glyph(command: Command) -> Glyph {
    match command {
        Command::ClipboardHistory => Glyph::new('\u{E77F}', "📋"), // Paste
        Command::Emoji => Glyph::new('\u{E76E}', "😀"),            // Emoji2
        Command::Snippets => Glyph::new('\u{E70B}', "📝"),         // QuickNote
        Command::CreateSnippet => Glyph::new('\u{E70F}', "✏"),     // Edit
        Command::Scripts => Glyph::new('\u{E756}', "⌨"),           // CommandPrompt
        Command::TrackScript => Glyph::new('\u{E8E5}', "📂"),      // OpenFile
        Command::Settings => Glyph::new('\u{E713}', "⚙"),          // Settings
        Command::About => Glyph::new('\u{E946}', "ℹ"),             // Info
        Command::SearchFiles => GLYPH_SEARCH,
        Command::CheckForUpdates => Glyph::new('\u{E895}', "🔄"), // Sync
        Command::ReportBug => Glyph::new('\u{EBE8}', "🐞"),       // Bug
        Command::HiddenEntries => Glyph::new('\u{ED1A}', "🙈"),   // Hide
        Command::Weather => Glyph::new('\u{E753}', "☁"),          // Cloud
    }
}

fn system_glyph(action: SystemAction) -> Glyph {
    match action {
        SystemAction::LockScreen => Glyph::new('\u{E72E}', "🔒"), // Lock
        SystemAction::Sleep => Glyph::new('\u{E708}', "💤"),      // QuietHours (moon)
        SystemAction::Restart => Glyph::new('\u{E777}', "🔃"),    // UpdateRestore
        SystemAction::ShutDown => Glyph::new('\u{E7E8}', "🔌"),   // PowerButton
        SystemAction::SignOut => Glyph::new('\u{E748}', "🚪"),    // SwitchUser
        SystemAction::EmptyRecycleBin => Glyph::new('\u{E74D}', "🗑"), // Delete
        SystemAction::ToggleDarkMode => Glyph::new('\u{E706}', "🌗"), // Brightness
        SystemAction::ToggleMute => Glyph::new('\u{E74F}', "🔇"), // Mute
        SystemAction::TurnOffDisplay => Glyph::new('\u{E7F4}', "🖥"), // TVMonitor
    }
}
