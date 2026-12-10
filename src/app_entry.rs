use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Represents a launchable application
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppEntry {
    pub name: String,
    pub comment: String,
    pub exec: String,
    pub icon: String,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    pub desktop_file: PathBuf,
    pub launch_count: u32,
    pub last_launched: u64,
    pub is_favorite: bool,
    #[serde(default)]
    pub is_system: bool,
}

impl AppEntry {
    /// A synthetic entry for provider results (web search, timers, settings…)
    /// that does not correspond to an installed application.
    pub fn virtual_entry(name: &str, comment: &str, exec: &str) -> Self {
        AppEntry {
            name: name.to_string(),
            comment: comment.to_string(),
            exec: exec.to_string(),
            icon: String::new(),
            categories: Vec::new(),
            tags: Vec::new(),
            desktop_file: PathBuf::new(),
            launch_count: 0,
            last_launched: 0,
            is_favorite: false,
            is_system: false,
        }
    }

    /// Is this one of the synthetic entries rather than a real application?
    ///
    /// Discovered apps carry a `desktop_file` (or, on Android, an icon name),
    /// while `virtual_entry` leaves both empty.
    pub fn is_virtual(&self) -> bool {
        self.desktop_file.as_os_str().is_empty() && self.icon.is_empty()
    }

    /// Search text for fuzzy matching (name + comment + tags + categories)
    pub fn searchable_text(&self) -> String {
        let mut parts = vec![self.name.clone()];
        if !self.comment.is_empty() {
            parts.push(self.comment.clone());
        }
        parts.extend(self.tags.iter().cloned());
        parts.extend(self.categories.iter().cloned());
        parts.join(" ")
    }

    /// Launch the application.
    ///
    /// The `Exec` line is read as the Desktop Entry spec says (quoting,
    /// escapes, field codes -- see [`exec_argv`]), `Terminal=true` apps get
    /// a terminal emulator, and `Path=` sets the working directory. Those two
    /// keys are read from the desktop file here, at launch, rather than kept
    /// on every entry.
    pub fn launch(&self) -> Result<(), String> {
        let argv = exec_argv(&self.exec, &self.name, &self.icon, &self.desktop_file)
            .ok_or_else(|| format!("Failed to launch {}: malformed Exec line", self.name))?;
        if argv.is_empty() {
            return Err(format!("Failed to launch {}: empty Exec line", self.name));
        }
        let keys = LaunchKeys::read(&self.desktop_file);
        if keys.terminal {
            return crate::providers::run_in_terminal(&argv)
                .map_err(|e| format!("Failed to launch {}: {e}", self.name));
        }
        let mut command = std::process::Command::new(&argv[0]);
        command.args(&argv[1..]);
        if let Some(dir) = keys.working_dir.filter(|dir| dir.is_dir()) {
            command.current_dir(dir);
        }
        crate::providers::spawn_reaped(&mut command)
            .map_err(|e| format!("Failed to launch {}: {}", self.name, e))
    }

    /// Whether the Uninstall action can do anything for this entry.
    ///
    /// Virtual entries and the built-in shortcuts have nothing to
    /// uninstall; for real apps the feasibility is decided when the
    /// responsible package manager is resolved.
    pub fn can_uninstall(&self) -> bool {
        !self.is_virtual() && !self.desktop_file.as_os_str().is_empty()
    }

    /// Describe what Uninstall would do, without running anything.
    ///
    /// Resolves the package manager that installed the app so the
    /// confirmation prompt can show the exact removal command.
    pub fn uninstall_preview(&self) -> Result<String, String> {
        crate::package_managers::plan(self).map(|plan| plan.summary)
    }

    /// Uninstall the application through the package manager that installed
    /// it: Flatpak and Snap apps go through their own tools, AppImage
    /// binaries and hand-placed desktop files are deleted directly, and
    /// distro packages are removed with the native package manager,
    /// escalating through `pkexec` or `sudo` as needed.
    pub fn uninstall(&self) -> Result<(), String> {
        let plan = crate::package_managers::plan(self)?;
        crate::package_managers::execute(&plan)
    }

    /// Open app information
    pub fn open_app_info(&self) -> Result<(), String> {
        if self.desktop_file.is_file() {
            if let Some(parent) = self.desktop_file.parent() {
                open::that(parent).map_err(|e| format!("Failed to open app info: {e}"))
            } else {
                open::that(&self.desktop_file).map_err(|e| format!("Failed to open app info: {e}"))
            }
        } else {
            Err("No desktop file found for app".to_string())
        }
    }

    /// View application in store
    pub fn view_in_store(&self) -> Result<(), String> {
        let url = if self.exec.contains('.') && !self.exec.contains('/') {
            format!(
                "https://play.google.com/store/apps/details?id={}",
                self.exec
            )
        } else {
            format!(
                "https://flathub.org/apps/search?q={}",
                self.name.replace(' ', "+")
            )
        };
        open::that(&url).map_err(|e| format!("Failed to open store: {e}"))
    }
}

pub type IconPixels = (usize, usize, Vec<u8>);

/// Icon file types RISS can draw, in the order the freedesktop icon theme
/// spec looks them up (png, then svg; xpm is not decoded), plus compressed
/// svgz and the jpeg RISS always accepted.
const ICON_EXTENSIONS: &[&str] = &["png", "svg", "svgz", "jpg", "jpeg"];

/// Edge length, in pixels, of the square texture an icon is decoded to.
const ICON_TEXTURE_PIXELS: u32 = 128;

/// Icon theme directories, best first. `scalable` (SVG) comes right after
/// the sizes that downscale to the 128px texture: an SVG renders crisply at
/// any size, while a 48px PNG has to be blown up and blurs.
const ICON_SIZES: &[&str] = &[
    "256x256", "128x128", "96x96", "64x64", "scalable", "48x48", "32x32", "24x24", "symbolic",
];

const ICON_THEMES: &[&str] = &["hicolor", "Adwaita", "gnome", "breeze", "Papirus", "Yaru"];

const ICON_CONTEXTS: &[&str] = &[
    "apps",
    "applications",
    "status",
    "places",
    "devices",
    "mimetypes",
];

fn extension_is(path: &Path, wanted: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| wanted.iter().any(|w| extension.eq_ignore_ascii_case(w)))
}

/// Load and decode a desktop entry's icon into RGBA pixels.
pub fn load_icon_rgba(entry: &AppEntry) -> Option<IconPixels> {
    decode_icon_file(&resolve_icon_file(&entry.icon)?)
}

/// Decode an icon file into straight-alpha RGBA, at most
/// [`ICON_TEXTURE_PIXELS`] on a side.
fn decode_icon_file(path: &Path) -> Option<IconPixels> {
    let bytes = fs::read(path).ok()?;
    if extension_is(path, &["svg", "svgz"]) {
        return render_svg(&bytes, ICON_TEXTURE_PIXELS);
    }
    let rgba = image::load_from_memory(&bytes)
        .ok()?
        .thumbnail(ICON_TEXTURE_PIXELS, ICON_TEXTURE_PIXELS)
        .to_rgba8();
    let width = rgba.width() as usize;
    let height = rgba.height() as usize;
    Some((width, height, rgba.into_raw()))
}

/// Rasterise an SVG (or gzip-compressed SVGZ) icon into a `size` pixel
/// square, keeping its aspect ratio and centring it.
///
/// Most Linux app icons ship only as SVG (hicolor/scalable, Adwaita,
/// Papirus) and the `image` crate cannot decode SVG, so every such app used
/// to fall back to the letter badge (issue #34).
fn render_svg(bytes: &[u8], size: u32) -> Option<IconPixels> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(bytes, &usvg::Options::default()).ok()?;
    let drawing = tree.size();
    let scale = size as f32 / drawing.width().max(drawing.height());
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let offset_x = (size as f32 - drawing.width() * scale) / 2.0;
    let offset_y = (size as f32 - drawing.height() * scale) / 2.0;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let transform =
        tiny_skia::Transform::from_scale(scale, scale).post_translate(offset_x, offset_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    // tiny-skia keeps premultiplied alpha; textures are uploaded as straight
    // alpha (`ColorImage::from_rgba_unmultiplied`), exactly like PNGs.
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect();
    Some((size as usize, size as usize, rgba))
}

fn resolve_icon_file(icon: &str) -> Option<PathBuf> {
    let mut data_dirs = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        data_dirs.push(PathBuf::from(data_home));
    } else if let Some(home) = std::env::var_os("HOME") {
        data_dirs.push(PathBuf::from(home).join(".local/share"));
    }
    if let Some(data_dirs_env) = std::env::var_os("XDG_DATA_DIRS") {
        data_dirs.extend(std::env::split_paths(&data_dirs_env));
    } else {
        data_dirs.extend([
            PathBuf::from("/usr/local/share"),
            PathBuf::from("/usr/share"),
        ]);
    }

    let mut icon_roots: Vec<PathBuf> = data_dirs.iter().map(|dir| dir.join("icons")).collect();
    if let Some(home) = std::env::var_os("HOME") {
        icon_roots.push(PathBuf::from(home).join(".icons"));
    }
    find_icon_file(icon, &data_dirs, &icon_roots)
}

/// Find the file for an `Icon=` value: an absolute path, or an icon name
/// looked up in `pixmaps` and the icon theme directories.
fn find_icon_file(icon: &str, data_dirs: &[PathBuf], icon_roots: &[PathBuf]) -> Option<PathBuf> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    let supplied = Path::new(icon);
    if supplied.is_file() && extension_is(supplied, ICON_EXTENSIONS) {
        return Some(supplied.to_path_buf());
    }
    // `Icon=` holds an icon *name*, not a file name: the dots in reverse-DNS
    // names such as org.gnome.Nautilus or org.mozilla.firefox are part of the
    // name. `file_stem` used to cut them to "org.gnome", so no such icon was
    // ever found. Only a real image extension is stripped (some entries write
    // Icon=foo.png anyway).
    let base = supplied.file_name()?.to_str()?;
    let name = match base.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && (ICON_EXTENSIONS
                    .iter()
                    .any(|e| extension.eq_ignore_ascii_case(e))
                    || extension.eq_ignore_ascii_case("xpm")) =>
        {
            stem
        }
        _ => base,
    };
    let file_names: Vec<String> = ICON_EXTENSIONS
        .iter()
        .map(|extension| format!("{name}.{extension}"))
        .collect();
    let first_in = |dir: &Path| {
        file_names
            .iter()
            .map(|file_name| dir.join(file_name))
            .find(|candidate| candidate.is_file())
    };

    for data_dir in data_dirs {
        if let Some(found) = first_in(&data_dir.join("pixmaps")) {
            return Some(found);
        }
    }
    // Directories are checked before their contents, so an icon that is not
    // installed costs a few dozen stat calls instead of thousands.
    for root in icon_roots {
        if !root.is_dir() {
            continue;
        }
        if let Some(found) = first_in(root) {
            return Some(found);
        }
        for theme in ICON_THEMES {
            let theme_dir = root.join(theme);
            if !theme_dir.is_dir() {
                continue;
            }
            for size in ICON_SIZES {
                let size_dir = theme_dir.join(size);
                if !size_dir.is_dir() {
                    continue;
                }
                for context in ICON_CONTEXTS {
                    if let Some(found) = first_in(&size_dir.join(context)) {
                        return Some(found);
                    }
                }
            }
        }
    }

    None
}

/// What discovery needs from the environment to read a desktop file the
/// way the user's desktop does. Resolved once per scan.
struct DesktopContext {
    /// `Name[xx_YY]`, `Name[xx]`, ... suffixes in preference order, from
    /// `LC_ALL` / `LC_MESSAGES` / `LANG` (the spec's locale matching).
    locales: Vec<String>,
    /// `XDG_CURRENT_DESKTOP`, split on `:`, for `OnlyShowIn` / `NotShowIn`.
    desktops: Vec<String>,
}

impl DesktopContext {
    fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let locale = var("LC_ALL")
            .or_else(|| var("LC_MESSAGES"))
            .or_else(|| var("LANG"))
            .unwrap_or_default();
        Self {
            locales: locale_suffixes(&locale),
            desktops: var("XDG_CURRENT_DESKTOP")
                .map(|v| {
                    v.split(':')
                        .filter(|d| !d.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

/// The spec's locale matching order for `lang_COUNTRY.ENCODING@MODIFIER`:
/// `lang_COUNTRY@MODIFIER`, `lang_COUNTRY`, `lang@MODIFIER`, `lang`.
/// Nothing for `C` / `POSIX`.
fn locale_suffixes(locale: &str) -> Vec<String> {
    let (rest, modifier) = match locale.split_once('@') {
        Some((rest, modifier)) => (rest, Some(modifier)),
        None => (locale, None),
    };
    let rest = rest.split('.').next().unwrap_or("");
    if rest.is_empty() || rest == "C" || rest == "POSIX" {
        return Vec::new();
    }
    let (lang, country) = match rest.split_once('_') {
        Some((lang, country)) => (lang, Some(country)),
        None => (rest, None),
    };
    let mut out = Vec::new();
    if let (Some(country), Some(modifier)) = (country, modifier) {
        out.push(format!("{lang}_{country}@{modifier}"));
    }
    if let Some(country) = country {
        out.push(format!("{lang}_{country}"));
    }
    if let Some(modifier) = modifier {
        out.push(format!("{lang}@{modifier}"));
    }
    out.push(lang.to_owned());
    out
}

/// A localized string key (`Name`, `Comment`) collected while reading.
#[derive(Default)]
struct Localized {
    plain: Option<String>,
    /// Best localized value so far and its rank in `locales` (lower wins).
    best: Option<(usize, String)>,
}

impl Localized {
    fn offer(&mut self, locale: Option<&str>, value: &str, locales: &[String]) {
        match locale {
            None => {
                if self.plain.is_none() {
                    self.plain = Some(unescape_value(value));
                }
            }
            Some(locale) => {
                if let Some(rank) = locales.iter().position(|l| l == locale) {
                    if self.best.as_ref().is_none_or(|(best, _)| rank < *best) {
                        self.best = Some((rank, unescape_value(value)));
                    }
                }
            }
        }
    }

    fn value(self) -> String {
        self.best
            .map(|(_, value)| value)
            .or(self.plain)
            .unwrap_or_default()
    }
}

/// Parse a .desktop file into an AppEntry.
///
/// `None` when the desktop should not show it: not an application, no
/// name or `Exec`, `NoDisplay` / `Hidden`, `OnlyShowIn` / `NotShowIn`
/// against `XDG_CURRENT_DESKTOP` (as GLib decides it), or a `TryExec`
/// program that is not installed.
fn parse_desktop_file(path: &Path, context: &DesktopContext) -> Option<AppEntry> {
    let content = fs::read_to_string(path).ok()?;
    let mut name = Localized::default();
    let mut comment = Localized::default();
    let mut exec = String::new();
    let mut icon = String::new();
    let mut categories = Vec::new();
    let mut only_show_in: Option<Vec<String>> = None;
    let mut not_show_in: Vec<String> = Vec::new();
    let mut try_exec = String::new();

    let list = |value: &str| -> Vec<String> {
        value
            .split(';')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    for (key, value) in desktop_entry_pairs(&content) {
        let (key, locale) = match key.split_once('[') {
            Some((key, locale)) => (key, locale.strip_suffix(']')),
            None => (key, None),
        };
        match key {
            "Name" => name.offer(locale, value, &context.locales),
            "Comment" => comment.offer(locale, value, &context.locales),
            _ if locale.is_some() => {}
            "Exec" => exec = value.to_string(),
            "Icon" => icon = unescape_value(value),
            "TryExec" => try_exec = unescape_value(value),
            "Categories" => categories = list(value),
            "OnlyShowIn" => only_show_in = Some(list(value)),
            "NotShowIn" => not_show_in = list(value),
            "NoDisplay" | "Hidden" if value.eq_ignore_ascii_case("true") => return None,
            "Type" if !value.eq_ignore_ascii_case("Application") => return None,
            _ => {}
        }
    }

    let name = name.value();
    if name.is_empty() || exec.trim().is_empty() {
        return None;
    }
    let shown_here = |list: &[String]| list.iter().any(|d| context.desktops.contains(d));
    if only_show_in.is_some_and(|list| !shown_here(&list)) || shown_here(&not_show_in) {
        return None;
    }
    if !try_exec.is_empty() && !program_exists(&try_exec) {
        return None;
    }

    let is_system = path.starts_with("/usr") || path.starts_with("/var");

    Some(AppEntry {
        name,
        comment: comment.value(),
        exec,
        icon,
        categories,
        tags: Vec::new(),
        desktop_file: path.to_path_buf(),
        launch_count: 0,
        last_launched: 0,
        is_favorite: false,
        is_system,
    })
}

/// `TryExec`: an absolute path that is an executable file, or a program
/// found on `PATH`.
fn program_exists(program: &str) -> bool {
    let path = Path::new(program);
    if path.is_absolute() {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    } else {
        crate::providers::find_in_path(program).is_some()
    }
}

/// The XDG application directories, in lookup order, without duplicates.
///
/// `XDG_DATA_DIRS` normally repeats `/usr/share` and `/usr/local/share`, so
/// without the dedup the biggest directory on the system was walked and every
/// one of its `.desktop` files parsed twice per scan.
fn application_dirs() -> Vec<PathBuf> {
    // Highest precedence first, as the spec orders them: the user's own
    // directory, then `XDG_DATA_DIRS` (default `/usr/local/share:/usr/share`).
    // A user's copy of a desktop file -- a rename, or `NoDisplay=true` from a
    // menu editor to hide an app -- must win over the system one.
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        search_dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Ok(home) = std::env::var("HOME") {
        search_dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    for dir in data_dirs.split(':').filter(|d| !d.is_empty()) {
        search_dirs.push(PathBuf::from(dir).join("applications"));
    }
    // Always looked at, even when `XDG_DATA_DIRS` leaves them out.
    search_dirs.push(PathBuf::from("/usr/local/share/applications"));
    search_dirs.push(PathBuf::from("/usr/share/applications"));

    dedup_dirs(search_dirs)
}

/// Drop repeated directories, keeping the first occurrence (and so the
/// lookup order). `/usr/share/applications/` and `/usr/share/applications`
/// are the same directory; `Path` equality already ignores the trailing
/// slash.
fn dedup_dirs(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut unique: Vec<PathBuf> = Vec::with_capacity(dirs.len());
    for dir in dirs {
        if !unique.contains(&dir) {
            unique.push(dir);
        }
    }
    unique
}

/// Scan standard directories for .desktop files
pub fn discover_apps() -> Vec<AppEntry> {
    discover_in(&application_dirs(), &DesktopContext::from_env())
}

fn discover_in(dirs: &[PathBuf], context: &DesktopContext) -> Vec<AppEntry> {
    let mut scan = Scan {
        context,
        entries: Vec::new(),
        by_exec: HashMap::new(),
        ids: HashSet::new(),
    };
    for dir in dirs {
        if dir.is_dir() {
            scan.directory(dir, dir, 0);
        }
    }
    let mut entries = scan.entries;
    entries.sort_by_cached_key(|a| a.name.to_lowercase());
    entries
}

/// One discovery pass over the application directories.
struct Scan<'a> {
    context: &'a DesktopContext,
    entries: Vec<AppEntry>,
    /// Exec command -> index in `entries`, for apps installed twice under
    /// different desktop file IDs.
    by_exec: HashMap<String, usize>,
    /// Desktop file IDs already claimed by a higher-precedence directory.
    ids: HashSet<String>,
}

impl Scan<'_> {
    fn directory(&mut self, root: &Path, dir: &Path, depth: usize) {
        // Same bound `hash_dir_tree` uses: a symlink loop under an
        // applications directory used to recurse until the stack ran out.
        if depth > 8 {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else { return };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                self.directory(root, &path, depth + 1);
            } else if path.extension().is_some_and(|ext| ext == "desktop") {
                self.file(root, &path);
            }
        }
    }

    fn file(&mut self, root: &Path, path: &Path) {
        // The desktop file ID: the path below the applications directory
        // with `/` turned into `-`. The first directory to provide an ID
        // owns it, even when its copy hides the app.
        let id = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('/', "-");
        if !self.ids.insert(id) {
            return;
        }
        let Some(app) = parse_desktop_file(path, self.context) else {
            return;
        };
        match self.by_exec.get(&app.exec) {
            // Keep the entry with more info (longer name)
            Some(&idx) => {
                if app.name.len() > self.entries[idx].name.len() {
                    self.entries[idx] = app;
                }
            }
            None => {
                self.by_exec.insert(app.exec.clone(), self.entries.len());
                self.entries.push(app);
            }
        }
    }
}

/// A cheap fingerprint of the installed application set.
///
/// Installing, removing or upgrading a package adds, deletes or renames a
/// `.desktop` file, and each of those updates the modification time of the
/// directory holding it. So hashing the mtimes of the application
/// directories (and their subdirectories, which `Scan::directory` also walks)
/// tells whether a rescan can find anything new -- with a few `stat` calls
/// instead of parsing every `.desktop` file. A directory that appears or
/// disappears changes the hash too.
///
/// `None` would mean "unknown, always rescan"; on Linux the answer is always
/// known.
pub fn package_state_token() -> Option<u64> {
    Some(dirs_state_token(&application_dirs()))
}

fn dirs_state_token(dirs: &[PathBuf]) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for dir in dirs {
        hash_dir_tree(dir, &mut hasher, 0);
    }
    hasher.finish()
}

fn hash_dir_tree(dir: &Path, hasher: &mut impl std::hash::Hasher, depth: usize) {
    use std::hash::Hash;
    dir.hash(hasher);
    let Ok(meta) = fs::metadata(dir) else {
        // Absent: hash the absence, so creating it later changes the token.
        0u8.hash(hasher);
        return;
    };
    if !meta.is_dir() {
        1u8.hash(hasher);
        return;
    }
    meta.modified().ok().hash(hasher);
    // Same recursion `Scan::directory` does, bounded against symlink loops.
    if depth >= 8 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    // A directory's mtime moves when an entry is added, removed or renamed,
    // not when a `.desktop` file is rewritten in place (a text editor saving
    // into `~/.local/share/applications`, or a Flatpak update behind an
    // export symlink). So each desktop file's own mtime is hashed too,
    // following symlinks as `Scan::directory` does. A few hundred `stat`s on
    // the loader thread, on focus only.
    let mut files: Vec<(PathBuf, Option<std::time::SystemTime>)> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        // `file_type` comes from the listing itself; only symlinks need a
        // `stat` to see what they point at.
        let is_dir = match entry.file_type() {
            Ok(kind) if kind.is_symlink() => path.is_dir(),
            Ok(kind) => kind.is_dir(),
            Err(_) => false,
        };
        if is_dir {
            subdirs.push(path);
        } else if path.extension().is_some_and(|ext| ext == "desktop") {
            let modified = fs::metadata(&path).and_then(|m| m.modified()).ok();
            files.push((path, modified));
        }
    }
    // `read_dir` order is unspecified; the token must not depend on it.
    files.sort();
    files.hash(hasher);
    subdirs.sort();
    for sub in subdirs {
        hash_dir_tree(&sub, hasher, depth + 1);
    }
}

/// The launch-time keys of a desktop file's `[Desktop Entry]` group.
#[derive(Debug, Default, PartialEq)]
struct LaunchKeys {
    terminal: bool,
    working_dir: Option<PathBuf>,
}

impl LaunchKeys {
    fn read(desktop_file: &Path) -> Self {
        if desktop_file.as_os_str().is_empty() {
            return Self::default();
        }
        let Ok(content) = fs::read_to_string(desktop_file) else {
            return Self::default();
        };
        let mut keys = Self::default();
        for (key, value) in desktop_entry_pairs(&content) {
            match key {
                "Terminal" => keys.terminal = value.eq_ignore_ascii_case("true"),
                "Path" if !value.is_empty() => {
                    keys.working_dir = Some(PathBuf::from(unescape_value(value)));
                }
                _ => {}
            }
        }
        keys
    }
}

/// The `key=value` pairs of the `[Desktop Entry]` group, in file order.
/// Comments, blank lines and every other group are skipped; spaces around
/// `=` are allowed, as the spec allows them.
fn desktop_entry_pairs(content: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut in_group = false;
    content.lines().filter_map(move |line| {
        let line = line.trim();
        if line.starts_with('[') {
            in_group = line == "[Desktop Entry]";
            return None;
        }
        if !in_group || line.starts_with('#') {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        Some((key.trim_end(), value.trim_start()))
    })
}

/// The string escapes of the Desktop Entry spec: `\s`, `\n`, `\t`, `\r`
/// and `\\`. Anything else after a backslash is kept as written.
fn unescape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The argument vector of an `Exec` line, as the Desktop Entry spec
/// defines it. `None` for an unterminated quote.
///
/// The value's string escapes are undone first, then the line is split on
/// unquoted blanks; inside double quotes a backslash escapes `"`, `` ` ``,
/// `$` and `\\`. Field codes: `%f %F %u %U` (files and URLs -- the launcher
/// passes none) and the deprecated `%d %D %n %N %v %m` vanish, a lone `%i`
/// becomes `--icon <Icon>` (nothing without an icon), `%c` the name, `%k`
/// the desktop file and `%%` a percent sign.
///
/// The old splitter cut on every blank and kept quotes, so
/// `env "WINEPREFIX=/home/u/My Games" wine ...` or `"/opt/My App/app"`
/// started the wrong program or none.
pub(crate) fn exec_argv(
    exec: &str,
    name: &str,
    icon: &str,
    desktop_file: &Path,
) -> Option<Vec<String>> {
    let exec = unescape_value(exec.trim());
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' => quoted = false,
                '\\' => match chars.next() {
                    Some(escaped @ ('"' | '`' | '$' | '\\')) => word.push(escaped),
                    Some(other) => {
                        word.push('\\');
                        word.push(other);
                    }
                    None => return None,
                },
                _ => word.push(c),
            }
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                in_word = true;
            }
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            _ => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if in_word {
        words.push(word);
    }

    let mut argv = Vec::with_capacity(words.len());
    for word in words {
        match word.as_str() {
            "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => continue,
            "%i" => {
                if !icon.is_empty() {
                    argv.push("--icon".to_string());
                    argv.push(icon.to_string());
                }
                continue;
            }
            _ => {}
        }
        let mut expanded = String::with_capacity(word.len());
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                expanded.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => expanded.push('%'),
                Some('c') => expanded.push_str(name),
                Some('k') => expanded.push_str(&desktop_file.to_string_lossy()),
                // A file or URL code inside a word expands to nothing.
                _ => {}
            }
        }
        argv.push(expanded);
    }
    Some(argv)
}

/// Add some built-in "virtual" entries for common actions
pub fn builtin_entries() -> Vec<AppEntry> {
    vec![
        AppEntry {
            name: "Lock Screen".to_string(),
            comment: "Lock the screen".to_string(),
            exec: "xdg-screensaver lock".to_string(),
            icon: "system-lock-screen".to_string(),
            categories: vec!["System".to_string()],
            tags: vec!["lock".to_string(), "screen".to_string()],
            desktop_file: PathBuf::new(),
            launch_count: 0,
            last_launched: 0,
            is_favorite: false,
            is_system: true,
        },
        AppEntry {
            name: "Settings".to_string(),
            comment: "System settings".to_string(),
            exec: "gnome-control-center".to_string(),
            icon: "preferences-system".to_string(),
            categories: vec!["Settings".to_string()],
            tags: vec!["settings".to_string(), "preferences".to_string()],
            desktop_file: PathBuf::new(),
            launch_count: 0,
            last_launched: 0,
            is_favorite: false,
            is_system: true,
        },
        AppEntry {
            name: "File Manager".to_string(),
            comment: "Browse files".to_string(),
            exec: "xdg-open ~".to_string(),
            icon: "system-file-manager".to_string(),
            categories: vec!["System".to_string()],
            tags: vec!["files".to_string(), "explorer".to_string()],
            desktop_file: PathBuf::new(),
            launch_count: 0,
            last_launched: 0,
            is_favorite: false,
            is_system: true,
        },
        AppEntry {
            name: "Terminal".to_string(),
            comment: "Open a terminal".to_string(),
            exec: "x-terminal-emulator".to_string(),
            icon: "utilities-terminal".to_string(),
            categories: vec!["System".to_string()],
            tags: vec![
                "terminal".to_string(),
                "console".to_string(),
                "shell".to_string(),
            ],
            desktop_file: PathBuf::new(),
            launch_count: 0,
            last_launched: 0,
            is_favorite: false,
            is_system: true,
        },
    ]
}

#[cfg(test)]
mod icon_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static UNIQUE: AtomicUsize = AtomicUsize::new(0);

    /// A fresh `share` directory standing in for an XDG data dir.
    fn share_dir(tag: &str) -> PathBuf {
        let n = UNIQUE.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "riss-icon-test-{tag}-{}-{n}/share",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp share dir");
        dir
    }

    fn put(path: &Path, contents: &[u8]) -> PathBuf {
        fs::create_dir_all(path.parent().expect("parent")).expect("create icon dir");
        fs::write(path, contents).expect("write icon");
        path.to_path_buf()
    }

    fn find(icon: &str, share: &Path) -> Option<PathBuf> {
        find_icon_file(icon, &[share.to_path_buf()], &[share.join("icons")])
    }

    fn pixel(icon: &IconPixels, x: usize, y: usize) -> [u8; 4] {
        let (width, _, rgba) = icon;
        let at = (y * width + x) * 4;
        [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]]
    }

    /// 16x16 drawing, a half-transparent red square in the middle.
    const HALF_RED: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect x="4" y="4" width="8" height="8" fill="#ff0000" fill-opacity="0.5"/></svg>"##;
    /// 2:1 drawing, filled edge to edge with opaque blue.
    const WIDE_BLUE: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#0000ff"/></svg>"##;

    #[test]
    fn reverse_dns_icon_names_keep_their_dots() {
        let share = share_dir("rdns");
        let png = put(
            &share.join("icons/hicolor/48x48/apps/org.gnome.Nautilus.png"),
            b"png",
        );
        assert_eq!(find("org.gnome.Nautilus", &share), Some(png));
    }

    #[test]
    fn svg_only_icons_are_found() {
        let share = share_dir("svg-only");
        let svg = put(
            &share.join("icons/hicolor/scalable/apps/org.gnome.Settings.svg"),
            HALF_RED,
        );
        assert_eq!(find("org.gnome.Settings", &share), Some(svg));
        let pixmap = put(&share.join("pixmaps/legacy-app.svg"), HALF_RED);
        assert_eq!(find("legacy-app", &share), Some(pixmap));
    }

    #[test]
    fn scalable_beats_small_pngs_but_not_big_ones() {
        let share = share_dir("sizes");
        let apps = share.join("icons/hicolor");
        put(&apps.join("48x48/apps/editor.png"), b"png");
        let svg = put(&apps.join("scalable/apps/editor.svg"), HALF_RED);
        assert_eq!(find("editor", &share), Some(svg), "48px PNG would blur");
        let big = put(&apps.join("128x128/apps/editor.png"), b"png");
        assert_eq!(find("editor", &share), Some(big), "128px PNG is enough");
    }

    #[test]
    fn only_real_image_extensions_are_stripped() {
        let share = share_dir("ext");
        let png = put(&share.join("icons/hicolor/48x48/apps/tool.png"), b"png");
        assert_eq!(find("tool.png", &share), Some(png.clone()));
        assert_eq!(find("tool.xpm", &share), Some(png), "xpm is not drawable");
        assert_eq!(find("tool.unknown", &share), None);
    }

    #[test]
    fn svg_renders_with_straight_alpha() {
        let icon = render_svg(HALF_RED, ICON_TEXTURE_PIXELS).expect("renders");
        assert_eq!((icon.0, icon.1), (128, 128));
        let [r, g, b, a] = pixel(&icon, 64, 64);
        // Premultiplied output would read about (128, 0, 0, 128): a dark
        // fringe on every antialiased edge once egui multiplies again.
        assert_eq!((r, g, b), (255, 0, 0));
        assert!((126..=130).contains(&a), "alpha {a}");
        assert_eq!(pixel(&icon, 2, 2)[3], 0, "outside the drawing is clear");
    }

    #[test]
    fn non_square_svg_is_centred() {
        let icon = render_svg(WIDE_BLUE, ICON_TEXTURE_PIXELS).expect("renders");
        assert_eq!(pixel(&icon, 64, 64), [0, 0, 255, 255]);
        assert_eq!(pixel(&icon, 1, 64), [0, 0, 255, 255], "full width");
        assert_eq!(pixel(&icon, 64, 10)[3], 0, "letterboxed above");
        assert_eq!(pixel(&icon, 64, 117)[3], 0, "letterboxed below");
    }

    #[test]
    fn an_absolute_svg_icon_path_is_drawn() {
        let share = share_dir("abs");
        let path = put(&share.join("opt/app/icon.svg"), HALF_RED);
        let mut entry = AppEntry::virtual_entry("App", "", "app");
        entry.icon = path.to_string_lossy().into_owned();
        let icon = load_icon_rgba(&entry).expect("absolute .svg icon loads");
        assert_eq!(pixel(&icon, 64, 64)[0], 255);
    }

    #[test]
    fn broken_svg_falls_back_instead_of_panicking() {
        assert!(render_svg(b"<svg", ICON_TEXTURE_PIXELS).is_none());
        assert!(render_svg(b"not xml at all", ICON_TEXTURE_PIXELS).is_none());
    }
}

#[cfg(test)]
mod package_state_tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("riss-package-state-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Directory mtimes can have coarse granularity on some filesystems;
    /// wait until a write is guaranteed to land on a later timestamp.
    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    #[test]
    fn repeated_xdg_dirs_are_scanned_once() {
        let dirs = dedup_dirs(vec![
            PathBuf::from("/usr/share/applications"),
            PathBuf::from("/usr/local/share/applications"),
            PathBuf::from("/home/u/.local/share/applications"),
            PathBuf::from("/usr/local/share/applications"),
            PathBuf::from("/usr/share/applications/"),
        ]);
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/usr/share/applications"),
                PathBuf::from("/usr/local/share/applications"),
                PathBuf::from("/home/u/.local/share/applications"),
            ]
        );
    }

    #[test]
    fn the_token_is_stable_while_nothing_is_installed() {
        let root = temp_root("stable");
        let apps = root.join("applications");
        fs::create_dir_all(apps.join("kde")).unwrap();
        fs::write(apps.join("a.desktop"), "[Desktop Entry]\nName=A\n").unwrap();
        let dirs = vec![apps];
        assert_eq!(dirs_state_token(&dirs), dirs_state_token(&dirs));
    }

    #[test]
    fn installing_or_removing_a_desktop_file_moves_the_token() {
        let root = temp_root("install");
        let apps = root.join("applications");
        fs::create_dir_all(apps.join("nested")).unwrap();
        let dirs = vec![apps.clone()];
        let before = dirs_state_token(&dirs);

        tick();
        fs::write(apps.join("new.desktop"), "[Desktop Entry]\nName=New\n").unwrap();
        let installed = dirs_state_token(&dirs);
        assert_ne!(before, installed, "an install must be noticed");

        tick();
        fs::write(apps.join("nested/deep.desktop"), "x").unwrap();
        let nested = dirs_state_token(&dirs);
        assert_ne!(installed, nested, "subdirectories are scanned too");

        tick();
        fs::remove_file(apps.join("new.desktop")).unwrap();
        assert_ne!(nested, dirs_state_token(&dirs), "a removal must be noticed");
    }

    #[test]
    fn editing_a_desktop_file_in_place_moves_the_token() {
        let root = temp_root("edit");
        let apps = root.join("applications");
        fs::create_dir_all(&apps).unwrap();
        let file = apps.join("app.desktop");
        fs::write(&file, "[Desktop Entry]\nName=Old\n").unwrap();
        let dirs = vec![apps.clone()];
        let pin = |secs: u64| {
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(when)
                .unwrap();
        };
        // Pin the times rather than rely on the filesystem's granularity.
        pin(1_000_000);
        let dir_mtime = fs::metadata(&apps).unwrap().modified().unwrap();
        let before = dirs_state_token(&dirs);

        fs::write(&file, "[Desktop Entry]\nName=New\n").unwrap();
        pin(2_000_000);
        assert_eq!(
            fs::metadata(&apps).unwrap().modified().unwrap(),
            dir_mtime,
            "an in-place write leaves the directory alone"
        );
        assert_ne!(before, dirs_state_token(&dirs), "the edit must be noticed");
    }

    #[test]
    fn a_directory_appearing_moves_the_token() {
        let root = temp_root("appear");
        let apps = root.join("applications");
        let dirs = vec![apps.clone()];
        let absent = dirs_state_token(&dirs);
        fs::create_dir_all(&apps).unwrap();
        assert_ne!(absent, dirs_state_token(&dirs));
    }
}

#[cfg(test)]
mod desktop_file_tests {
    use super::*;

    fn argv(exec: &str) -> Option<Vec<String>> {
        exec_argv(exec, "My App", "my-icon", Path::new("/apps/my.desktop"))
    }

    fn strings(words: &[&str]) -> Option<Vec<String>> {
        Some(words.iter().map(|w| w.to_string()).collect())
    }

    #[test]
    fn exec_lines_are_split_as_the_spec_says() {
        assert_eq!(argv("firefox %u"), strings(&["firefox"]));
        assert_eq!(
            argv(r#""/opt/My App/app" --flag %F"#),
            strings(&["/opt/My App/app", "--flag"])
        );
        assert_eq!(
            argv(r#"env "WINEPREFIX=/home/u/My Games" wine game.exe"#),
            strings(&["env", "WINEPREFIX=/home/u/My Games", "wine", "game.exe"])
        );
        // Inside quotes a backslash escapes " ` $ and \ (after the value's
        // own `\\` -> `\` unescaping).
        assert_eq!(
            argv(r#"sh -c "echo \\"hi\\" \\$HOME""#),
            strings(&["sh", "-c", r#"echo "hi" $HOME"#])
        );
        assert_eq!(argv("app   --a\t--b"), strings(&["app", "--a", "--b"]));
        assert_eq!(argv(r#"app "unterminated"#), None);
    }

    #[test]
    fn field_codes_expand_as_the_spec_says() {
        assert_eq!(argv("app %i"), strings(&["app", "--icon", "my-icon"]));
        assert_eq!(
            exec_argv("app %i", "N", "", Path::new("")),
            strings(&["app"]),
            "%i without an icon is nothing"
        );
        assert_eq!(argv("app --title=%c"), strings(&["app", "--title=My App"]));
        assert_eq!(argv("app %k"), strings(&["app", "/apps/my.desktop"]));
        assert_eq!(argv("app 100%%"), strings(&["app", "100%"]));
        assert_eq!(argv("app --open=%u x"), strings(&["app", "--open=", "x"]));
        assert_eq!(argv("app %d %D %n %N %v %m"), strings(&["app"]));
        // Flatpak's own markers are ordinary words.
        assert_eq!(
            argv("/usr/bin/flatpak run org.x.Y @@u %U @@"),
            strings(&["/usr/bin/flatpak", "run", "org.x.Y", "@@u", "@@"])
        );
    }

    #[test]
    fn string_values_are_unescaped() {
        assert_eq!(unescape_value(r"A\sB\tC\\D\qE"), "A B\tC\\D\\qE");
    }

    #[test]
    fn locale_suffixes_follow_the_spec_order() {
        assert_eq!(
            locale_suffixes("ru_RU.UTF-8@latin"),
            ["ru_RU@latin", "ru_RU", "ru@latin", "ru"]
        );
        assert_eq!(locale_suffixes("ru_RU.UTF-8"), ["ru_RU", "ru"]);
        assert_eq!(locale_suffixes("de"), ["de"]);
        assert!(locale_suffixes("C.UTF-8").is_empty());
        assert!(locale_suffixes("POSIX").is_empty());
        assert!(locale_suffixes("").is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("riss-desktop-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn context(locale: &str, desktop: &str) -> DesktopContext {
        DesktopContext {
            locales: locale_suffixes(locale),
            desktops: desktop
                .split(':')
                .filter(|d| !d.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    fn parse(contents: &str, context: &DesktopContext) -> Option<AppEntry> {
        // Tests run in parallel: every call gets its own file.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = temp_dir(&format!("parse-{n}"));
        let path = dir.join("app.desktop");
        fs::write(&path, contents).unwrap();
        parse_desktop_file(&path, context)
    }

    #[test]
    fn names_follow_the_users_locale() {
        let file = "[Desktop Entry]\nType=Application\nExec=files\nName=Files\nName[ru]=Файлы\nName[ru_RU]=Файлы (RU)\nComment=Browse\nComment[ru]=Обзор\n";
        let ru = parse(file, &context("ru_RU.UTF-8", "")).unwrap();
        assert_eq!(ru.name, "Файлы (RU)");
        assert_eq!(ru.comment, "Обзор");
        let ua = parse(file, &context("ru_UA.UTF-8", "")).unwrap();
        assert_eq!(ua.name, "Файлы");
        let en = parse(file, &context("en_US.UTF-8", "")).unwrap();
        assert_eq!(en.name, "Files");
        assert_eq!(en.comment, "Browse");
    }

    #[test]
    fn only_show_in_and_not_show_in_follow_the_current_desktop() {
        let only_gnome = "[Desktop Entry]\nName=G\nExec=g\nOnlyShowIn=GNOME;\n";
        assert!(parse(only_gnome, &context("", "ubuntu:GNOME")).is_some());
        assert!(parse(only_gnome, &context("", "KDE")).is_none());
        assert!(
            parse(only_gnome, &context("", "")).is_none(),
            "GLib hides it too"
        );
        let not_kde = "[Desktop Entry]\nName=K\nExec=k\nNotShowIn=KDE;LXQt;\n";
        assert!(parse(not_kde, &context("", "KDE")).is_none());
        assert!(parse(not_kde, &context("", "sway")).is_some());
    }

    #[test]
    fn missing_try_exec_programs_hide_the_app() {
        let ctx = context("", "");
        let gone = "[Desktop Entry]\nName=Gone\nExec=gone\nTryExec=/nonexistent/riss-gone\n";
        assert!(parse(gone, &ctx).is_none());
        let sh = "[Desktop Entry]\nName=Sh\nExec=sh\nTryExec=sh\n";
        assert!(parse(sh, &ctx).is_some(), "found on PATH");
    }

    #[test]
    fn entries_that_cannot_be_shown_are_skipped() {
        let ctx = context("", "");
        assert!(parse("[Desktop Entry]\nName=No exec\n", &ctx).is_none());
        assert!(parse("[Desktop Entry]\nName=L\nExec=x\nType=Link\n", &ctx).is_none());
        assert!(parse("[Desktop Entry]\nName=H\nExec=x\nNoDisplay=true\n", &ctx).is_none());
        assert!(parse("[Desktop Entry]\nName=H\nExec=x\nNoDisplay=false\n", &ctx).is_some());
        // Keys of other groups (desktop actions) do not leak in.
        let action = "[Desktop Entry]\nName=Main\nExec=main\n[Desktop Action new]\nName=New\nExec=main --new\n";
        let app = parse(action, &ctx).unwrap();
        assert_eq!((app.name.as_str(), app.exec.as_str()), ("Main", "main"));
        // Spaces around `=` are allowed.
        assert_eq!(
            parse("[Desktop Entry]\nName = Spaced\nExec = s\n", &ctx)
                .unwrap()
                .name,
            "Spaced"
        );
    }

    #[test]
    fn a_users_copy_overrides_and_can_hide_the_system_one() {
        let root = temp_dir("precedence");
        let user = root.join("user/applications");
        let system = root.join("system/applications");
        fs::create_dir_all(user.join("kde")).unwrap();
        fs::create_dir_all(system.join("kde")).unwrap();
        let write = |dir: &Path, file: &str, body: &str| fs::write(dir.join(file), body).unwrap();
        // Hidden by the user's menu editor.
        write(
            &system,
            "hidden.desktop",
            "[Desktop Entry]\nName=Hidden App\nExec=hidden\n",
        );
        write(
            &user,
            "hidden.desktop",
            "[Desktop Entry]\nName=Hidden App\nExec=hidden\nNoDisplay=true\n",
        );
        // Renamed by the user, with a different Exec line too.
        write(
            &system,
            "edit.desktop",
            "[Desktop Entry]\nName=Editor\nExec=editor %F\n",
        );
        write(
            &user,
            "edit.desktop",
            "[Desktop Entry]\nName=My Editor\nExec=editor --new-window %F\n",
        );
        // Same ID through a subdirectory (`kde/tool.desktop` is `kde-tool.desktop`).
        write(
            &system.join("kde"),
            "tool.desktop",
            "[Desktop Entry]\nName=Tool\nExec=tool\n",
        );
        write(
            &user,
            "kde-tool.desktop",
            "[Desktop Entry]\nName=Tool\nExec=tool\nHidden=true\n",
        );
        write(
            &system,
            "plain.desktop",
            "[Desktop Entry]\nName=Plain\nExec=plain\n",
        );

        let apps = discover_in(&[user, system], &context("", ""));
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["My Editor", "Plain"]);
        assert_eq!(apps[0].exec, "editor --new-window %F");
    }

    #[test]
    fn a_symlink_loop_does_not_overflow_the_stack() {
        let root = temp_dir("loop");
        let apps = root.join("applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("a.desktop"), "[Desktop Entry]\nName=A\nExec=a\n").unwrap();
        std::os::unix::fs::symlink(&apps, apps.join("loop")).unwrap();
        let found = discover_in(&[apps], &context("", ""));
        assert_eq!(found.len(), 1, "the looped copies share the exec");
    }

    #[test]
    fn terminal_and_path_are_read_at_launch() {
        let dir = temp_dir("launch-keys");
        let path = dir.join("top.desktop");
        fs::write(
            &path,
            "[Desktop Entry]\nName=top\nExec=htop\nTerminal=true\nPath=/tmp/my\\sdir\n[Desktop Action x]\nTerminal=false\n",
        )
        .unwrap();
        assert_eq!(
            LaunchKeys::read(&path),
            LaunchKeys {
                terminal: true,
                working_dir: Some(PathBuf::from("/tmp/my dir")),
            }
        );
        assert_eq!(LaunchKeys::read(Path::new("")), LaunchKeys::default());
        assert_eq!(
            LaunchKeys::read(&dir.join("missing.desktop")),
            LaunchKeys::default()
        );
    }
}
