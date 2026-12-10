# Why KISS scrolls faster than RISS, even in Java

Compared with [Neamar/KISS](https://github.com/Neamar/KISS). The human's report is scroll latency, not search ranking. Ranking (`#21`) and the icon decode budget already landed on main (`c9dfcf9`). The remaining stall is the one KISS never had.

## What the original does

`RecordAdapter.getView` is called by Android `ListView` for the children on screen, with a recycled `convertView`. A flick of a 400-app drawer builds about a dozen rows. `IconsHandler` memoizes the drawable and writes a PNG cache; it does not decode the drawer in the frame the finger moves.

`AbsListView` / `OverScroller` accumulates fling velocity. A second swipe adds. The cap is thousands of pixels per second. egui's `ScrollArea` replaces velocity on pointer-up and damps it at 1000 px/s², and a wheel line is a fixed 40px (`#35`).

A launch does not rescan packages. `AppProvider` reloads from `LauncherApps.Callback`. The click updates the pojo and the history table.

Search, for the record, is also off the UI thread (`Searcher` on `SEARCH_THREAD`), against names folded once (`StringNormalizer`, ASCII skips `Normalizer.normalize`), into a `PriorityQueue` capped at the display limit. That is why a keystroke is cheap. It is not why a flick is cheap. This branch does not replace the ranking `#68` just landed.

## What this branch changes

`graft/ibis`, based on `c9dfcf9`. Not `main`, not `build`.

- The result list uses `ScrollArea::show_rows`. Only the visible pitch is built. The old path cloned every `SearchResult` and called `show_result` for all of them on every frame, so a flick paid for widgets the user could not see. That is the latency IconCache cannot remove: the decode budget was already there, the widget build was not.
- Wheel input on that list is a fling (`src/ui/fling.rs`). Successive ticks add, opposite direction replaces, cap 9000 px/s, friction 380 px/s². Drag stays with egui so touch scrolling is not reimplemented. `line_scroll_speed` elsewhere is 96.
- Launch, favorite toggle, reset rank, and clear-history stamp both `all_apps` and `apps` via `reapply_usage()` and do not call `discover_apps()`. Uninstall, exclusion, rename, and icon changes still reload, because those change the discovered set.

Arrow keys scroll the highlighted row into the virtual window, which a full layout used to do by accident.

## Second pass: the work KISS does off the UI thread, or not at all

Same comparison against [Neamar/KISS](https://github.com/Neamar/KISS), four places where RISS still paid for something KISS never pays for.

### Icons are decoded on a worker, not in the frame

`ResultView.setImageAsync` runs `AsyncSetImage`: the row binds with a placeholder, the drawable arrives from an `AsyncTask`. RISS had a decode *budget* instead — up to six decodes per frame, but on the UI thread. On Linux one decode is an icon-theme walk (a few hundred `stat` calls) plus a PNG decode or an SVG rasterisation; on Android it is a JNI drawable render. A flick through unseen icons paid for them in dropped frames.

`src/ui/icons.rs` now has one decoder thread (`riss-icons`). The frame only queues a request and uploads finished pixels; the decoder wakes the UI with `request_repaint` when an icon lands, so the old "repaint again while icons are pending" loop is gone. Requests are a stack: the newest is decoded first, so the rows on screen after a fling beat the rows it flew past (KISS gets this by cancelling the task of a recycled row). `clear()` bumps an epoch, so a decode started before a custom-icon change cannot install the old picture. When a rescan lands (a package really changed), `refresh()` re-decodes the visible icons in the background but keeps the old picture until the new one arrives — an updated app can ship a new icon under the same key, and a newly installed one can provide an icon that was missing. The decoder thread is attached to the JVM once (`attach_current_thread_permanently`), not once per icon.

### Edits re-derive in memory, they do not rescan

KISS edits the pojo (`Pojo.setName`, `PojoWithTags.setTags`, `AppPojo.setExcluded`) and reloads `AppProvider` only from `LauncherApps.Callback`. RISS called `reload_apps()` — a full XDG walk, or a JNI round trip per package — for tag, alias and icon edits, favorite add/remove/move, exclusion toggles, leaving Settings, settings reset and backup import. A favorite **drag** rescanned for every slot the finger crossed. The edit was not visible until that scan came back.

`RissApp` now keeps the loader's raw answer (`discovered`) and `rederive_apps()` rebuilds `all_apps`, `apps` and the index from it plus history, with no I/O. Starting from the raw list is what makes an edit reversible: clearing custom tags or resetting an alias brings back the *discovered* value (#58). Favorite moves need nothing at all — the bar reads `history.favorites` directly. Only a Linux uninstall still forces a rescan. Because the package manager is spawned and not awaited (and a `pkexec` prompt may never take focus), that rescan can run before anything was removed; the launcher keeps checking the token once a second, for up to two minutes, until the app is gone. `src/tests/live_app.rs` checks each edit against the real `RissApp`: visible at once, and zero loader requests.

### Rescan only when a package changed

Without a callback, a launcher either rescans too often or misses installs (#20; launches stopped rescanning in the first pass, so on Android a new app did not appear until restart). The loader now reads a cheap package-state token first and skips the scan when it has not moved:

- Linux: a hash of the application directories' mtimes *and* each `.desktop` file's mtime. Installs and removals add or delete a file, which updates its directory; an in-place edit (a text editor saving into `~/.local/share/applications`, a Flatpak update behind an export symlink) only updates the file. A `stat` per file, on the loader thread, instead of parsing every file.
- Android 8+: `PackageManager`'s change sequence number, asked incrementally — `getChangedPackages(last)` returns `null` when nothing changed since the last answer, so the usual check builds no list on the Java side.
- Android 5–7 has no such counter. The token is unknown, so a check is a full rescan; those checks are rate-limited to one per five seconds so coming home repeatedly does not rescan every time.

The token is read *before* the scan, so a package installed while a scan runs moves the platform's token past the stored one and is found by the next check. A check that finds nothing answers "no change", and that answer never replaces a real scan that landed in the same frame (`AppLoader::poll_where`) — the first focus event arrives while the startup scan is still running.

The check runs when the window regains focus — when the user comes back from an installer (winit maps Android's `GainedFocus` to the same event) — and on the loader thread. `XDG_DATA_DIRS` usually repeats `/usr/share`, so the application directories are also de-duplicated: `/usr/share/applications` used to be walked and parsed twice per scan.

### Android discovery is one query, and does not hold the UI hostage

- `queryIntentActivities(MAIN/LAUNCHER)` replaces `getInstalledApplications` + `getLaunchIntentForPackage` per package (a binder round trip each, each one running two intent resolutions in the package manager). It is the one-call equivalent of KISS's `LauncherApps.getActivityList`, available on every API level RISS supports, and it returns only launchable activities. Labels come from `ResolveInfo.loadLabel`, the label KISS shows. The old walk stays as a fallback.
- Each entry is read inside its own JNI local frame. The old loop leaked several local references per package and could overflow the local reference table on a phone with many packages.
- `get_android_app()` returned the `MutexGuard`, and discovery held it for the whole package walk on the loader thread — while the UI thread takes the same lock every frame for the window insets. The "background" loader froze the UI for as long as it ran. It now clones the `AndroidApp` handle and releases the lock at once.

Not verified here: an on-device run. The Android changes are compile-checked by CI (`cargo check --target aarch64-linux-android --all-targets`); the JNI signatures are the documented framework ones.
