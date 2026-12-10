#[cfg(target_os = "android")]
use crate::android_app_entry::{self as app_entry, AppEntry};
#[cfg(not(target_os = "android"))]
use crate::app_entry::{self, AppEntry};
use crate::history::{HistoryData, HistoryMode};
use crate::kiss::index::AppIndex;
use crate::kiss::prefs;
use crate::kiss::searcher::{SearchParams, Searcher as KissSearcher};
use crate::kiss::worker::{AppLoader, SearchWorker};
use crate::search::{self, MatchType, ResultAction, ResultView, SearchEngine, SearchResult};
use crate::settings::SettingsData;
use eframe::egui::{self, RichText};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod colors;
mod favorites;
mod fling;
mod icons;
pub(crate) mod insets;
mod osk;
mod results;
mod search_bar;
mod settings;
#[cfg(all(test, not(target_os = "android")))]
mod tap_tests;
mod touch;
mod widgets;
pub(crate) mod window_mode;

use colors::Palette;
use favorites::FavDrag;
use icons::IconCache;
use window_mode::WindowMode;

/// The blocking half of a reload, run on the provider-loading worker thread.
///
/// KISS's `AppProvider` loads on an `AsyncTask` and is re-triggered by
/// `LauncherApps.Callback`; nothing about it happens on the UI thread.
fn load_app_entries() -> Vec<AppEntry> {
    let mut apps = app_entry::discover_apps();
    for builtin in app_entry::builtin_entries() {
        if !apps
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(&builtin.name))
        {
            apps.push(builtin);
        }
    }
    apps
}

/// What the provider loader answers: the discovered list, or `None` when a
/// check found the installed package set unchanged since the last scan.
type LoaderAnswer = Option<Vec<AppEntry>>;

/// Decides whether a loader job has to walk the packages.
///
/// KISS reloads `AppProvider` from `LauncherApps.Callback`, i.e. only when a
/// package actually changed. RISS has no such callback (#20), so it asks the
/// platform for a cheap *package-state token* instead -- the application
/// directories' modification times on Linux, `PackageManager`'s change
/// sequence number on Android 8+ -- and rescans only when that token moved.
/// A forced request (startup, a Linux uninstall) always rescans.
///
/// Where the platform cannot answer (Android 5-7: no change counter), every
/// check would be a full rescan, and the launcher regains focus each time the
/// user comes home. Those checks are rate-limited to one per
/// [`Self::UNKNOWN_TOKEN_INTERVAL`].
#[derive(Debug, Default)]
struct ScanGate {
    /// Token read before the last scan.
    last_token: Option<u64>,
    /// When the last scan started.
    last_scan: Option<Instant>,
}

impl ScanGate {
    const UNKNOWN_TOKEN_INTERVAL: Duration = Duration::from_secs(5);

    fn should_scan(&self, forced: bool, token: Option<u64>, now: Instant) -> bool {
        if forced || self.last_scan.is_none() {
            return true;
        }
        match token {
            Some(_) => token != self.last_token,
            None => self
                .last_scan
                .is_none_or(|at| now.duration_since(at) >= Self::UNKNOWN_TOKEN_INTERVAL),
        }
    }

    /// Record a scan. The token is the one read *before* scanning, so a
    /// package installed while the scan runs moves the platform's token past
    /// the stored one and is picked up by the next check.
    fn record(&mut self, token: Option<u64>, now: Instant) {
        self.last_token = token;
        self.last_scan = Some(now);
    }
}

/// Build the provider-loading worker, gated by a [`ScanGate`].
fn spawn_app_loader(ctx: &egui::Context) -> (AppLoader<LoaderAnswer>, Arc<AtomicBool>) {
    let force = Arc::new(AtomicBool::new(true));
    let force_flag = Arc::clone(&force);
    let gate: Mutex<ScanGate> = Mutex::default();
    let ctx = ctx.clone();
    let loader = AppLoader::new(
        move || {
            let forced = force_flag.swap(false, Ordering::AcqRel);
            let token = app_entry::package_state_token();
            let now = Instant::now();
            let mut gate = gate.lock().unwrap_or_else(|e| e.into_inner());
            if !gate.should_scan(forced, token, now) {
                return None;
            }
            gate.record(token, now);
            drop(gate);
            Some(load_app_entries())
        },
        move || ctx.request_repaint(),
    );
    (loader, force)
}

/// A result row asked to activate while `results` was borrowed for painting.
enum Deferred {
    Activate(usize),
}

/// How long the Uninstall action waits for its confirmation click before
/// the first press expires.
const UNINSTALL_CONFIRM_WINDOW: Duration = Duration::from_secs(6);

/// How long to keep looking for a started uninstall to take effect. Long
/// enough to type a password into `pkexec` and let the package manager run.
const PACKAGE_WATCH_WINDOW: Duration = Duration::from_secs(120);

/// How often to check for it meanwhile.
const PACKAGE_WATCH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Launcher,
    Settings,
    /// Ordered list of favorites that can be deleted, reordered and tagged.
    Favorites,
}

/// An `f64` sort key ordered by `total_cmp` (history scores are finite).
struct OrdF64(f64);

impl PartialEq for OrdF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0).is_eq()
    }
}

impl Eq for OrdF64 {}

impl PartialOrd for OrdF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrdF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// One of the comma-separated exclusion settings (`edit-excluded-apps`,
/// `edit-excluded-from-history-apps`), parsed once and matched the same way
/// everywhere: an item names an app by its exec command or by its name,
/// ignoring ASCII case. The history view used to compare the exec only, so
/// an app excluded by name stopped being recorded but stayed in the list.
#[derive(Debug, Default)]
struct ExclusionList(Vec<String>);

impl ExclusionList {
    fn from_setting(settings: &SettingsData, key: &str) -> Self {
        Self(
            settings
                .value(key)
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn contains(&self, entry: &AppEntry) -> bool {
        self.0.iter().any(|item| {
            entry.exec.eq_ignore_ascii_case(item) || entry.name.eq_ignore_ascii_case(item)
        })
    }
}

pub struct RissApp {
    query: String,
    /// The provider loader's last answer, exactly as discovered: no alias,
    /// no custom tags or icon, no usage. KISS keeps its pojos and edits them
    /// in place; RISS keeps the raw list so an edit can be *undone* without
    /// I/O (clearing custom tags or resetting an alias has to bring back the
    /// discovered value, which an in-place overlay would have lost). Every
    /// user-data change re-derives `all_apps` from here in
    /// [`Self::rederive_apps`]; only a real package change rescans.
    discovered: Vec<AppEntry>,
    /// Every discovered app, including ones excluded from the lists, with the
    /// user's data (usage, favorite, alias, tags, icon) stamped on.
    all_apps: Vec<AppEntry>,
    /// Apps shown in the normal lists (exclusions applied).
    apps: Vec<AppEntry>,
    results: Vec<SearchResult>,
    search_engine: SearchEngine,
    /// The loaded application data the live search runs over: every entry
    /// carries its own `StringNormalizer.Result`, normalized once here and
    /// never per keystroke. Shared with the search worker behind an `Arc`.
    index: Arc<AppIndex>,
    /// Bumped on every index rebuild so a result computed against the old
    /// snapshot can be recognised and dropped.
    data_generation: u64,
    /// KISS's `Searcher.SEARCH_THREAD`: one persistent serial executor.
    search_worker: SearchWorker,
    /// The provider-loading worker. Scanning `.desktop` files / crossing JNI
    /// never happens inside a frame.
    app_loader: AppLoader<LoaderAnswer>,
    /// Set before a request that must rescan whatever the package-state
    /// token says; cleared by the loader when it takes the job.
    force_reload: Arc<AtomicBool>,
    /// Generation of the search whose outcome we are willing to paint.
    /// Anything else is stale and is thrown away.
    expected_search_generation: u64,
    /// Generation of the search currently on screen. Equal to
    /// `expected_search_generation` once the answer has landed.
    applied_search_generation: u64,
    /// Test-only: ignore the provider-loading worker.
    ///
    /// The constructor kicks off a real app discovery, so a headless test
    /// that installs a known app list would have it overwritten the moment
    /// the host's `.desktop` scan finished. Production never sets this.
    #[cfg(test)]
    ignore_loader: bool,
    /// Test-only: how many times the provider loader was asked to scan.
    #[cfg(test)]
    loader_requests: usize,
    /// A UI-thread searcher for the modal favourites picker, so there is one
    /// scoring dialect in the process and not two.
    picker_searcher: KissSearcher,
    /// `QuerySearcher.MAX_RESULT_COUNT`, cached exactly like upstream caches
    /// it, and cleared by `clearMaxResultCountCache()` when settings change.
    max_result_count: Option<usize>,
    history: HistoryData,
    settings: SettingsData,
    icons: IconCache,
    selected_index: usize,
    screen: Screen,
    show_all_apps: bool,
    show_hidden: bool,
    status_message: Option<(String, Instant)>,
    editing_tags: Option<String>,
    tag_input: String,
    editing_alias: Option<String>,
    alias_input: String,
    editing_icon: Option<String>,
    icon_input: String,
    settings_query: String,
    /// Query used by the "Manage favorites" screen to find apps to favorite.
    favorites_query: String,
    /// Screen the favorites manager returns to when closed.
    favorites_return: Screen,
    /// Favorite being dragged along the bar, if any.
    fav_drag: Option<FavDrag>,
    touch_start: Option<(egui::Pos2, f64)>,
    last_empty_tap: Option<(egui::Pos2, f64)>,
    startup_notes: Vec<String>,
    /// Running countdown: total seconds and the start time.
    timer: Option<(u64, Instant)>,
    /// Room for on-screen keyboards on Linux desktops.
    osk: osk::OskTracker,
    /// Window mode last applied from settings (a command-line override
    /// stays until the setting changes).
    window_mode: WindowMode,
    /// Pending uninstall confirmation: the entry's exec and the moment
    /// "Uninstall" was first pressed. A destructive operation should not
    /// run on a single stray tap.
    pending_uninstall: Option<(String, Instant)>,
    /// An uninstall is running in the background (package managers are
    /// spawned, not awaited): the exec being removed, and when to stop
    /// looking for its removal. See [`Self::tick_package_watch`].
    package_watch: Option<(String, Instant)>,
    /// When `tick_package_watch` last asked the loader for a change check.
    last_package_check: Option<Instant>,
    /// Accumulating wheel fling. Positive increases the scroll offset.
    fling_velocity: f32,
    /// Arrow keys moved the highlight; reveal that row in the virtual list.
    scroll_selection: bool,
    /// Bumped when `results` is rebuilt, so a paint that took the vec can
    /// tell a nested reload already installed a fresh one.
    list_generation: u64,
    /// Matched-letter byte ranges of each result's name, parallel to
    /// `results`. See [`Self::compute_highlights`]. Kept while a new search
    /// is in flight (the rows on screen are still the ones they belong to);
    /// emptied when a no-query list replaces the rows.
    highlights: Vec<Vec<std::ops::Range<usize>>>,
    /// The `list_generation` the result list's scroll was last placed for.
    /// See `show_results`: a different list opens at its bottom, next to the
    /// search bar, where the best match is (KISS's
    /// `transcriptMode="alwaysScroll"`); a rebuilt list keeps its place.
    anchored_generation: u64,
    /// Which list that was: query, all-apps, hidden-apps.
    anchored_list: (String, bool, bool),
    /// How far above its bottom the result list was scrolled last frame.
    bottom_gap: f32,
    /// The query `selected_index` was chosen under. A different query's
    /// answer selects its best match again, so Enter after typing launches
    /// what is shown lowest -- not whatever row the pointer last rested on.
    selection_query: String,
    /// Height the non-virtual (editing) list's rows took last frame, to
    /// stack them against the bottom without a virtual list's arithmetic.
    editing_content_height: f32,
    deferred: Vec<Deferred>,
    /// When a settings-screen edit last changed `settings` without writing
    /// it. See [`Self::mark_settings_dirty`].
    settings_dirty_at: Option<Instant>,
    first_frame: bool,
    surrender_search_focus: bool,
}

impl RissApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (settings, notes) = SettingsData::load();
        Self::with_settings(cc, settings, notes)
    }

    /// Create the app from settings the caller already loaded (the desktop
    /// entry point needs them to pick the initial window mode).
    pub fn with_settings(
        cc: &eframe::CreationContext<'_>,
        settings: SettingsData,
        startup_notes: Vec<String>,
    ) -> Self {
        Self::with_context(&cc.egui_ctx, settings, startup_notes)
    }

    /// The real constructor, taking the context directly.
    ///
    /// `eframe::CreationContext` cannot be built outside eframe, so every
    /// headless test of the live path would otherwise have to re-implement
    /// the app's wiring and test a replica instead of the product.
    pub fn with_context(
        egui_ctx: &egui::Context,
        settings: SettingsData,
        mut startup_notes: Vec<String>,
    ) -> Self {
        let (history, history_notes) = HistoryData::load();
        startup_notes.extend(history_notes);
        let window_mode = WindowMode::from_settings(&settings);
        let (app_loader, force_reload) = spawn_app_loader(egui_ctx);
        let mut app = Self {
            query: String::new(),
            discovered: Vec::new(),
            all_apps: Vec::new(),
            apps: Vec::new(),
            results: Vec::new(),
            search_engine: SearchEngine::new(),
            index: Arc::new(AppIndex::new(0)),
            data_generation: 0,
            search_worker: {
                let ctx = egui_ctx.clone();
                SearchWorker::new(move || ctx.request_repaint())
            },
            app_loader,
            force_reload,
            expected_search_generation: 0,
            applied_search_generation: 0,
            #[cfg(test)]
            ignore_loader: false,
            #[cfg(test)]
            loader_requests: 0,
            picker_searcher: KissSearcher::new(),
            max_result_count: None,
            history,
            settings,
            icons: IconCache::default(),
            selected_index: 0,
            screen: Screen::Launcher,
            show_all_apps: false,
            show_hidden: false,
            status_message: None,
            editing_tags: None,
            tag_input: String::new(),
            editing_alias: None,
            alias_input: String::new(),
            editing_icon: None,
            icon_input: String::new(),
            settings_query: String::new(),
            favorites_query: String::new(),
            favorites_return: Screen::Launcher,
            fav_drag: None,
            touch_start: None,
            last_empty_tap: None,
            startup_notes,
            timer: None,
            osk: osk::OskTracker::new(egui_ctx),
            window_mode,
            pending_uninstall: None,
            package_watch: None,
            last_package_check: None,
            fling_velocity: 0.0,
            scroll_selection: false,
            list_generation: 0,
            highlights: Vec::new(),
            anchored_generation: u64::MAX,
            anchored_list: (String::new(), false, false),
            bottom_gap: 0.0,
            selection_query: String::new(),
            editing_content_height: 0.0,
            deferred: Vec::new(),
            settings_dirty_at: None,
            first_frame: true,
            surrender_search_focus: false,
        };
        // egui's native default is 40px per wheel line. The result list adds
        // velocity on top of this; the settings screen just needs to not crawl.
        egui_ctx.options_mut(|options| {
            options.input_options.line_scroll_speed = 96.0;
        });
        insets::watch(egui_ctx);
        app.reload_apps();
        app
    }

    /// Ask the provider-loading worker for a fresh app list.
    ///
    /// Non-blocking by construction: scanning `.desktop` files (Linux) or
    /// crossing JNI into `LauncherApps` (Android) must never run inside an
    /// egui frame. The answer is picked up in [`Self::poll_workers`].
    fn reload_apps(&mut self) {
        #[cfg(test)]
        {
            self.loader_requests += 1;
        }
        self.force_reload.store(true, Ordering::Release);
        self.app_loader.request();
    }

    /// Rescan only if the installed package set changed since the last scan.
    ///
    /// Called when the launcher window regains focus, which is when a user
    /// comes back from installing or removing something. Nothing about this
    /// runs on the UI thread: the token is read on the loader thread, and an
    /// unchanged token answers `None` without walking a single package.
    fn reload_apps_if_changed(&mut self) {
        #[cfg(test)]
        {
            self.loader_requests += 1;
        }
        self.app_loader.request();
    }

    /// `AppProvider`'s loader finishing: keep the raw list, then derive the
    /// visible one from it.
    fn apply_loaded_apps(&mut self, apps: Vec<AppEntry>) {
        if self
            .package_watch
            .as_ref()
            .is_some_and(|(exec, _)| !apps.iter().any(|a| a.exec == *exec))
        {
            self.package_watch = None;
        }
        self.discovered = apps;
        // A real package change: updated apps may carry new icons under the
        // same key. Re-decode in the background, keeping the old pictures.
        self.icons.refresh();
        self.rederive_apps();
    }

    /// An uninstall was started: keep checking for the package change until
    /// the app is gone (or [`PACKAGE_WATCH_WINDOW`] runs out).
    ///
    /// Linux package managers are spawned, not awaited, and a `pkexec` prompt
    /// may not take the window's focus, so neither the immediate rescan nor
    /// the focus check is guaranteed to see the removal. The checks are
    /// token-gated: until the package manager actually deletes the desktop
    /// file, each one is a few `stat` calls on the loader thread.
    fn watch_package_removal(&mut self, exec: &str) {
        self.package_watch = Some((exec.to_owned(), Instant::now() + PACKAGE_WATCH_WINDOW));
    }

    /// One frame's share of [`Self::watch_package_removal`].
    fn tick_package_watch(&mut self, ctx: &egui::Context) {
        let Some((_, deadline)) = &self.package_watch else {
            return;
        };
        let now = Instant::now();
        if now >= *deadline {
            self.package_watch = None;
            return;
        }
        if self
            .last_package_check
            .is_none_or(|at| now.duration_since(at) >= PACKAGE_WATCH_INTERVAL)
        {
            self.last_package_check = Some(now);
            self.reload_apps_if_changed();
        }
        ctx.request_repaint_after(PACKAGE_WATCH_INTERVAL);
    }

    /// Re-derive `all_apps`, `apps` and the search index from the cached
    /// discovery and the user's data, without touching the filesystem, JNI
    /// or the loader thread.
    ///
    /// This is the path for every change that does not change the installed
    /// package set: a launch, a favorite, Reset usage rank, Clear history, a
    /// tag/alias/icon edit, an exclusion toggle, leaving Settings. KISS does
    /// the same by editing the in-memory pojo (`Pojo.setName`,
    /// `PojoWithTags.setTags`, `AppPojo.setExcluded`) and reloading
    /// `AppProvider` only from `LauncherApps.Callback`. RISS used to call
    /// `reload_apps()` for all of these -- a full XDG walk or a JNI round trip
    /// per package -- and the edit only became visible once that scan landed.
    ///
    /// Starting from `discovered` instead of patching `all_apps` is what makes
    /// an edit reversible: an alias that is reset or custom tags that are
    /// cleared fall back to the discovered value (#58).
    fn rederive_apps(&mut self) {
        let mut apps = self.discovered.clone();
        for app in &mut apps {
            app.launch_count = self.history.get_launch_count(&app.exec);
            app.last_launched = self.history.get_last_launched(&app.exec);
            app.is_favorite = self.history.is_favorite(&app.exec);
            let custom = self.history.get_tags(&app.exec);
            if !custom.is_empty() {
                app.tags = custom;
            }
            // KISS's alias is applied through `Pojo.setName`, so the
            // normalized name is built from the name the user sees.
            if let Some(alias) = self.history.alias(&app.exec) {
                app.name = alias.clone();
            }
            if let Some(custom_icon) = self.history.custom_icon(&app.exec) {
                app.icon = custom_icon.clone();
            }
        }
        self.all_apps = apps;
        // Rebuilding the index is what makes the change *visible*: the rows
        // the UI paints for a query come from `index`, not from `apps`.
        self.rebuild_index();
    }

    /// Recompute the exclusion-filtered list and the normalized search index
    /// from `all_apps`, without touching the filesystem.
    ///
    /// Bumping `data_generation` is what makes a reload racing a search safe:
    /// an outcome computed against the previous snapshot is refused rather
    /// than painted against positions that have moved.
    fn rebuild_index(&mut self) {
        // Excluded apps disappear from the normal lists; the "Search excluded
        // apps" preference decides whether typed queries can still find them,
        // which is `AppProvider.requestResults`' `enable-excluded-apps` test.
        let excluded = ExclusionList::from_setting(&self.settings, "edit-excluded-apps");
        let is_excluded = |a: &AppEntry| excluded.contains(a);
        self.apps = self
            .all_apps
            .iter()
            .filter(|a| !is_excluded(a))
            .cloned()
            .collect();
        self.data_generation = self.data_generation.wrapping_add(1);
        self.index = Arc::new(AppIndex::build(
            self.data_generation,
            self.all_apps.clone(),
            is_excluded,
            // `AppPojo.disabled` comes from `LauncherApps` on Android and has
            // no source on either RISS platform yet, so no entry is disabled.
            // The penalty itself is ported and tested; this is the input that
            // is missing, and it is listed as a gap rather than faked.
            |_| false,
        ));
        self.update_results();
    }

    /// `QuerySearcher.getMaxResultCount()`, cached as upstream caches it in
    /// its `MAX_RESULT_COUNT` static.
    fn max_result_count(&mut self) -> usize {
        if let Some(cached) = self.max_result_count {
            return cached;
        }
        let raw = self
            .settings
            .value("number-of-display-elements")
            .to_string();
        let value = prefs::max_result_count_usize(Some(&raw));
        self.max_result_count = Some(value);
        value
    }

    /// `QuerySearcher.clearMaxResultCountCache()`.
    pub(crate) fn clear_max_result_count_cache(&mut self) {
        self.max_result_count = None;
    }

    /// A setting that the search path reads has changed: drop the cached
    /// max-result count and re-run the current query.
    fn invalidate_search_cache(&mut self) {
        self.clear_max_result_count_cache();
        self.update_results();
    }

    /// Everything one search needs, resolved on the UI thread and then handed
    /// to the worker by value. The worker never reads app state, so the UI
    /// holds no lock while a search runs.
    fn search_params(&mut self) -> SearchParams {
        let max_results = self.max_result_count();
        let query = self.query.trim().to_string();
        let history_mode = prefs::HistoryMode::value_by_id(self.settings.value("history-mode"));
        // `DataHandler.getExcludedFavorites()`.
        let excluded_favorite_ids = if self.settings.enabled("exclude-favorites-apps") {
            self.history.favorites.clone()
        } else {
            Vec::new()
        };
        let known_ids = if self.settings.enabled("enable-app-history") {
            self.history.known_ids_for_query(&query, max_results)
        } else {
            Vec::new()
        };
        SearchParams {
            query,
            max_results,
            history_mode,
            enable_excluded_apps: self.settings.enabled("enable-excluded-apps"),
            known_ids,
            excluded_favorite_ids,
        }
    }

    /// Hand the current query to the search worker. The previous results stay
    /// on screen until the answer arrives, exactly as KISS's adapter keeps its
    /// rows until `onPostExecute`.
    fn submit_search(&mut self) {
        let params = self.search_params();
        self.expected_search_generation =
            self.search_worker.submit(params, Arc::clone(&self.index));
    }

    /// Drain the two workers. Called once per frame, before anything is
    /// painted; neither call blocks.
    fn poll_workers(&mut self) {
        #[cfg(test)]
        let loader_enabled = !self.ignore_loader;
        #[cfg(not(test))]
        let loader_enabled = true;
        if loader_enabled {
            // A change check that found nothing answers `None`; it must not
            // shadow a real scan that landed in the same frame (the first
            // focus event arrives while the startup scan is still running).
            if let Some(Some(entries)) = self
                .app_loader
                .poll_where(Option::is_some)
                .map(|loaded| loaded.entries)
            {
                self.apply_loaded_apps(entries);
            }
        }
        if let Some(outcome) = self.search_worker.poll(self.data_generation) {
            // Stale-result guard: only the generation we are still waiting
            // for may be painted.
            if outcome.generation == self.expected_search_generation {
                self.applied_search_generation = outcome.generation;
                self.apply_search_outcome(&outcome.hits);
            }
        }
    }

    /// `Searcher.onPostExecute` -> `adapter.updateWithPojos`.
    fn apply_search_outcome(&mut self, hits: &[crate::kiss::searcher::Scored]) {
        let query = self.query.trim().to_string();
        self.results.clear();
        self.results.reserve(hits.len());
        for hit in hits {
            let Some(item) = self.index.get(hit.index) else {
                continue;
            };
            self.results.push(SearchResult {
                entry: item.entry.clone(),
                score: hit.relevance as i64,
                match_type: MatchType::Fuzzy,
                action: ResultAction::Launch,
            });
        }
        // RISS's own provider rows (web search, timers, settings, ...) are
        // appended below the application matches. That layout predates this
        // port and is left alone.
        let app_matches = self.results.len();
        let extra = self.provider_results(&query, app_matches);
        self.results.extend(extra);
        self.list_generation = self.list_generation.wrapping_add(1);
        self.compute_highlights(&query);
        if self.selected_index >= self.results.len() || query != self.selection_query {
            self.selected_index = 0;
        }
        self.selection_query = query;
    }

    /// `Result.displayHighlighted`: which letters of each row's name the
    /// query matched, so the row can paint them in the accent colour.
    ///
    /// Done once per search answer, for the rows that will be shown, as
    /// KISS does at bind time -- never in the search loop, never per frame.
    /// The name matched is the one painted -- an alias when the user set
    /// one -- so the ranges always index the string on screen. The web
    /// search row highlights the query it will search for, as KISS's
    /// "Search Google for “query”" does.
    fn compute_highlights(&mut self, query: &str) {
        let style = crate::kiss::highlight::HighlightStyle::parse(
            self.settings.value("pref-result-highlighting"),
        );
        let mut ranges = Vec::new();
        if !style.is_none() {
            let mut highlighter = crate::kiss::highlight::Highlighter::new(query);
            ranges.reserve(self.results.len());
            for result in &self.results {
                let row = match &result.action {
                    ResultAction::Launch => {
                        let shown = self.display_name(&result.entry);
                        highlighter.ranges(&crate::kiss::normalizer::normalize_with_result(
                            &shown, false,
                        ))
                    }
                    // The typed letters, wherever the row shows them: inside
                    // the quotes of "Search X for “q”", or within a
                    // remembered search ("rust book" for "rus"). The row's
                    // own query is the whole remembered search, so matching
                    // that highlighted the entire name. ASCII lowercasing
                    // keeps byte offsets.
                    ResultAction::WebSearch { .. } if !query.is_empty() => result
                        .entry
                        .name
                        .to_ascii_lowercase()
                        .rfind(&query.to_ascii_lowercase())
                        .map(|at| std::iter::once(at..at + query.len()).collect())
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                ranges.push(row);
            }
        }
        self.highlights = ranges;
    }

    /// The highlight ranges of row `index`, if they fit the name about to be
    /// painted (an alias edited since the search simply loses them).
    fn highlight_ranges(&self, index: usize, shown_name: &str) -> &[std::ops::Range<usize>] {
        // No length check against `results`: the virtual list paints with
        // the vec taken out. Every rebuild either recomputes or clears this.
        match self.highlights.get(index) {
            Some(ranges)
                if ranges.iter().all(|r| {
                    r.end <= shown_name.len()
                        && shown_name.is_char_boundary(r.start)
                        && shown_name.is_char_boundary(r.end)
                }) =>
            {
                ranges
            }
            _ => &[],
        }
    }

    /// Rebuild the displayed list.
    ///
    /// For a non-empty query this only *queues* the search: the KISS path
    /// runs on the search worker and the answer arrives through
    /// [`Self::poll_workers`]. The UI never waits for it.
    ///
    /// The empty-query branches below are the no-query lists (upstream's
    /// `HistorySearcher` / `ApplicationsSearcher` territory) and are outside
    /// the application-search path this port replaces; they are untouched
    /// apart from cancelling any search still in flight.
    fn update_results(&mut self) {
        self.list_generation = self.list_generation.wrapping_add(1);
        if !self.query.trim().is_empty() {
            self.submit_search();
            return;
        }
        // Leaving query mode supersedes anything in flight, so a late answer
        // cannot overwrite the list we are about to build.
        self.expected_search_generation = u64::MAX;
        self.highlights.clear();
        if !self.selection_query.is_empty() {
            // Back from a query: the no-query list starts at its first row.
            self.selected_index = 0;
            self.selection_query.clear();
        }
        if self.show_hidden {
            // The hidden-apps list: activating a row restores it (KISS has no
            // such screen; pr-3 called it "Excluded").
            self.results = self
                .all_apps
                .iter()
                .filter(|entry| self.is_excluded_from_search(entry))
                .cloned()
                .map(|entry| SearchResult {
                    score: 0,
                    match_type: MatchType::Fuzzy,
                    action: ResultAction::Excluded {
                        exec: entry.exec.clone(),
                    },
                    entry,
                })
                .collect();
            self.results
                .sort_by_cached_key(|r| r.entry.name.to_lowercase());
        } else if self.show_all_apps {
            self.results = self
                .apps
                .iter()
                .cloned()
                .map(|entry| SearchResult {
                    entry,
                    score: 0,
                    match_type: MatchType::Fuzzy,
                    action: ResultAction::Launch,
                })
                .collect();
            // The list is painted bottom-up, so A-first here puts A at the
            // bottom, next to the search bar -- KISS's default
            // (`ReversedNameComparator`, "listview starts at the bottom").
            self.results
                .sort_by_cached_key(|r| r.entry.name.to_lowercase());
            if self.settings.enabled("apps-a-on-top") {
                self.results.reverse();
            }
        } else if self.settings.enabled("history-hide") {
            self.results.clear();
        } else {
            self.results = Self::history_view(
                &self.search_engine,
                &self.apps,
                &self.history,
                &self.settings,
                HistoryData::now_secs(),
            );
        }
        self.selected_index = self
            .selected_index
            .min(self.results.len().saturating_sub(1));
    }

    fn provider_results(&self, query: &str, app_matches: usize) -> Vec<SearchResult> {
        let mut results: Vec<SearchResult> = Vec::new();
        let query_lower = query.to_lowercase();

        // A digit bound to a shortcut jumps straight to that application.
        if let Some(digit) = query.parse::<u8>().ok().filter(|d| (1..=9).contains(d)) {
            if self.settings.enabled("enable-shortcuts") {
                if let Some(exec) = self.history.shortcut_for(digit) {
                    if let Some(app) = self.all_apps.iter().find(|app| &app.exec == exec) {
                        let mut entry = app.clone();
                        entry.is_favorite = true;
                        results.push(SearchResult {
                            entry,
                            score: 9000,
                            match_type: MatchType::Provider,
                            action: ResultAction::Launch,
                        });
                    }
                }
            }
        }

        // Settings provider: the settings can be searched from the query bar.
        if self.settings.enabled("enable-settings") {
            let mut hits: Vec<SearchResult> = crate::settings::specs()
                .into_iter()
                .filter(|spec| {
                    let value = match spec.kind {
                        crate::settings::SettingKind::Toggle => {
                            if self.settings.enabled(spec.key) {
                                "on".to_string()
                            } else {
                                "off".to_string()
                            }
                        }
                        _ => self.settings.value(spec.key).to_string(),
                    };
                    let haystack =
                        format!("{} {} {} {}", spec.section, spec.title, spec.key, value)
                            .to_lowercase();
                    haystack.contains(&query_lower)
                })
                .take(3)
                .map(|spec| {
                    let value = match spec.kind {
                        crate::settings::SettingKind::Toggle => {
                            if self.settings.enabled(spec.key) {
                                "On"
                            } else {
                                "Off"
                            }
                        }
                        _ => self.settings.value(spec.key),
                    };
                    search::setting_result(spec.title, spec.section, spec.key, value)
                })
                .collect();
            hits.truncate(3);
            results.extend(hits);
        }

        // Timer provider.
        if self.settings.enabled("enable-timer") {
            if let Some(seconds) = crate::providers::parse_timer(query) {
                results.push(search::timer_result(seconds));
            }
        }

        // Previously run web searches and shell commands resurface as the
        // query narrows.
        if self.settings.enabled("search-through-history") {
            let web_row = self.settings.enabled("enable-search");
            for previous in self.history.recent_searches(20) {
                // Typing a past search exactly already gets the web search
                // row for it; a second row saying the same was a duplicate.
                if web_row && previous.trim().eq_ignore_ascii_case(query.trim()) {
                    continue;
                }
                if previous.to_lowercase().contains(&query_lower) {
                    let mut result = self.web_search_result(&previous);
                    result.entry.name = previous.clone();
                    result.score = 200;
                    results.push(result);
                }
            }
        }
        if self.settings.enabled("enable-exec") {
            for previous in self.history.recent_execs(10) {
                if previous != query && previous.to_lowercase().contains(&query_lower) {
                    let mut result = search::exec_result(&previous);
                    result.score = 250;
                    results.push(result);
                }
            }
        }

        // The special lists stay reachable by typing their name.
        if query.len() > 2 {
            let special = match query_lower.as_str() {
                "history" | "recent" => Some((ResultView::History, "History")),
                "apps" | "all apps" | "all" => Some((ResultView::AllApps, "All applications")),
                "settings" | "preferences" => Some((ResultView::Settings, "Settings")),
                "excluded" | "hidden" | "hidden apps" | "hidden applications" => {
                    Some((ResultView::Excluded, "Hidden applications"))
                }
                _ => None,
            };
            if let Some((view, title)) = special {
                let mut result =
                    search::view_result(view, title, "Special list — activate to open");
                result.score = 850;
                results.push(result);
            }
        }

        // Web search, exactly like KISS which always offers one at the bottom.
        if self.settings.enabled("enable-search") {
            results.push(self.web_search_result(query));
        }

        // Shell command, only when nothing else looks like a match.
        if self.settings.enabled("enable-exec") && app_matches == 0 && query.contains(' ') {
            results.push(search::exec_result(query));
        }

        results.sort_by_key(|result| std::cmp::Reverse(result.score));
        results
    }

    /// Web search row for `query` with the configured provider.
    fn web_search_result(&self, query: &str) -> SearchResult {
        let name = self.settings.value("default-search-provider");
        let custom = self.settings.value("custom-search-provider-add");
        let template = crate::providers::provider_template(name, custom)
            .unwrap_or_else(|| "https://duckduckgo.com/?q={}".to_string());
        // Templates are looked up case-insensitively, so the shown spelling
        // also works as the provider key when the row is activated.
        let shown = crate::providers::provider_display_name(name, custom);
        search::web_search_result(&shown, &template, query)
    }

    /// The empty list's hint: how to reach all apps with the current
    /// settings. Upstream binds no gesture to the apps list by default
    /// (swipe up shows the keyboard), so the ring button is the fallback.
    fn empty_list_hint(&self) -> String {
        const GESTURES: [(&str, &str); 5] = [
            ("gesture-up", "Swipe up"),
            ("gesture-down", "Swipe down"),
            ("gesture-left", "Swipe left"),
            ("gesture-right", "Swipe right"),
            ("gesture-long-press", "Long-press"),
        ];
        GESTURES
            .iter()
            .find(|(key, _)| self.settings.value(key) == "display-apps")
            .map_or_else(
                || "Tap the round button for all apps".to_owned(),
                |(_, gesture)| format!("{gesture} for all apps"),
            )
    }

    /// The default (no-query) list, i.e. the history view (issue #22).
    ///
    /// The whole pipeline lives here, not in `update_results`, so a test can
    /// run exactly what the UI runs. Order matters and is the bug #22 was
    /// about: every candidate is ranked by `history-mode` and filtered
    /// ("hide favorites", "excluded from history") BEFORE the display limit
    /// is applied. Cutting first, by favorite status and lifetime launch
    /// count, dropped the app launched a minute ago whenever enough heavier
    /// apps existed, and let the favorites filter shrink the list far below
    /// the limit.
    fn history_view(
        engine: &SearchEngine,
        apps: &[AppEntry],
        history: &HistoryData,
        settings: &SettingsData,
        now: u64,
    ) -> Vec<SearchResult> {
        let mut results = engine.get_default_apps(apps, usize::MAX);
        Self::sort_history_results(
            &mut results,
            history,
            HistoryMode::from_key(settings.value("history-mode")),
            now,
            settings.enabled("exclude-favorites-history"),
            &ExclusionList::from_setting(settings, "edit-excluded-from-history-apps"),
        );
        let limit = settings.number("number-of-display-elements", 20);
        results.truncate(if limit == 0 { usize::MAX } else { limit });
        results
    }

    /// Order the default (no-query) list for the history view (issue #22).
    ///
    /// A `&self`-free helper so the ordering is unit-testable without a UI:
    /// the whole candidate list is ranked first and truncated later by the
    /// caller, so the most recently launched app lands on top in recency
    /// mode no matter its favorite status or lifetime launch count.
    fn sort_history_results(
        results: &mut Vec<SearchResult>,
        history: &HistoryData,
        mode: HistoryMode,
        now: u64,
        hide_favorites: bool,
        excluded: &ExclusionList,
    ) {
        if hide_favorites {
            results.retain(|r| !r.entry.is_favorite);
        }
        if !excluded.is_empty() {
            results.retain(|r| !excluded.contains(&r.entry));
        }
        // Keys are computed once per row, not twice per comparison: the
        // comparator used to lowercase both names (two allocations) and look
        // both apps up in the history maps on every one of n·log n calls.
        if mode == HistoryMode::Alphabetical {
            results.sort_by_cached_key(|r| r.entry.name.to_lowercase());
            return;
        }
        results.sort_by_cached_key(|r| {
            (
                std::cmp::Reverse(OrdF64(history.rank_score(mode, &r.entry.exec, now))),
                r.entry.name.to_lowercase(),
            )
        });
    }

    fn is_excluded_from_history(&self, entry: &AppEntry) -> bool {
        ExclusionList::from_setting(&self.settings, "edit-excluded-from-history-apps")
            .contains(entry)
    }

    /// Is the app on the `edit-excluded-apps` list (hidden from the lists)?
    fn is_excluded_from_search(&self, entry: &AppEntry) -> bool {
        ExclusionList::from_setting(&self.settings, "edit-excluded-apps").contains(entry)
    }

    /// Add or remove an app from the `edit-excluded-apps` list.
    fn set_excluded_from_search(&mut self, entry: &AppEntry, excluded: bool) {
        let mut items: Vec<String> = self
            .settings
            .value("edit-excluded-apps")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        items.retain(|item| {
            !entry.exec.eq_ignore_ascii_case(item) && !entry.name.eq_ignore_ascii_case(item)
        });
        if excluded {
            items.push(entry.exec.clone());
        }
        self.settings
            .values
            .insert("edit-excluded-apps".to_owned(), items.join(","));
        self.save_settings();
    }

    /// Add or remove an app from the `edit-excluded-from-history-apps` list.
    fn set_excluded_from_history(&mut self, entry: &AppEntry, excluded: bool) {
        let mut items: Vec<String> = self
            .settings
            .value("edit-excluded-from-history-apps")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        items.retain(|item| {
            !entry.exec.eq_ignore_ascii_case(item) && !entry.name.eq_ignore_ascii_case(item)
        });
        if excluded {
            items.push(entry.exec.clone());
        }
        self.settings.values.insert(
            "edit-excluded-from-history-apps".to_owned(),
            items.join(","),
        );
        self.save_settings();
    }

    fn is_excluded_app(&self, entry: &AppEntry) -> bool {
        self.is_excluded_from_search(entry)
    }

    /// Add or remove an app from the `edit-excluded-apps` list.
    fn set_excluded_app(&mut self, entry: &AppEntry, excluded: bool) {
        self.set_excluded_from_search(entry, excluded);
    }

    /// The tag editor's Save. Custom tags replace the discovered ones; an
    /// empty list removes them, and the discovered tags come back.
    fn save_tags(&mut self, exec: &str, tags: Vec<String>) {
        self.history.set_tags(exec, tags);
        self.save_history();
        self.rederive_apps();
    }

    /// The rename editor's Save and Reset. An empty alias restores the
    /// discovered name.
    fn save_alias(&mut self, exec: &str, alias: String) {
        self.history.set_alias(exec, alias);
        self.save_history();
        self.rederive_apps();
    }

    /// The row menu's "Reset usage rank".
    fn reset_rank(&mut self, exec: &str) {
        self.history.reset_rank(exec);
        self.save_history();
        self.rederive_apps();
    }

    fn launch_exec(&mut self, exec: &str) {
        // Search the full list so excluded apps reached through search can
        // still be launched.
        let Some(entry) = self.all_apps.iter().find(|a| a.exec == exec).cloned() else {
            return;
        };
        let name = self.display_name(&entry);
        match entry.launch() {
            Ok(()) => {
                if !self.settings.enabled("freeze-history")
                    && self.settings.enabled("enable-app-history")
                    && !self.is_excluded_from_history(&entry)
                {
                    self.history.record_launch(exec);
                    // The `query` column `QuerySearcher.knownIds` reads back.
                    self.history.record_launch_for_query(&self.query, exec);
                    self.save_history();
                }
                self.query.clear();
                self.show_all_apps = false;
                self.show_hidden = false;
                self.note_launch(exec);
                self.set_status(format!("Opened {}", name));
                if self.settings.enabled("hide-keyboard") {
                    self.surrender_search_focus = true;
                }
            }
            Err(error) => self.set_status(error),
        }
    }

    /// A launch changes two numbers on one app. The history view reads them
    /// from `apps` (`get_default_apps` keeps launched apps), so they are
    /// patched there and in `all_apps` -- not re-derived with a full index
    /// rebuild that normalizes every name again on the way out. The index
    /// does not need them: search ranking takes history from
    /// `SearchParams::known_ids`, resolved per query.
    fn note_launch(&mut self, exec: &str) {
        let count = self.history.get_launch_count(exec);
        let last = self.history.get_last_launched(exec);
        for app in self
            .all_apps
            .iter_mut()
            .chain(self.apps.iter_mut())
            .filter(|app| app.exec == exec)
        {
            app.launch_count = count;
            app.last_launched = last;
        }
        self.update_results();
    }

    fn launch_result(&mut self, index: usize) {
        if let Some(result) = self.results.get(index) {
            let exec = result.entry.exec.clone();
            self.launch_exec(&exec);
        }
    }

    /// Shown name of an entry, honoring the user's rename.
    fn display_name(&self, entry: &AppEntry) -> String {
        search::display_name(entry, &self.history.aliases)
    }

    /// Activate the selected result: launch apps or run its provider action.
    fn activate(&mut self, index: usize) {
        let action = match self.results.get(index) {
            Some(result) => result.action.clone(),
            None => return,
        };
        match action {
            ResultAction::Launch => self.launch_result(index),
            ResultAction::WebSearch { provider, query } => {
                let template = crate::providers::provider_template(
                    &provider,
                    self.settings.value("custom-search-provider-add"),
                )
                .unwrap_or_else(|| "https://duckduckgo.com/?q={}".to_string());
                let url = crate::providers::provider_url(&template, &query);
                match crate::providers::open_url(&url) {
                    Ok(()) => {
                        self.history.record_search(&query);
                        self.save_history();
                        self.set_status(format!("Searching {} for “{}”", provider, query));
                    }
                    Err(error) => self.set_status(error),
                }
                self.query.clear();
                self.update_results();
            }
            ResultAction::Exec { command } => match crate::providers::run_command(&command) {
                Ok(()) => {
                    self.history.record_exec(&command);
                    self.save_history();
                    self.set_status(format!("Ran {}", command));
                }
                Err(error) => self.set_status(error),
            },
            ResultAction::Timer { seconds } => {
                if self.timer.is_some() {
                    self.timer = None;
                    self.set_status("Timer cancelled");
                } else {
                    self.timer = Some((seconds, Instant::now()));
                    self.set_status(format!(
                        "Timer started: {}",
                        crate::providers::format_duration(seconds)
                    ));
                }
            }
            ResultAction::Copy { text } => {
                if crate::providers::copy_to_clipboard(&text) {
                    self.set_status(format!("Copied {}", text));
                } else {
                    self.set_status(format!("{} — clipboard helper not found", text));
                }
            }
            ResultAction::Setting { id } => self.focus_setting(&id),
            ResultAction::View(view) => {
                match view {
                    ResultView::History => {
                        self.show_all_apps = false;
                        self.show_hidden = false;
                        self.query.clear();
                    }
                    ResultView::AllApps => {
                        self.show_all_apps = true;
                        self.show_hidden = false;
                        self.query.clear();
                    }
                    ResultView::Excluded => {
                        self.show_all_apps = false;
                        self.show_hidden = true;
                        self.query.clear();
                        self.set_status("Hidden applications — activate to restore");
                    }
                    ResultView::Settings => self.screen = Screen::Settings,
                }
                self.selected_index = 0;
                self.update_results();
            }
            ResultAction::Excluded { exec } => {
                let entry = self.all_apps.iter().find(|e| e.exec == exec).cloned();
                if let Some(entry) = entry {
                    self.set_excluded_from_search(&entry, false);
                    self.set_status(format!("{} restored to results", self.display_name(&entry)));
                    self.rederive_apps();
                }
            }
        }
    }

    /// Open the settings screen focused on one preference (KISS' settings
    /// provider): the filter jumps straight to the matching row.
    fn focus_setting(&mut self, key: &str) {
        self.screen = Screen::Settings;
        self.settings_query = crate::settings::specs()
            .into_iter()
            .find(|spec| spec.key == key)
            .map(|spec| spec.title.to_string())
            .unwrap_or_else(|| key.to_string());
    }

    fn toggle_favorite_exec(&mut self, exec: &str) {
        let favorited = self.history.toggle_favorite(exec);
        let name = self.favorite_display_name(exec);
        self.save_history();
        self.rederive_apps();
        self.set_status(if favorited {
            format!("{name} was added to favorites")
        } else {
            format!("{name} was removed from favorites")
        });
    }

    fn set_status(&mut self, text: impl Into<String>) {
        self.status_message = Some((text.into(), Instant::now()));
    }

    /// Advance a running countdown, ringing the terminal bell when it ends.
    /// The status line doubles as the timer display.
    fn timer_tick(&mut self) {
        if let Some((total, started)) = self.timer {
            let elapsed = started.elapsed().as_secs();
            if elapsed >= total {
                self.timer = None;
                self.set_status("Timer finished");
                // Audible feedback, like the KISS timer notification.
                #[cfg(not(target_os = "android"))]
                println!("\u{7}");
            } else {
                let remaining = total - elapsed;
                self.set_status(format!(
                    "{} left — activate the timer row to cancel",
                    crate::providers::format_duration(remaining)
                ));
            }
        }
    }

    /// Persist history, surfacing write failures instead of discarding them.
    fn save_history(&mut self) {
        if let Err(err) = self.history.save() {
            log::error!("Failed to save history: {err}");
            self.set_status(format!("Could not save history: {err}"));
        }
    }

    /// Persist settings, surfacing write failures instead of discarding them.
    fn save_settings(&mut self) {
        // Whatever edits were waiting go out with this write.
        self.settings_dirty_at = None;
        if let Err(err) = self.settings.save() {
            log::error!("Failed to save settings: {err}");
            self.set_status(format!("Could not save settings: {err}"));
        }
    }

    /// A settings-screen edit: in effect at once, written once the user
    /// pauses. Every keystroke in a text setting and every frame of a number
    /// drag used to serialize and rewrite `settings.json` on the UI thread
    /// -- some 60 writes a second while dragging.
    fn mark_settings_dirty(&mut self) {
        self.settings_dirty_at = Some(Instant::now());
    }

    /// Write pending settings edits now (leaving the settings screen, or
    /// shutting down).
    fn flush_settings(&mut self) {
        if self.settings_dirty_at.is_some() {
            self.save_settings();
        }
    }

    /// Write pending settings edits once they have been quiet for
    /// [`SETTINGS_SAVE_DELAY`], and make sure a frame comes to do it.
    fn flush_settings_when_quiet(&mut self, ctx: &egui::Context) {
        let Some(at) = self.settings_dirty_at else {
            return;
        };
        let quiet = at.elapsed();
        if quiet >= SETTINGS_SAVE_DELAY {
            self.save_settings();
        } else {
            ctx.request_repaint_after(SETTINGS_SAVE_DELAY - quiet);
        }
    }

    /// Follow changes of the `window-mode` setting.
    fn sync_window_mode(&mut self, ctx: &egui::Context) {
        let wanted = WindowMode::from_settings(&self.settings);
        if wanted != self.window_mode {
            wanted.apply_to_window(ctx);
            self.window_mode = wanted;
        }
    }

    fn show_launcher(&mut self, ctx: &egui::Context, p: Palette) {
        let has_favorites = self.apps.iter().any(|app| app.is_favorite);
        let show_favorites_bar = has_favorites
            && self.settings.enabled("enable-favorites-bar")
            && !self.settings.enabled("favorites-hide");

        // Panels are laid out inside the insets reserved in `update`, so the
        // search bar sits right above the keyboard and stays pinned to the
        // bottom on every resize. They are painted with `p.panel`, which is
        // transparent whenever the wallpaper should show through.
        //
        // Both bottom panels size themselves to their content: egui keeps
        // each panel's measured rect and lays the next frame out at that
        // height. Fixed heights left blank bands: 16pt above the 56pt search
        // box in its 72pt panel and 14pt under the 44pt favorites row in its
        // 58pt one, which pushed the row off centre and opened a 44pt gap
        // above the search bar (#78). The margins are chosen so the row sits
        // midway: 10 (results) + 6 above it, 6 + 10 (search) below it. No
        // divider lines either: KISS draws none there.
        // The search panel's height is its content's, measured last frame:
        // the bar is laid out bottom-up so it never moves, and a content
        // sized panel cannot shrink around a bottom-up layout (its rect
        // keeps the top edge it reached), so it would keep the space a
        // status line once took.
        let search_id = egui::Id::new("launcher-search");
        let content_key = search_id.with("content-height");
        let measured = ctx.data(|d| d.get_temp::<f32>(content_key));
        let search_panel = egui::TopBottomPanel::bottom(search_id)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(p.panel)
                    .inner_margin(egui::Margin::same(10)),
            );
        let search_panel = match measured {
            Some(height) => search_panel.exact_height(height),
            None => search_panel,
        };
        search_panel.show(ctx, |ui| {
            let content = ui
                .with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    self.show_search_bar(ui, p);
                    if let Some((message, _)) = &self.status_message {
                        ui.label(RichText::new(message).size(11.0).color(p.dim));
                    }
                })
                .response
                .rect;
            let height = (content.height() + 20.0).ceil();
            if measured != Some(height) {
                ui.ctx().data_mut(|d| d.insert_temp(content_key, height));
                ui.ctx().request_repaint();
            }
        });

        if show_favorites_bar {
            egui::TopBottomPanel::bottom("launcher-favorites")
                .resizable(false)
                .show_separator_line(false)
                .frame(
                    egui::Frame::NONE
                        .fill(p.panel)
                        .inner_margin(egui::Margin::symmetric(10, 6)),
                )
                .show(ctx, |ui| self.show_favorites(ui, p));
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(p.panel)
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                // One scroll area, owned by the result list, so wheel ticks
                // can accumulate instead of being eaten by a parent scroller.
                self.show_results(ui, p);
            });
    }
}

/// How long settings edits must be quiet before they are written.
const SETTINGS_SAVE_DELAY: Duration = Duration::from_millis(500);

impl Drop for RissApp {
    /// The last edits of a session are not lost to the save delay.
    fn drop(&mut self) {
        self.flush_settings();
    }
}

impl eframe::App for RissApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Worker answers first, before anything is laid out: the frame paints
        // a cached list, it never searches or loads.
        self.poll_workers();
        // Back from an installer or a package manager: look for package
        // changes, KISS's `LauncherApps.Callback` without the callback.
        if ctx.input(|i| i.events.contains(&egui::Event::WindowFocused(true))) {
            self.reload_apps_if_changed();
        }
        self.tick_package_watch(ctx);
        let p = Palette::from_settings(&self.settings);
        self.apply_visuals(ctx, p);
        self.icons.begin_frame(ctx);
        self.handle_keys(ctx);
        if self.first_frame {
            self.first_frame = false;
            if self.settings.enabled("display-keyboard") {
                ctx.memory_mut(|m| m.request_focus(egui::Id::new("riss-search")));
            }
        }
        if self.surrender_search_focus {
            self.surrender_search_focus = false;
            ctx.memory_mut(|m| m.surrender_focus(egui::Id::new("riss-search")));
        }
        if self
            .status_message
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(3))
        {
            self.status_message = None;
        }
        if self
            .pending_uninstall
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > UNINSTALL_CONFIRM_WINDOW)
        {
            self.pending_uninstall = None;
        }
        self.timer_tick();
        self.flush_settings_when_quiet(ctx);
        if !self.startup_notes.is_empty() {
            let notes = std::mem::take(&mut self.startup_notes);
            self.set_status(notes.join(" • "));
        }
        #[cfg(not(target_os = "android"))]
        self.sync_window_mode(ctx);
        // Keep clear of the keyboard and system bars before any other layout.
        let insets = insets::current(ctx);
        #[cfg(not(target_os = "android"))]
        let insets = {
            let (keyboard, measured) = self.osk.update(ctx, &mut self.settings);
            if measured {
                self.save_settings();
            }
            insets.with_min_bottom(keyboard)
        };
        insets.reserve(ctx, p.bg);
        match self.screen {
            Screen::Launcher => self.show_launcher(ctx, p),
            Screen::Settings => self.show_settings(ctx, p),
            Screen::Favorites => self.show_favorites_screen(ctx, p),
        }
        // Icons need no repaint loop here: the decoder thread wakes the UI
        // when one is ready. A wheel fling still animates frame by frame.
        if self.fling_velocity.abs() > 1.0 {
            ctx.request_repaint();
        }
        if self.status_message.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// eframe clears the framebuffer with a nearly opaque dark grey, which
    /// would cover the home-screen wallpaper even when every panel is
    /// transparent — so clear with alpha 0 whenever the wallpaper shows
    /// through.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if colors::wallpaper_visible(&self.settings) {
            egui::Color32::TRANSPARENT.to_normalized_gamma_f32()
        } else {
            visuals.window_fill().to_normalized_gamma_f32()
        }
    }
}

pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    #[cfg(not(target_os = "android"))]
    let paths = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ];
    #[cfg(target_os = "android")]
    let paths = [
        "/system/fonts/Roboto-Regular.ttf",
        "/system/fonts/NotoSans-Regular.ttf",
        "/system/fonts/DroidSans.ttf",
    ];
    for path in paths {
        if let Ok(data) = std::fs::read(path) {
            fonts
                .font_data
                .insert("system".into(), egui::FontData::from_owned(data).into());
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "system".into());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

impl RissApp {
    /// Run the ported KISS search synchronously on the calling thread.
    ///
    /// Used by the modal favourites picker, which is not the live launcher
    /// path. It deliberately shares [`crate::kiss::searcher::Searcher`] with
    /// the worker so the two can never disagree about scoring or ordering.
    pub(crate) fn search_apps_now(&mut self, query: &str, max_results: usize) -> Vec<SearchResult> {
        let mut params = self.search_params();
        params.query = query.trim().to_string();
        params.max_results = max_results;
        let index = Arc::clone(&self.index);
        let Some(hits) = self.picker_searcher.search(&params, &index, || false) else {
            return Vec::new();
        };
        hits.iter()
            .filter_map(|hit| index.get(hit.index))
            .map(|item| SearchResult {
                entry: item.entry.clone(),
                score: 0,
                match_type: MatchType::Fuzzy,
                action: ResultAction::Launch,
            })
            .collect()
    }
}

/// Hooks used by `crate::tests::live_app` to drive the real application
/// object without a window.
///
/// Each one is a thin wrapper over the production call the UI makes, so a
/// test exercises the shipped code rather than a replica. They are
/// `#[cfg(test)]`, so none of this exists in a release build.
#[cfg(test)]
impl RissApp {
    /// What the provider-loading worker's answer does when it lands.
    pub(crate) fn install_apps_for_test(&mut self, entries: Vec<AppEntry>) {
        // The constructor started a real discovery of the host's installed
        // apps. Pin the list so that scan cannot land on top of the fixture.
        self.ignore_loader = true;
        self.apply_loaded_apps(entries);
    }

    /// What a keystroke in the search bar does.
    pub(crate) fn set_query_for_test(&mut self, query: &str) {
        self.query = query.to_string();
        self.update_results();
    }

    /// What the first statement of `eframe::App::update` does.
    pub(crate) fn poll_workers_for_test(&mut self) {
        self.poll_workers();
    }

    /// True while a submitted search has not yet been applied.
    pub(crate) fn search_pending_for_test(&self) -> bool {
        !self.query.trim().is_empty()
            && self.expected_search_generation != u64::MAX
            && self.applied_search_generation != self.expected_search_generation
    }

    pub(crate) fn result_names_for_test(&self) -> Vec<String> {
        self.results
            .iter()
            .filter(|r| r.action == ResultAction::Launch && !r.entry.is_virtual())
            .map(|r| r.entry.name.clone())
            .collect()
    }

    /// The highlighted pieces of the first row whose painted name is
    /// `name`, exactly as `show_result` would cut them.
    pub(crate) fn highlights_for_test(&self, name: &str) -> Vec<String> {
        let Some(index) = self
            .results
            .iter()
            .position(|r| self.display_name(&r.entry) == name)
        else {
            return Vec::new();
        };
        self.highlight_ranges(index, name)
            .iter()
            .map(|range| name[range.clone()].to_owned())
            .collect()
    }

    /// What hovering a row (or an arrow key) does to the selection.
    pub(crate) fn select_for_test(&mut self, index: usize) {
        self.selected_index = index;
    }

    pub(crate) fn selected_for_test(&self) -> usize {
        self.selected_index
    }

    pub(crate) fn result_is_favorite_for_test(&self, index: usize) -> bool {
        self.results[index].entry.is_favorite
    }

    /// What the star button does.
    pub(crate) fn toggle_favorite_for_test(&mut self, exec: &str) {
        self.history.toggle_favorite(exec);
        self.rederive_apps();
    }

    /// What a launch records.
    pub(crate) fn record_query_launch_for_test(&mut self, query: &str, exec: &str) {
        self.history.record_launch(exec);
        self.history.record_launch_for_query(query, exec);
        self.rederive_apps();
    }

    /// What the tag editor's Save does.
    pub(crate) fn save_tags_for_test(&mut self, exec: &str, tags: &[&str]) {
        self.save_tags(exec, tags.iter().map(|t| t.to_string()).collect());
    }

    /// What the rename editor's Save (or, with "", Reset) does.
    pub(crate) fn save_alias_for_test(&mut self, exec: &str, alias: &str) {
        self.save_alias(exec, alias.to_string());
    }

    /// What the row menu's "Reset usage rank" does.
    pub(crate) fn reset_rank_for_test(&mut self, exec: &str) {
        self.reset_rank(exec);
    }

    /// What the row menu's "Exclude from results" does.
    pub(crate) fn exclude_for_test(&mut self, exec: &str, excluded: bool) {
        let entry = self
            .all_apps
            .iter()
            .find(|a| a.exec == exec)
            .cloned()
            .expect("installed app");
        self.set_excluded_from_search(&entry, excluded);
        self.rederive_apps();
    }

    /// What a successful launch does, minus spawning the process.
    pub(crate) fn record_launch_for_test(&mut self, exec: &str) {
        self.history.record_launch(exec);
        self.note_launch(exec);
    }

    /// What activating a web search row remembers.
    pub(crate) fn record_search_for_test(&mut self, query: &str) {
        self.history.record_search(query);
    }

    /// Every row's text, provider rows included.
    pub(crate) fn row_names_for_test(&self) -> Vec<String> {
        self.results.iter().map(|r| r.entry.name.clone()).collect()
    }

    /// The usage stamped on the app the lists are built from.
    pub(crate) fn launch_count_for_test(&self, exec: &str) -> u32 {
        self.all_apps
            .iter()
            .find(|a| a.exec == exec)
            .map_or(0, |a| a.launch_count)
    }

    /// Execs in the visible (exclusion-filtered) list.
    pub(crate) fn visible_execs_for_test(&self) -> Vec<String> {
        self.apps.iter().map(|a| a.exec.clone()).collect()
    }

    /// How many package scans the app asked the loader for.
    pub(crate) fn loader_requests_for_test(&self) -> usize {
        self.loader_requests
    }

    /// What a successful Linux uninstall starts.
    pub(crate) fn watch_removal_for_test(&mut self, exec: &str) {
        self.watch_package_removal(exec);
    }

    /// Still looking for a started uninstall to take effect?
    pub(crate) fn watching_removal_for_test(&self) -> bool {
        self.package_watch.is_some()
    }

    /// One frame's package-watch step.
    pub(crate) fn tick_package_watch_for_test(&mut self, ctx: &egui::Context) {
        self.tick_package_watch(ctx);
    }

    /// What regaining window focus does.
    pub(crate) fn window_focused_for_test(&mut self) {
        self.reload_apps_if_changed();
    }

    /// What the settings screen does.
    pub(crate) fn set_setting_for_test(&mut self, key: &str, value: &str) {
        self.settings
            .values
            .insert(key.to_string(), value.to_string());
        self.invalidate_search_cache();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_and_every_forced_load_scans() {
        let now = Instant::now();
        let mut gate = ScanGate::default();
        assert!(gate.should_scan(false, Some(1), now), "nothing loaded yet");
        gate.record(Some(1), now);
        assert!(gate.should_scan(true, Some(1), now), "forced");
    }

    #[test]
    fn a_check_scans_only_when_the_token_moved() {
        let now = Instant::now();
        let mut gate = ScanGate::default();
        gate.record(Some(7), now);
        assert!(!gate.should_scan(false, Some(7), now + Duration::from_secs(3600)));
        assert!(gate.should_scan(false, Some(8), now));
    }

    #[test]
    fn checks_without_a_token_are_rate_limited() {
        // Android 5-7: no change counter, and focus returns every time the
        // user comes home. A rescan on each would be the old behaviour.
        let now = Instant::now();
        let mut gate = ScanGate::default();
        gate.record(None, now);
        assert!(!gate.should_scan(false, None, now + Duration::from_secs(1)));
        assert!(gate.should_scan(false, None, now + ScanGate::UNKNOWN_TOKEN_INTERVAL));
    }

    fn history_row(exec: &str, name: &str, favorite: bool) -> SearchResult {
        let mut entry = AppEntry::virtual_entry(name, "", exec);
        entry.is_favorite = favorite;
        SearchResult {
            entry,
            score: 0,
            match_type: MatchType::Fuzzy,
            action: ResultAction::Launch,
        }
    }

    #[test]
    fn recency_puts_most_recent_first() {
        let mut history = HistoryData::default();
        // A heavy old favorite must still lose to a light recent launch.
        for _ in 0..11 {
            history.record_launch_at("heavy-old", 1000);
        }
        history.record_launch_at("recent-light", 5000);
        let mut results = vec![
            history_row("heavy-old", "Heavy Old", true),
            history_row("recent-light", "Recent Light", false),
        ];
        RissApp::sort_history_results(
            &mut results,
            &history,
            HistoryMode::Recency,
            6000,
            false,
            &ExclusionList::default(),
        );
        assert_eq!(results[0].entry.exec, "recent-light");
        assert_eq!(results[1].entry.exec, "heavy-old");
    }

    #[test]
    fn hide_favorites_from_history_is_respected() {
        let mut history = HistoryData::default();
        history.record_launch_at("fav", 5000);
        history.record_launch_at("plain", 4000);
        let mut results = vec![
            history_row("fav", "Fav", true),
            history_row("plain", "Plain", false),
        ];
        RissApp::sort_history_results(
            &mut results,
            &history,
            HistoryMode::Recency,
            6000,
            true,
            &ExclusionList::default(),
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.exec, "plain");
    }

    /// `count` old, heavily used apps (every other one a favorite) plus one
    /// app launched once, just now: the exact shape of issue #22.
    fn heavy_apps_and_one_fresh(count: u64) -> (Vec<AppEntry>, HistoryData) {
        let mut history = HistoryData::default();
        let mut apps = Vec::new();
        for i in 0..count {
            let exec = format!("heavy-{i}");
            for _ in 0..10 {
                history.record_launch_at(&exec, 1_000 + i);
            }
            let mut entry = AppEntry::virtual_entry(&format!("Heavy {i}"), "", &exec);
            entry.launch_count = 10;
            entry.last_launched = 1_000 + i;
            entry.is_favorite = i % 2 == 0;
            apps.push(entry);
        }
        history.record_launch_at("fresh", 9_000);
        let mut fresh = AppEntry::virtual_entry("Fresh", "", "fresh");
        fresh.launch_count = 1;
        fresh.last_launched = 9_000;
        apps.push(fresh);
        (apps, history)
    }

    #[test]
    fn history_view_ranks_everything_before_the_display_limit() {
        // 30 heavier apps and a 20-row limit: ranking a pre-cut top 20
        // (favorites + lifetime count) could never surface "fresh".
        let (apps, history) = heavy_apps_and_one_fresh(30);
        let mut settings = SettingsData::default();
        // Favorites are hidden from history by default; show them here so
        // the fresh app has to beat favorites too, as #22 asks.
        settings
            .bools
            .insert("exclude-favorites-history".to_owned(), false);
        assert_eq!(settings.value("history-mode"), "recency");
        assert_eq!(settings.number("number-of-display-elements", 0), 20);

        let view = RissApp::history_view(&SearchEngine::new(), &apps, &history, &settings, 10_000);

        assert_eq!(view.len(), 20);
        assert_eq!(view[0].entry.exec, "fresh");
        // Then strictly newest first: heavy-29 was launched last among them.
        assert_eq!(view[1].entry.exec, "heavy-29");
    }

    #[test]
    fn history_view_filters_before_the_display_limit() {
        // 30 heavy apps, 15 of them favorites. Hiding favorites must leave
        // all 16 non-favorites, not whatever survived a favorites-first cut.
        let (apps, history) = heavy_apps_and_one_fresh(30);
        let mut settings = SettingsData::default();
        settings
            .bools
            .insert("exclude-favorites-history".to_owned(), true);

        let view = RissApp::history_view(&SearchEngine::new(), &apps, &history, &settings, 10_000);

        assert_eq!(view.len(), 16);
        assert!(view.iter().all(|row| !row.entry.is_favorite));
        assert_eq!(view[0].entry.exec, "fresh");
    }
}
