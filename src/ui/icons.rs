use eframe::egui::{self, Color32, Pos2, Shape, Stroke, Vec2};

/// Bottom-bar icons in the style of KISS for Android (`main.xml`), with one
/// deliberate deviation: the settings button is a cog, not KISS's kebab
/// (`dots.xml`).
///
/// * `Kiss` — the ring from `ic_launcher_white.xml`, tinted with the
///   primary/accent color (white on the all-apps "kiss bar"). A filled center
///   dot appears only in all-apps mode. Opens the app list.
/// * `Cog` — settings gear, tinted with the search (text) color. Opens
///   settings.
/// * `Clear` — the X from `ic_close.xml`, tinted with the search color.
///   Clears the query.
///
/// All geometry is expressed in a 24px glyph box (KISS's 24dp viewport)
/// centered in the 44px touch target. The box origin is snapped to whole
/// pixels so integer geometry lands on integer pixels; egui adds ~1px of
/// feathering around every shape on top of that.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BarIcon {
    Kiss,
    Cog,
    Clear,
}

/// Translucent wash for the ripple behind the glyph, from an opaque theme
/// color. Unlike [`Color32::gamma_multiply`] (which keeps alpha at 255 and
/// paints an opaque blob), this puts the darkness in the alpha channel;
/// `Color32` stores premultiplied channels, so the wash renders correctly
/// under egui's blending.
fn feedback_fill(base: Color32, alpha: u8) -> Color32 {
    debug_assert_eq!(base.a(), 255);
    Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), alpha)
}

/// One cog tooth: a flat-cut trapezoid rooted under the hub ring (r ≈ 5) and
/// reaching r = 10.5 at the tip, pointing in the `angle` direction (0 = up).
fn cog_tooth(center: Pos2, angle: f32) -> Vec<Pos2> {
    let (sin, cos) = angle.sin_cos();
    let rotate = |x: f32, y: f32| center + Vec2::new(x * cos - y * sin, x * sin + y * cos);
    vec![
        rotate(-2.3, -4.5),
        rotate(-1.8, -10.5),
        rotate(1.8, -10.5),
        rotate(2.3, -4.5),
    ]
}

/// KISS-style icon button: a 44x44 touch target with a vector glyph painted
/// via the egui painter instead of a font-dependent unicode character.
///
/// `icon_color` is the glyph color picked by the caller (accent for the
/// Kiss ring, white on the all-apps bar, text color otherwise); hover/press
/// feedback is a translucent wash of the same color.
/// `show_glyph` implements KISS `pref-hide-circle`: the touch target stays
/// clickable, only the glyph is hidden. Hiding applies to the launcher circle
/// alone — the settings cog and the clear (X) button keep their glyph, because
/// KISS hides the circle and not the bar's other buttons (issue #55).
/// `show_kiss_dot` controls whether the Kiss ring's center dot is shown
/// (all-apps mode only).
/// Which glyphs the `pref-hide-circle` setting suppresses: the launcher circle
/// only. Extracted from `bar_icon_button` so the rule has a test that can
/// actually fail — the variant that existed on the `build` branch recomputed the
/// rule from local booleans inside the test body, so it passed no matter what
/// the widget did.
fn glyph_visible(icon: BarIcon, show_glyph: bool) -> bool {
    show_glyph || !matches!(icon, BarIcon::Kiss)
}

pub(super) fn bar_icon_button(
    ui: &mut egui::Ui,
    icon: BarIcon,
    icon_color: Color32,
    tooltip: &str,
    show_glyph: bool,
    show_kiss_dot: bool,
) -> egui::Response {
    let size = Vec2::splat(44.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let response = response
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();

        // 24px glyph box centered in the target, snapped to whole pixels.
        let origin = (rect.center() - Vec2::splat(12.0)).round();
        let center = origin + Vec2::splat(12.0);

        // KISS uses a ripple (`selectableItemBackground`); approximate it
        // with a translucent disc. Pressed wins over hover because a touch
        // tap also reports hover.
        if response.is_pointer_button_down_on() {
            painter.circle_filled(center, 17.0, feedback_fill(icon_color, 55));
        } else if response.hovered() {
            painter.circle_filled(center, 17.0, feedback_fill(icon_color, 30));
        }

        if glyph_visible(icon, show_glyph) {
            match icon {
                BarIcon::Kiss => {
                    // `ic_launcher_white.xml`: outer diameter is 87% of the
                    // box, stroke 14%. r=9, w=3 (Ø 87.5%, stroke 12.5%) is
                    // the closest whole-pixel match. Keep the ring hollow
                    // outside all-apps mode, and add a filled center dot in
                    // all-apps mode.
                    painter.circle_stroke(center, 9.0, Stroke::new(3.0_f32, icon_color));
                    if show_kiss_dot {
                        painter.circle_filled(center, 5.0, icon_color);
                    }
                }
                BarIcon::Cog => {
                    // Hollow hub ring with six flat-cut teeth. Outer extent
                    // (Ø 21) matches the Kiss ring.
                    painter.circle_stroke(center, 5.5, Stroke::new(3.0_f32, icon_color));
                    for i in 0..6 {
                        let angle = i as f32 * std::f32::consts::FRAC_PI_3;
                        let tooth = cog_tooth(center, angle);
                        painter.add(Shape::convex_polygon(tooth, icon_color, Stroke::NONE));
                    }
                }
                BarIcon::Clear => {
                    // `ic_close.xml` (viewBox 960, ÷40): a filled 12-gon
                    // with flat-cut tips and ~8%-wide arms — the union of its
                    // two diagonal bars. epaint 0.32 fan-fills closed paths
                    // (convex only), so each bar is drawn as its own quad.
                    let sw_ne = vec![
                        origin + Vec2::new(17.6, 5.0),
                        origin + Vec2::new(19.0, 6.4),
                        origin + Vec2::new(6.4, 19.0),
                        origin + Vec2::new(5.0, 17.6),
                    ];
                    let nw_se = vec![
                        origin + Vec2::new(6.4, 5.0),
                        origin + Vec2::new(19.0, 17.6),
                        origin + Vec2::new(17.6, 19.0),
                        origin + Vec2::new(5.0, 6.4),
                    ];
                    for bar in [sw_ne, nw_se] {
                        painter.add(Shape::convex_polygon(bar, icon_color, Stroke::NONE));
                    }
                }
            }
        }
    }

    response
}

#[cfg(test)]
mod tests {
    #[test]
    fn hide_circle_suppresses_only_the_launcher_circle() {
        // The rule lives in glyph_visible so this can fail: the variant on the
        // build branch recomputed the condition from local booleans and passed
        // whatever the widget did.
        for icon in [BarIcon::Cog, BarIcon::Clear] {
            assert!(
                glyph_visible(icon, false),
                "the cog and clear glyphs must survive pref-hide-circle (#55)"
            );
        }
        assert!(
            !glyph_visible(BarIcon::Kiss, false),
            "hiding the circle means the circle is not drawn"
        );
        for icon in [BarIcon::Kiss, BarIcon::Cog, BarIcon::Clear] {
            assert!(
                glyph_visible(icon, true),
                "everything is drawn when the setting is off"
            );
        }
    }

    use super::*;

    #[test]
    fn feedback_fill_makes_a_translucent_wash() {
        let c = feedback_fill(Color32::from_rgb(10, 20, 30), 55);
        // The point of the helper: a real alpha value, not an opaque blob.
        assert_eq!(c.a(), 55);
        // `Color32` stores premultiplied channels, so the wash is darker
        // than the opaque base while keeping its hue.
        assert!(c.r() < 10);
        assert!(c.g() < 20);
        assert!(c.b() < 30);
    }

    #[test]
    fn cog_teeth_reach_the_ring_and_stay_in_the_box() {
        let center = Pos2::new(12.0, 12.0);
        for i in 0..6 {
            let angle = i as f32 * std::f32::consts::FRAC_PI_3;
            for p in cog_tooth(center, angle) {
                let r = (p - center).length();
                // Roots tuck under the hub ring (r 4-7), tips stop just
                // short of the 24px glyph box (max r = 12).
                assert!(r >= 4.0);
                assert!(r <= 11.0);
            }
        }
    }
}

// The icon cache. Picked from PR #47 (022f224) as a name-keyed cache with a
// per-frame decode budget; decoding has since moved off the UI thread.
//
// KISS never decodes an icon in the frame a finger moves:
// `ResultView.setImageAsync` hands the work to an `AsyncTask`
// (`AsyncSetImage`), the row shows a placeholder, and the drawable is set when
// the task finishes. The budget RISS had instead still ran up to six decodes
// on the UI thread per frame -- on Linux each one an icon-theme walk of a few
// hundred `stat` calls plus a PNG decode or an SVG rasterisation, on Android
// a JNI drawable render -- so a flick through a drawer of unseen icons paid
// for them in dropped frames. Now the UI thread only queues a request and
// uploads finished pixels; one decoder thread does the rest.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui::{ColorImage, TextureHandle, TextureId};

#[cfg(target_os = "android")]
use crate::android_app_entry::{self as app_entry, AppEntry, IconPixels};
#[cfg(not(target_os = "android"))]
use crate::app_entry::{self, AppEntry, IconPixels};

/// The decode function: `app_entry::load_icon_rgba` in production.
type IconLoader = Arc<dyn Fn(&AppEntry) -> Option<IconPixels> + Send + Sync>;

/// One decode request.
struct IconJob {
    key: String,
    entry: AppEntry,
    epoch: u64,
}

/// One decode answer. `pixels` is `None` when the icon does not exist.
struct IconDone {
    key: String,
    epoch: u64,
    pixels: Option<IconPixels>,
}

/// Requests waiting for the decoder, newest last.
#[derive(Default)]
struct JobQueue {
    jobs: Vec<IconJob>,
    shutdown: bool,
}

/// The decoder thread and its two queues.
///
/// Requests form a *stack*: the decoder always takes the newest one. During
/// a fling the rows requested last are the rows on screen now, so they are
/// decoded before rows the list has already scrolled past -- the effect KISS
/// gets from cancelling the `AsyncSetImage` of a recycled row.
struct IconDecoder {
    queue: Arc<(Mutex<JobQueue>, Condvar)>,
    done: Receiver<IconDone>,
}

impl IconDecoder {
    fn spawn(loader: IconLoader, ctx: egui::Context) -> Self {
        let queue: Arc<(Mutex<JobQueue>, Condvar)> = Arc::default();
        let worker_queue = Arc::clone(&queue);
        let (done_tx, done) = channel::<IconDone>();
        let spawned = std::thread::Builder::new()
            .name("riss-icons".to_string())
            .spawn(move || decode_loop(&worker_queue, &done_tx, &*loader, &ctx));
        if let Err(err) = spawned {
            log::error!("Could not start the icon decoder: {err}");
        }
        Self { queue, done }
    }

    fn push(&self, job: IconJob) {
        let (lock, wake) = &*self.queue;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .push(job);
        wake.notify_one();
    }

    /// Forget every request the decoder has not started yet.
    fn cancel_queued(&self) {
        let (lock, _) = &*self.queue;
        lock.lock().unwrap_or_else(|e| e.into_inner()).jobs.clear();
    }
}

impl Drop for IconDecoder {
    fn drop(&mut self) {
        // Not joined: a decode in progress may take a while, and nothing
        // waits for its answer any more. The thread exits at its next look
        // at the queue.
        let (lock, wake) = &*self.queue;
        lock.lock().unwrap_or_else(|e| e.into_inner()).shutdown = true;
        wake.notify_one();
    }
}

fn decode_loop(
    queue: &(Mutex<JobQueue>, Condvar),
    done: &Sender<IconDone>,
    loader: &(dyn Fn(&AppEntry) -> Option<IconPixels> + Send + Sync),
    ctx: &egui::Context,
) {
    let (lock, wake) = queue;
    loop {
        let job = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.shutdown {
                    return;
                }
                if let Some(job) = state.jobs.pop() {
                    break job;
                }
                state = wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        let pixels = loader(&job.entry).filter(valid_pixels);
        let answer = IconDone {
            key: job.key,
            epoch: job.epoch,
            pixels,
        };
        if done.send(answer).is_err() {
            return;
        }
        // Wake the UI to upload the texture. Repeated requests before the
        // next frame coalesce into one repaint.
        ctx.request_repaint();
    }
}

/// Reject buffers that do not describe a non-empty RGBA image.
fn valid_pixels((width, height, rgba): &IconPixels) -> bool {
    let valid_len = width
        .checked_mul(*height)
        .and_then(|pixels| pixels.checked_mul(4));
    *width > 0 && *height > 0 && valid_len == Some(rgba.len())
}

pub(super) struct IconCache {
    textures: HashMap<String, TextureHandle>,
    /// Keys with no loadable icon. Remembered so a missing icon is looked for
    /// exactly once instead of on every frame it is on screen.
    missing: HashSet<String>,
    /// Keys handed to the decoder and not answered yet, so a row that stays
    /// on screen does not queue its icon again every frame.
    in_flight: HashSet<String>,
    /// Textures still shown but due for a fresh decode after a package
    /// change ([`Self::refresh`]). The old picture stays until the new one
    /// lands, so a reload does not flash every row to its placeholder.
    stale: HashSet<String>,
    /// Bumped by [`Self::clear`] and [`Self::refresh`]; an answer from before
    /// the bump is dropped.
    epoch: u64,
    /// Started on the first request, so a screen without icons (or a test)
    /// never spawns the thread.
    decoder: Option<IconDecoder>,
    loader: IconLoader,
}

impl Default for IconCache {
    fn default() -> Self {
        Self::with_loader(Arc::new(app_entry::load_icon_rgba))
    }
}

impl IconCache {
    fn with_loader(loader: IconLoader) -> Self {
        Self {
            textures: HashMap::new(),
            missing: HashSet::new(),
            in_flight: HashSet::new(),
            stale: HashSet::new(),
            epoch: 0,
            decoder: None,
            loader,
        }
    }

    /// Upload whatever the decoder finished since the last frame.
    ///
    /// Called once per frame, before any panel draws, so a texture that
    /// arrived is painted in the same frame by both the favorites bar and the
    /// result list. Uploading is a copy into egui's texture manager; the GPU
    /// transfer happens with the frame's other texture deltas.
    pub(super) fn begin_frame(&mut self, ctx: &egui::Context) {
        let Some(decoder) = &self.decoder else {
            return;
        };
        while let Ok(done) = decoder.done.try_recv() {
            if done.epoch != self.epoch {
                continue;
            }
            self.in_flight.remove(&done.key);
            self.stale.remove(&done.key);
            match done.pixels {
                Some((width, height, rgba)) => {
                    let image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                    let texture = ctx.load_texture(
                        format!("app-icon:{}", done.key),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.textures.insert(done.key, texture);
                }
                None => {
                    self.textures.remove(&done.key);
                    self.missing.insert(done.key);
                }
            }
        }
    }

    /// `true` while an icon is still being decoded. Informational only: the
    /// decoder wakes the UI itself when an icon is ready, so nothing has to
    /// keep repainting to wait for it.
    pub(super) fn is_loading(&self) -> bool {
        !self.in_flight.is_empty()
    }

    /// Drop every cached texture, e.g. after an icon setting changed.
    pub(super) fn clear(&mut self) {
        self.textures.clear();
        self.stale.clear();
        self.forget_pending();
    }

    /// The installed packages changed: an updated app may ship a new icon
    /// under the same key (on Android the key is the package name), and a
    /// newly installed one may provide an icon that was missing. Re-decode
    /// whatever is shown, in the background, keeping the current picture on
    /// screen until its replacement is ready -- KISS's `IconsHandler` drops
    /// its cache entries on package changes the same way.
    pub(super) fn refresh(&mut self) {
        self.stale = self.textures.keys().cloned().collect();
        self.forget_pending();
    }

    /// Forget missing icons and requests in flight, and refuse every answer
    /// still on its way.
    fn forget_pending(&mut self) {
        self.missing.clear();
        self.in_flight.clear();
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(decoder) = &self.decoder {
            decoder.cancel_queued();
        }
    }

    /// The icon texture for `entry`. Never decodes on the calling thread:
    /// `None` means "no icon", either permanently (the icon does not exist)
    /// or for now (the decode is queued and the UI is woken when it lands).
    pub(super) fn texture(&mut self, ctx: &egui::Context, entry: &AppEntry) -> Option<TextureId> {
        let key = icon_key(entry);
        let shown = self.textures.get(key).map(TextureHandle::id);
        if shown.is_some() && !self.stale.contains(key) {
            return shown;
        }
        if self.missing.contains(key) || self.in_flight.contains(key) {
            return shown;
        }
        self.request(ctx, key, entry);
        shown
    }

    /// Queue a decode of `entry`'s icon on the decoder thread.
    fn request(&mut self, ctx: &egui::Context, key: &str, entry: &AppEntry) {
        let loader = &self.loader;
        let decoder = self
            .decoder
            .get_or_insert_with(|| IconDecoder::spawn(Arc::clone(loader), ctx.clone()));
        decoder.push(IconJob {
            key: key.to_owned(),
            entry: entry.clone(),
            epoch: self.epoch,
        });
        self.in_flight.insert(key.to_owned());
    }
}

/// Icons are shared between apps that name the same file, so the icon name
/// (falling back to the exec command) is the cache key.
fn icon_key(entry: &AppEntry) -> &str {
    let icon = entry.icon.trim();
    if icon.is_empty() {
        &entry.exec
    } else {
        icon
    }
}

/// The letter shown inside the placeholder circle when an app has no icon.
pub(super) fn initial(name: &str) -> char {
    name.chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .next()
        .unwrap_or('?')
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn entry(icon: &str) -> AppEntry {
        let mut entry = AppEntry::virtual_entry(icon, "", icon);
        entry.icon = icon.to_string();
        entry
    }

    fn square(red: u8) -> IconPixels {
        (2, 2, [red, 0, 0, 255].repeat(4))
    }

    /// A latch a test opens to release the decoder thread.
    #[derive(Clone, Default)]
    struct Gate(Arc<(Mutex<bool>, Condvar)>);

    impl Gate {
        fn wait(&self) {
            let (open, cv) = &*self.0;
            let mut open = open.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }

        fn open(&self) {
            let (open, cv) = &*self.0;
            *open.lock().unwrap() = true;
            cv.notify_all();
        }
    }

    /// Block until `counter` reaches `want` (the decoder got that far).
    fn wait_for(counter: &AtomicUsize, want: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while counter.load(Ordering::SeqCst) < want {
            assert!(Instant::now() < deadline, "the decoder never got there");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Run frames until `entry`'s request is answered, like the UI does.
    fn settle(cache: &mut IconCache, ctx: &egui::Context, entry: &AppEntry) -> Option<TextureId> {
        let deadline = Instant::now() + Duration::from_secs(10);
        cache.texture(ctx, entry);
        while cache.in_flight.contains(icon_key(entry)) {
            assert!(Instant::now() < deadline, "the decoder never answered");
            std::thread::sleep(Duration::from_millis(1));
            cache.begin_frame(ctx);
        }
        cache.texture(ctx, entry)
    }

    #[test]
    fn a_slow_decode_never_blocks_the_frame() {
        let ctx = egui::Context::default();
        let gate = Gate::default();
        let worker_gate = gate.clone();
        let mut cache = IconCache::with_loader(Arc::new(move |_: &AppEntry| {
            // Held until the test has measured the frame: as slow as it gets.
            worker_gate.wait();
            Some(square(255))
        }));
        let started = Instant::now();
        assert!(cache.texture(&ctx, &entry("slow")).is_none());
        let frame = started.elapsed();
        assert!(cache.is_loading());
        gate.open();
        assert!(settle(&mut cache, &ctx, &entry("slow")).is_some());
        assert!(!cache.is_loading());
        // Generous: the frame only spawns a thread and pushes onto a queue.
        assert!(
            frame < Duration::from_secs(1),
            "the frame waited {frame:?} for a decode"
        );
    }

    #[test]
    fn each_icon_is_decoded_once() {
        let ctx = egui::Context::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let mut cache = IconCache::with_loader(Arc::new(move |e: &AppEntry| {
            counter.fetch_add(1, Ordering::SeqCst);
            (e.icon != "absent").then(|| square(255))
        }));
        // A row that stays on screen asks every frame while the decode runs.
        for _ in 0..50 {
            cache.texture(&ctx, &entry("present"));
            cache.texture(&ctx, &entry("absent"));
        }
        assert!(settle(&mut cache, &ctx, &entry("present")).is_some());
        assert!(settle(&mut cache, &ctx, &entry("absent")).is_none());
        for _ in 0..50 {
            cache.begin_frame(&ctx);
            cache.texture(&ctx, &entry("present"));
            cache.texture(&ctx, &entry("absent"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one decode per key");
    }

    #[test]
    fn broken_pixel_buffers_count_as_missing() {
        let ctx = egui::Context::default();
        let mut cache = IconCache::with_loader(Arc::new(|_: &AppEntry| Some((4, 4, vec![0u8; 3]))));
        assert!(settle(&mut cache, &ctx, &entry("broken")).is_none());
        assert!(cache.missing.contains("broken"));
    }

    #[test]
    fn an_answer_from_before_clear_is_dropped() {
        let ctx = egui::Context::default();
        let gate = Gate::default();
        let worker_gate = gate.clone();
        let started = Arc::new(AtomicUsize::new(0));
        let begun = Arc::clone(&started);
        let finished = Arc::new(AtomicUsize::new(0));
        let done = Arc::clone(&finished);
        let mut cache = IconCache::with_loader(Arc::new(move |_: &AppEntry| {
            begun.fetch_add(1, Ordering::SeqCst);
            worker_gate.wait();
            done.fetch_add(1, Ordering::SeqCst);
            Some(square(255))
        }));
        assert!(cache.texture(&ctx, &entry("icon")).is_none());
        // The custom icon changes while the old decode is *running* (one
        // still queued is simply cancelled and never answers).
        wait_for(&started, 1);
        cache.clear();
        gate.open();
        wait_for(&finished, 1);
        // The answer is on the channel by now (it is sent right after the
        // loader returns); give the send a moment, then drain it.
        std::thread::sleep(Duration::from_millis(20));
        cache.begin_frame(&ctx);
        assert!(
            cache.textures.is_empty(),
            "a texture decoded for the old icon setting was installed"
        );
        // Asking again decodes afresh.
        assert!(settle(&mut cache, &ctx, &entry("icon")).is_some());
        assert_eq!(finished.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_newest_request_is_decoded_first() {
        let ctx = egui::Context::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&order);
        let gate = Gate::default();
        let worker_gate = gate.clone();
        let started = Arc::new(AtomicUsize::new(0));
        let first_started = Arc::clone(&started);
        let mut cache = IconCache::with_loader(Arc::new(move |e: &AppEntry| {
            if e.icon == "first" {
                // Hold the decoder until every other request is queued.
                first_started.fetch_add(1, Ordering::SeqCst);
                worker_gate.wait();
            }
            seen.lock().unwrap().push(e.icon.clone());
            Some(square(255))
        }));
        cache.texture(&ctx, &entry("first"));
        wait_for(&started, 1);
        for name in ["scrolled-past", "on-screen"] {
            cache.texture(&ctx, &entry(name));
        }
        gate.open();
        assert!(settle(&mut cache, &ctx, &entry("scrolled-past")).is_some());
        assert_eq!(
            *order.lock().unwrap(),
            vec!["first", "on-screen", "scrolled-past"],
            "rows requested last are the rows on screen now"
        );
    }

    #[test]
    fn refresh_keeps_the_old_picture_until_the_new_one_lands() {
        let ctx = egui::Context::default();
        let version = Arc::new(AtomicUsize::new(0));
        let current = Arc::clone(&version);
        let decodes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&decodes);
        let mut cache = IconCache::with_loader(Arc::new(move |_: &AppEntry| {
            counter.fetch_add(1, Ordering::SeqCst);
            Some(square(current.load(Ordering::SeqCst) as u8))
        }));
        let old = settle(&mut cache, &ctx, &entry("app")).expect("decoded");

        // The app is updated with a new icon under the same key.
        version.store(1, Ordering::SeqCst);
        cache.refresh();
        assert_eq!(
            cache.texture(&ctx, &entry("app")),
            Some(old),
            "the old picture stays while the new one decodes"
        );
        let new = settle(&mut cache, &ctx, &entry("app")).expect("re-decoded");
        assert_ne!(new, old, "the updated icon replaced the old texture");
        assert_eq!(decodes.load(Ordering::SeqCst), 2);
        // ... and it is not decoded a third time.
        cache.begin_frame(&ctx);
        cache.texture(&ctx, &entry("app"));
        cache.begin_frame(&ctx);
        assert_eq!(decodes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn refresh_retries_icons_that_were_missing() {
        let ctx = egui::Context::default();
        let installed = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&installed);
        let mut cache = IconCache::with_loader(Arc::new(move |_: &AppEntry| {
            (flag.load(Ordering::SeqCst) == 1).then(|| square(9))
        }));
        assert!(settle(&mut cache, &ctx, &entry("late")).is_none());
        installed.store(1, Ordering::SeqCst);
        cache.refresh();
        assert!(settle(&mut cache, &ctx, &entry("late")).is_some());
    }
}
