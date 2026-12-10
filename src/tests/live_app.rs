//! End-to-end tests of the **real `RissApp`**.
//!
//! `src/tests/live_search.rs` drives the search worker directly. This file
//! goes one layer out and drives the actual application object the binary
//! runs: the same constructor, the same `update_results`, the same
//! `poll_workers` the `eframe::App::update` body calls on every frame, the
//! same generation guards, and the same `self.results` the result list
//! paints from.
//!
//! What is *not* covered here is egui's painting itself (that is
//! `scripts/gui-assertions.sh`, which needs a compositor) and the platform
//! app discovery (`discover_apps` reads the host's `.desktop` files, which a
//! test must not depend on). Everything between those two boundaries is the
//! production path, unmodified.

#[cfg(target_os = "android")]
use crate::android_app_entry::AppEntry;
#[cfg(not(target_os = "android"))]
use crate::app_entry::AppEntry;
use crate::settings::SettingsData;
use crate::ui::RissApp;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn app_entry(name: &str, exec: &str) -> AppEntry {
    AppEntry {
        name: name.to_string(),
        comment: "a comment that must never be searchable".to_string(),
        exec: exec.to_string(),
        icon: String::new(),
        categories: vec!["Utility".to_string()],
        tags: Vec::new(),
        desktop_file: PathBuf::from("/usr/share/applications/x.desktop"),
        launch_count: 0,
        last_launched: 0,
        is_favorite: false,
        is_system: false,
    }
}

/// Keep `save_history` (which the edit paths below call, as the UI does)
/// away from the developer's real data directory.
fn isolate_storage() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("riss-live-app-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::env::set_var(crate::storage::DATA_DIR_ENV, &dir);
    });
}

/// Build the real app on a bare egui context and install a known app list
/// through the same entry point the loader thread's result takes.
fn launcher(entries: Vec<AppEntry>) -> RissApp {
    isolate_storage();
    let ctx = egui::Context::default();
    let mut app = RissApp::with_context(&ctx, SettingsData::default(), Vec::new());
    app.install_apps_for_test(entries);
    app
}

/// Type a query and pump frames until the worker's answer has been applied,
/// exactly as the UI does: `update_results` queues, `poll_workers` collects.
fn type_query(app: &mut RissApp, query: &str) -> Vec<String> {
    app.set_query_for_test(query);
    let deadline = Instant::now() + Duration::from_secs(10);
    let pending = app.search_pending_for_test();
    while Instant::now() < deadline {
        app.poll_workers_for_test();
        if !app.search_pending_for_test() || !pending {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    app.result_names_for_test()
}

fn sample() -> Vec<AppEntry> {
    vec![
        app_entry("Firefox", "firefox"),
        app_entry("Files", "files"),
        app_entry("Café Noir", "cafe"),
        app_entry("Visual-Studio", "vscode"),
        app_entry("VirtualBox", "vbox"),
        app_entry("Привет Мир", "privet"),
    ]
}

#[test]
fn the_launcher_shows_matches_for_a_typed_query() {
    let mut app = launcher(sample());
    let got = type_query(&mut app, "fire");
    assert!(
        got.iter().any(|n| n == "Firefox"),
        "the launcher painted {got:?}"
    );
}

#[test]
fn the_launcher_finds_an_accented_name_without_the_accent() {
    // The user-visible bug this port fixes: on `main`, `to_lowercase`
    // folding meant "cafe" could not find "Café".
    let mut app = launcher(sample());
    let got = type_query(&mut app, "cafe");
    assert!(
        got.iter().any(|n| n == "Café Noir"),
        "\"cafe\" must find \"Café Noir\"; painted {got:?}"
    );
}

#[test]
fn the_launcher_finds_a_hyphenated_name_without_the_hyphen() {
    let mut app = launcher(sample());
    let got = type_query(&mut app, "visualstudio");
    assert!(
        got.iter().any(|n| n == "Visual-Studio"),
        "\"visualstudio\" must find \"Visual-Studio\"; painted {got:?}"
    );
}

#[test]
fn the_launcher_matches_camel_case_initials() {
    let mut app = launcher(sample());
    let got = type_query(&mut app, "vb");
    assert_eq!(
        got.first().map(String::as_str),
        Some("VirtualBox"),
        "painted {got:?}"
    );
}

#[test]
fn the_launcher_matches_a_cyrillic_name() {
    let mut app = launcher(sample());
    let got = type_query(&mut app, "мир");
    assert!(got.iter().any(|n| n == "Привет Мир"), "painted {got:?}");
}

#[test]
fn the_launcher_does_not_match_the_comment_or_the_category() {
    // KISS's AppProvider matches the name and the tags. The old RISS path
    // folded the comment and the freedesktop categories into one haystack,
    // so "utility" matched the whole drawer.
    let mut app = launcher(sample());
    assert!(
        type_query(&mut app, "utility").is_empty(),
        "categories must not be searchable"
    );
    assert!(
        type_query(&mut app, "searchable").is_empty(),
        "comments must not be searchable"
    );
}

#[test]
fn clearing_the_query_returns_to_the_default_list() {
    let mut app = launcher(sample());
    assert!(!type_query(&mut app, "fire").is_empty());
    let empty = type_query(&mut app, "");
    // The no-query list only holds launched/favourite apps, and this fixture
    // has neither, so it is empty -- but crucially the search results are
    // gone rather than left stranded on screen.
    assert!(empty.is_empty(), "painted {empty:?}");
}

#[test]
fn rapid_typing_leaves_the_launcher_showing_the_last_query() {
    let mut entries = sample();
    for i in 0..3000 {
        entries.push(app_entry(&format!("Filler {i:04}"), &format!("f{i}")));
    }
    let mut app = launcher(entries);
    // Eight keystrokes with no pumping in between: the UI thread never waits
    // for the worker, so this is what a fast typist actually produces.
    for q in ["f", "fi", "fir", "fire", "firef", "firefo", "firefox"] {
        app.set_query_for_test(q);
    }
    let got = type_query(&mut app, "firefox");
    assert_eq!(
        got.first().map(String::as_str),
        Some("Firefox"),
        "the last query must win; painted {got:?}"
    );
}

#[test]
fn a_reload_while_typing_cannot_strand_the_list() {
    let mut app = launcher(sample());
    app.set_query_for_test("fi");
    // The package set changes mid-search, as a package manager would do.
    app.install_apps_for_test(vec![
        app_entry("Fish", "fish"),
        app_entry("Firefox", "firefox"),
    ]);
    let got = type_query(&mut app, "fi");
    assert!(!got.is_empty(), "the list must recover, painted {got:?}");
    for name in &got {
        assert!(
            name == "Fish" || name == "Firefox",
            "a row survived from the replaced app list: {name:?}"
        );
    }
}

/// KISS `Result.displayHighlighted`: the letters the query matched are
/// what the row paints in the accent colour, cut on the name the user sees
/// (accents and dashes included), and an app that does not match has none.
#[test]
fn the_typed_letters_are_highlighted_on_the_painted_row() {
    let mut app = launcher(sample());
    type_query(&mut app, "cafe");
    assert_eq!(app.highlights_for_test("Café Noir"), ["Café"]);

    type_query(&mut app, "visualst");
    assert_eq!(app.highlights_for_test("Visual-Studio"), ["Visual-St"]);

    type_query(&mut app, "fi");
    assert_eq!(app.highlights_for_test("Files"), ["Fi"]);
    assert_eq!(app.highlights_for_test("Firefox"), ["Fi"]);

    type_query(&mut app, "при");
    assert_eq!(app.highlights_for_test("Привет Мир"), ["При"]);

    // A renamed app highlights the name it is shown (and found) under.
    app.save_alias_for_test("vbox", "Panda Box");
    type_query(&mut app, "panda");
    assert_eq!(app.highlights_for_test("Panda Box"), ["Panda"]);

    // Back to the no-query list: nothing is highlighted.
    type_query(&mut app, "");
    assert!(app.highlights_for_test("Firefox").is_empty());
}

/// Enter after typing launches the best match: a row the pointer rested on
/// under an earlier query (hover selects) must not stay selected.
#[test]
fn a_new_query_selects_its_best_match() {
    let mut app = launcher(sample());
    type_query(&mut app, "f");
    app.select_for_test(1);
    type_query(&mut app, "fi");
    assert_eq!(
        app.selected_for_test(),
        0,
        "a new query selects its best match"
    );

    app.select_for_test(1);
    // The same query answered again (a reload, a setting change).
    type_query(&mut app, "fi");
    assert_eq!(
        app.selected_for_test(),
        1,
        "a rebuild of the same query keeps the selection"
    );
}

#[test]
fn highlighting_follows_its_setting() {
    let mut app = launcher(sample());
    app.set_setting_for_test("pref-result-highlighting", "");
    type_query(&mut app, "fire");
    assert!(
        app.highlights_for_test("Firefox").is_empty(),
        "an empty style set means no highlighting, as upstream"
    );
    app.set_setting_for_test("pref-result-highlighting", "underline,italic");
    type_query(&mut app, "fire");
    assert_eq!(app.highlights_for_test("Firefox"), ["Fire"]);
}

#[test]
fn favouriting_an_app_is_visible_on_the_painted_row() {
    // Regression guard for a bug introduced by this very change: the painted
    // rows come from the search index, so a mutation that updated only
    // `all_apps`/`apps` left the row showing stale state.
    let mut app = launcher(sample());
    assert_eq!(type_query(&mut app, "fire").len(), 1);
    assert!(!app.result_is_favorite_for_test(0));

    app.toggle_favorite_for_test("firefox");
    let got = type_query(&mut app, "fire");
    assert_eq!(got.len(), 1);
    assert!(
        app.result_is_favorite_for_test(0),
        "the star must reach the painted row without a disk rescan"
    );
}

#[test]
fn launching_an_app_teaches_the_next_search_of_that_query() {
    let mut app = launcher(sample());
    // "fi" ties Files and Firefox, so the name tie-break puts Files first.
    assert_eq!(type_query(&mut app, "fi")[0], "Files");

    // The user picks Firefox for this query; KISS records the query
    // alongside the launch and QuerySearcher boosts it next time.
    app.record_query_launch_for_test("fi", "firefox");
    assert_eq!(
        type_query(&mut app, "fi")[0],
        "Firefox",
        "the remembered choice must come back first"
    );
    // ... and only for that query.
    assert_eq!(type_query(&mut app, "fil")[0], "Files");
}

#[test]
fn the_result_limit_setting_reaches_the_live_list() {
    let entries: Vec<AppEntry> = (0..40)
        .map(|i| app_entry(&format!("App {i:02}"), &format!("a{i}")))
        .collect();
    let mut app = launcher(entries);
    assert_eq!(type_query(&mut app, "app").len(), 20, "the XML default");

    app.set_setting_for_test("number-of-display-elements", "5");
    assert_eq!(type_query(&mut app, "app").len(), 5);

    // Upstream parses through Double and truncates.
    app.set_setting_for_test("number-of-display-elements", "7.9");
    assert_eq!(type_query(&mut app, "app").len(), 7);

    // A broken preference falls back to DEFAULT_MAX_RESULTS = 50.
    app.set_setting_for_test("number-of-display-elements", "nonsense");
    assert_eq!(type_query(&mut app, "app").len(), 40);
}

// --- #58: user-data edits are visible at once and never rescan -----------
//
// KISS edits the in-memory pojo and reloads `AppProvider` only from
// `LauncherApps.Callback`. Each test below checks both halves: the edit
// reaches the painted list immediately, and the loader was not asked for a
// package scan (`loader_requests_for_test` counts every request after the
// constructor's initial one).
//
// These paths save history, as the UI does, and every launcher loads it at
// construction. So each test uses execs no other test uses: an alias saved
// here must not rename the `firefox` another test is searching for.

fn tagged(name: &str, exec: &str, tags: &[&str]) -> AppEntry {
    let mut entry = app_entry(name, exec);
    entry.tags = tags.iter().map(|t| t.to_string()).collect();
    entry
}

/// `sample()` with every exec suffixed, so the history a test writes cannot
/// leak into another test's launcher.
fn sample_for(test: &str) -> Vec<AppEntry> {
    sample()
        .into_iter()
        .map(|mut entry| {
            entry.exec = format!("{}-{test}", entry.exec);
            entry
        })
        .collect()
}

#[test]
fn a_saved_tag_is_searchable_at_once_and_clearing_it_restores_the_discovered_tags() {
    let mut app = launcher(vec![
        tagged("Firefox", "firefox-tags", &["web"]),
        app_entry("Files", "files-tags"),
    ]);
    let scans = app.loader_requests_for_test();
    assert_eq!(type_query(&mut app, "web"), ["Firefox"], "discovered tag");

    app.save_tags_for_test("firefox-tags", &["surfboard"]);
    assert_eq!(type_query(&mut app, "surfboard"), ["Firefox"]);
    assert!(
        type_query(&mut app, "web").is_empty(),
        "custom tags replace the discovered ones"
    );

    // Clearing the custom tags must bring the discovered tag back. An
    // in-place overlay of `all_apps` cannot do this: the discovered value
    // is gone once it has been overwritten.
    app.save_tags_for_test("firefox-tags", &[]);
    assert_eq!(type_query(&mut app, "web"), ["Firefox"]);
    assert!(type_query(&mut app, "surfboard").is_empty());

    assert_eq!(
        app.loader_requests_for_test(),
        scans,
        "a tag edit must not rescan the installed packages"
    );
}

#[test]
fn a_rename_is_searchable_at_once_and_reset_restores_the_discovered_name() {
    let mut app = launcher(sample_for("alias"));
    let scans = app.loader_requests_for_test();

    app.save_alias_for_test("firefox-alias", "Panda Browser");
    assert_eq!(type_query(&mut app, "panda"), ["Panda Browser"]);
    assert!(
        !type_query(&mut app, "fire").contains(&"Firefox".to_string()),
        "the old name must be gone from the list"
    );

    app.save_alias_for_test("firefox-alias", "");
    assert_eq!(type_query(&mut app, "firefox"), ["Firefox"]);
    assert!(type_query(&mut app, "panda").is_empty());

    assert_eq!(app.loader_requests_for_test(), scans);
}

#[test]
fn launch_count_and_reset_rank_update_without_a_rescan() {
    let mut app = launcher(sample_for("rank"));
    let scans = app.loader_requests_for_test();

    app.record_launch_for_test("files-rank");
    app.record_launch_for_test("files-rank");
    assert_eq!(app.launch_count_for_test("files-rank"), 2);
    // The default (no-query) list is the history view: the launched app is
    // on it straight away.
    assert_eq!(type_query(&mut app, ""), ["Files"]);

    app.reset_rank_for_test("files-rank");
    assert_eq!(app.launch_count_for_test("files-rank"), 0);
    assert!(
        type_query(&mut app, "").is_empty(),
        "a reset rank leaves the history view at once"
    );

    assert_eq!(app.loader_requests_for_test(), scans);
}

#[test]
fn excluding_and_restoring_an_app_needs_no_rescan() {
    let mut app = launcher(sample_for("exclude"));
    let scans = app.loader_requests_for_test();

    app.exclude_for_test("vbox-exclude", true);
    assert!(!app
        .visible_execs_for_test()
        .contains(&"vbox-exclude".to_string()));
    app.exclude_for_test("vbox-exclude", false);
    assert!(app
        .visible_execs_for_test()
        .contains(&"vbox-exclude".to_string()));

    assert_eq!(app.loader_requests_for_test(), scans);
}

#[test]
fn edits_survive_a_real_package_reload() {
    // The user data lives in history, not in the cached list: a rescan that
    // lands after an edit must re-apply it, not wipe it.
    let mut app = launcher(sample_for("reload"));
    app.save_alias_for_test("firefox-reload", "Panda Browser");
    app.save_tags_for_test("files-reload", &["cabinet"]);
    app.install_apps_for_test(sample_for("reload"));
    assert_eq!(type_query(&mut app, "panda"), ["Panda Browser"]);
    assert_eq!(type_query(&mut app, "cabinet"), ["Files"]);
}

#[test]
fn regaining_focus_only_asks_the_loader_for_a_change_check() {
    let mut app = launcher(sample_for("focus"));
    let scans = app.loader_requests_for_test();
    app.window_focused_for_test();
    assert_eq!(app.loader_requests_for_test(), scans + 1);
}

#[test]
fn a_started_uninstall_is_watched_until_the_app_is_gone() {
    let mut app = launcher(sample_for("watch"));
    let ctx = egui::Context::default();
    let scans = app.loader_requests_for_test();
    app.watch_removal_for_test("vbox-watch");

    // Checks are paced: two frames in a row ask the loader once.
    app.tick_package_watch_for_test(&ctx);
    app.tick_package_watch_for_test(&ctx);
    assert_eq!(app.loader_requests_for_test(), scans + 1);

    // A scan that still lists the app keeps the watch going ...
    app.install_apps_for_test(sample_for("watch"));
    assert!(app.watching_removal_for_test());
    // ... and the one without it ends the watch.
    let remaining: Vec<AppEntry> = sample_for("watch")
        .into_iter()
        .filter(|a| a.exec != "vbox-watch")
        .collect();
    app.install_apps_for_test(remaining);
    assert!(!app.watching_removal_for_test());
}

/// Excluding an app from history by its name (the setting is free text)
/// must take it off the history view, not only stop recording it.
#[test]
fn an_app_excluded_from_history_by_name_leaves_the_history_view() {
    let mut app = launcher(sample_for("history-name"));
    app.record_launch_for_test("files-history-name");
    assert_eq!(type_query(&mut app, ""), ["Files"]);
    app.set_setting_for_test("edit-excluded-from-history-apps", "files");
    assert!(
        type_query(&mut app, "").is_empty(),
        "excluded by name, still shown in history"
    );
}

/// A remembered web search is offered once, and highlights what was typed.
#[test]
fn a_past_web_search_is_offered_once_with_the_typed_letters_highlighted() {
    let mut app = launcher(sample());
    app.record_search_for_test("rust book");

    type_query(&mut app, "rust book");
    let rows = app.row_names_for_test();
    assert!(
        rows.contains(&"Search DuckDuckGo for “rust book”".to_string()),
        "{rows:?}"
    );
    assert!(
        !rows.contains(&"rust book".to_string()),
        "the remembered search duplicated the web search row: {rows:?}"
    );

    type_query(&mut app, "rus");
    let rows = app.row_names_for_test();
    assert!(rows.contains(&"rust book".to_string()), "{rows:?}");
    assert_eq!(app.highlights_for_test("rust book"), ["rus"]);
    assert_eq!(
        app.highlights_for_test("Search DuckDuckGo for “rus”"),
        ["rus"]
    );
}
