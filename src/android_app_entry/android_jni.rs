// JNI bridge for Android - reads installed apps and launches them

use jni::objects::{JIntArray, JObject, JValue};
use jni::sys::{jobject, JavaVM as JavaVMPtr};
use jni::JNIEnv;
use log::{error, info};
use once_cell::sync::OnceCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;
use winit::platform::android::activity::AndroidApp;

use crate::android_app_entry::{AppEntry, IconPixels};
use crate::ui::insets::WindowGeometry;

/// Global storage for the AndroidApp reference
static ANDROID_APP: OnceCell<Mutex<AndroidApp>> = OnceCell::new();

/// Store the AndroidApp for later use.
///
/// Set once per process: `android_main` restarts the process instead of
/// running a second Activity instance in it, so the stored app is always
/// the live Activity's and never a destroyed one.
pub fn set_android_app(app: AndroidApp) {
    let _ = ANDROID_APP.set(Mutex::new(app));
    info!("AndroidApp stored successfully");
}

/// A handle to the stored AndroidApp.
///
/// `AndroidApp` is a cheap reference-counted handle, so this returns a clone
/// and releases the lock at once. It used to return the `MutexGuard`, and
/// every caller held it for its whole JNI conversation: app discovery on the
/// loader thread kept it for the full package walk, while the UI thread
/// locks it on every frame for the window insets (`window_geometry`). The
/// "background" loader therefore froze the UI for as long as discovery ran,
/// and an icon render blocked the inset watcher the same way.
fn get_android_app() -> Option<AndroidApp> {
    ANDROID_APP
        .get()
        .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

/// Clear a pending Java exception so the next JNI call on this thread is not
/// poisoned by it.
fn clear_exception(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// Window size and visible content rect. With `adjustResize` the content
/// rect shrinks while the keyboard is open; the native window does not.
pub fn window_geometry() -> Option<WindowGeometry> {
    let app = get_android_app()?;
    let window = app.native_window()?;
    let rect = app.content_rect();
    Some(WindowGeometry {
        width: window.width(),
        height: window.height(),
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    })
}

/// App-private storage directory (the `Context.getFilesDir()` equivalent).
///
/// Used for `settings.json` and `history.json`: the process working directory
/// is not writable on Android, so nothing may be stored relative to it.
pub fn internal_data_path() -> Option<PathBuf> {
    let path = get_android_app().and_then(|app| app.internal_data_path());
    if path.is_none() {
        error!("Could not resolve the Android internal data path");
    }
    path
}

/// Discover the launchable applications.
///
/// KISS's `LoadAppPojos` asks the system for the launcher activities in one
/// call (`LauncherApps.getActivityList`) and reads each label from the
/// returned object. RISS used to ask for *every* installed package
/// (`getInstalledApplications`, a few hundred on a typical phone, most of
/// them not launchable) and then call `getLaunchIntentForPackage` for each
/// one -- a binder round trip per package, each of which runs two intent
/// resolutions inside the package manager. `queryIntentActivities` for
/// `MAIN`/`LAUNCHER` is the one-call equivalent available on every API level
/// RISS supports, and it returns only what a launcher can show.
///
/// Every entry is read inside its own JNI local frame. The old loop leaked
/// several local references per package (labels, `toString()` results, the
/// class lookups inside `get_string`) and could overflow the local reference
/// table on a phone with many packages.
pub fn discover_apps_jni() -> Vec<AppEntry> {
    let Some(app) = get_android_app() else {
        error!("AndroidApp not initialized");
        return Vec::new();
    };

    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        error!("JavaVM pointer is null");
        return Vec::new();
    }
    let vm = match unsafe { jni::JavaVM::from_raw(vm_ptr) } {
        Ok(vm) => vm,
        Err(e) => {
            error!("Failed to create JavaVM: {:?}", e);
            return Vec::new();
        }
    };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as jobject) };
    // The loader thread lives as long as the process and comes back here on
    // every rescan: attach it once instead of creating and tearing down a
    // Java thread per scan. Every reference below lives in a local frame, so
    // nothing accumulates on the permanently attached thread.
    let mut env = match vm.attach_current_thread_permanently() {
        Ok(env) => env,
        Err(e) => {
            error!("Failed to attach thread: {:?}", e);
            return Vec::new();
        }
    };

    let mut apps = env
        .with_local_frame(32, |env| {
            Ok::<_, jni::errors::Error>(discover_with_package_manager(env, &activity))
        })
        .unwrap_or_default();
    clear_exception(&mut env);

    // `sort_by_cached_key` lowercases each name once, not twice per
    // comparison.
    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    info!("Processed {} launchable applications", apps.len());
    apps
}

fn discover_with_package_manager(env: &mut JNIEnv, activity: &JObject) -> Vec<AppEntry> {
    let pm = match env
        .call_method(
            activity,
            "getPackageManager",
            "()Landroid/content/pm/PackageManager;",
            &[],
        )
        .and_then(|value| value.l())
    {
        Ok(pm) if !pm.is_null() => pm,
        _ => {
            clear_exception(env);
            error!("Failed to get PackageManager");
            return Vec::new();
        }
    };

    if let Some(apps) = discover_launcher_activities(env, &pm).filter(|apps| !apps.is_empty()) {
        return apps;
    }
    // The single query failed or found nothing (it should not -- this very
    // launcher answers it): fall back to the old per-package walk rather
    // than showing an empty drawer.
    clear_exception(env);
    error!("queryIntentActivities failed; falling back to the per-package walk");
    discover_installed_applications(env, &pm)
}

/// `PackageManager.queryIntentActivities(MAIN/LAUNCHER)`: one binder call
/// for the whole drawer. One entry per package -- RISS keys launches,
/// history and favorites by package name -- keeping the first activity the
/// system lists, which is what `getLaunchIntentForPackage` resolves to.
fn discover_launcher_activities(env: &mut JNIEnv, pm: &JObject) -> Option<Vec<AppEntry>> {
    let action = env.new_string("android.intent.action.MAIN").ok()?;
    let intent = env
        .new_object(
            "android/content/Intent",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&action)],
        )
        .ok()?;
    let category = env.new_string("android.intent.category.LAUNCHER").ok()?;
    env.call_method(
        &intent,
        "addCategory",
        "(Ljava/lang/String;)Landroid/content/Intent;",
        &[JValue::Object(&category)],
    )
    .ok()?;
    let resolved = env
        .call_method(
            pm,
            "queryIntentActivities",
            "(Landroid/content/Intent;I)Ljava/util/List;",
            &[JValue::Object(&intent), JValue::Int(0)],
        )
        .ok()?
        .l()
        .ok()?;
    if resolved.is_null() {
        return None;
    }
    let size = env
        .call_method(&resolved, "size", "()I", &[])
        .ok()?
        .i()
        .unwrap_or(0);
    info!("Found {} launcher activities", size);

    let mut apps: Vec<AppEntry> = Vec::with_capacity(size.max(0) as usize);
    let mut seen = std::collections::HashSet::with_capacity(size.max(0) as usize);
    for i in 0..size {
        let entry = env
            .with_local_frame(16, |env| {
                Ok::<_, jni::errors::Error>(entry_from_resolve_info(env, pm, &resolved, i))
            })
            .ok()
            .flatten();
        clear_exception(env);
        if let Some(entry) = entry {
            if seen.insert(entry.exec.clone()) {
                apps.push(entry);
            }
        }
    }
    Some(apps)
}

/// Read one `ResolveInfo` of the launcher query into an entry.
fn entry_from_resolve_info(
    env: &mut JNIEnv,
    pm: &JObject,
    list: &JObject,
    index: i32,
) -> Option<AppEntry> {
    let resolve_info = env
        .call_method(list, "get", "(I)Ljava/lang/Object;", &[JValue::Int(index)])
        .ok()?
        .l()
        .ok()?;
    if resolve_info.is_null() {
        return None;
    }
    let activity_info = env
        .get_field(
            &resolve_info,
            "activityInfo",
            "Landroid/content/pm/ActivityInfo;",
        )
        .ok()?
        .l()
        .ok()?;
    if activity_info.is_null() {
        return None;
    }
    let app_info = env
        .get_field(
            &activity_info,
            "applicationInfo",
            "Landroid/content/pm/ApplicationInfo;",
        )
        .ok()?
        .l()
        .ok()?;
    if app_info.is_null() {
        return None;
    }
    let package_name_obj = env
        .get_field(&activity_info, "packageName", "Ljava/lang/String;")
        .ok()?
        .l()
        .ok()?;
    if package_name_obj.is_null() {
        return None;
    }
    let package_name: String = env.get_string((&package_name_obj).into()).ok()?.into();

    // `ResolveInfo.loadLabel`: the activity's label, falling back to the
    // application's -- the label KISS shows (`LauncherActivityInfo.getLabel`).
    let label = env
        .call_method(
            &resolve_info,
            "loadLabel",
            "(Landroid/content/pm/PackageManager;)Ljava/lang/CharSequence;",
            &[JValue::Object(pm)],
        )
        .and_then(|value| value.l())
        .ok()
        .filter(|label| !label.is_null());
    clear_exception(env);
    let name = label
        .and_then(|label| char_sequence_to_string(env, &label))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| package_name.clone());

    Some(build_entry(env, &app_info, package_name, name))
}

fn char_sequence_to_string(env: &mut JNIEnv, sequence: &JObject) -> Option<String> {
    let string = env
        .call_method(sequence, "toString", "()Ljava/lang/String;", &[])
        .ok()?
        .l()
        .ok()?;
    if string.is_null() {
        return None;
    }
    let value: String = env.get_string((&string).into()).ok()?.into();
    Some(value)
}

/// The fields every discovery path reads from an `ApplicationInfo`.
fn build_entry(
    env: &mut JNIEnv,
    app_info: &JObject,
    package_name: String,
    name: String,
) -> AppEntry {
    let flags = env
        .get_field(app_info, "flags", "I")
        .and_then(|value| value.i())
        .unwrap_or(0);
    clear_exception(env);
    let is_system = (flags & 1) != 0;
    let category = get_app_category(env, app_info);
    let tags = build_tags_from_package(&package_name);

    AppEntry {
        name,
        comment: package_name.clone(),
        // Use package name as icon identifier (icons are loaded lazily).
        icon: package_name.clone(),
        exec: package_name,
        categories: if category.is_empty() {
            vec![if is_system {
                "System".to_string()
            } else {
                "Application".to_string()
            }]
        } else {
            vec![category]
        },
        tags,
        desktop_file: std::path::PathBuf::new(),
        launch_count: 0,
        last_launched: 0,
        is_favorite: false,
        is_system,
    }
}

/// The pre-KISS discovery: every installed package, then a launch-intent
/// lookup per package. Kept only as the fallback of
/// [`discover_with_package_manager`].
fn discover_installed_applications(env: &mut JNIEnv, pm: &JObject) -> Vec<AppEntry> {
    let installed_apps = match env
        .call_method(
            pm,
            "getInstalledApplications",
            "(I)Ljava/util/List;",
            &[JValue::Int(128)], // GET_META_DATA
        )
        .and_then(|value| value.l())
    {
        Ok(list) if !list.is_null() => list,
        _ => {
            clear_exception(env);
            error!("Failed to get installed apps");
            return Vec::new();
        }
    };

    let size = env
        .call_method(&installed_apps, "size", "()I", &[])
        .and_then(|value| value.i())
        .unwrap_or(0);
    info!("Found {} installed applications", size);

    let mut apps = Vec::new();
    for i in 0..size {
        let entry = env
            .with_local_frame(16, |env| {
                let app_info = env
                    .call_method(
                        &installed_apps,
                        "get",
                        "(I)Ljava/lang/Object;",
                        &[JValue::Int(i)],
                    )
                    .and_then(|value| value.l());
                Ok::<_, jni::errors::Error>(match app_info {
                    Ok(app_info) if !app_info.is_null() => process_app_info(env, pm, &app_info),
                    _ => None,
                })
            })
            .ok()
            .flatten();
        clear_exception(env);
        if let Some(entry) = entry {
            apps.push(entry);
        }
    }
    apps
}

/// Process a single ApplicationInfo object (fallback path).
fn process_app_info(env: &mut JNIEnv, pm: &JObject, app_info: &JObject) -> Option<AppEntry> {
    let package_name_obj = env
        .get_field(app_info, "packageName", "Ljava/lang/String;")
        .ok()?
        .l()
        .ok()?;
    if package_name_obj.is_null() {
        return None;
    }
    let package_name: String = env.get_string((&package_name_obj).into()).ok()?.into();

    // Check if this app has a launch intent
    let launch_intent = env
        .call_method(
            pm,
            "getLaunchIntentForPackage",
            "(Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&package_name_obj)],
        )
        .ok()?
        .l()
        .ok()?;
    if launch_intent.is_null() {
        return None;
    }

    let label = env
        .call_method(
            pm,
            "getApplicationLabel",
            "(Landroid/content/pm/ApplicationInfo;)Ljava/lang/CharSequence;",
            &[JValue::Object(app_info)],
        )
        .and_then(|value| value.l())
        .ok()
        .filter(|label| !label.is_null());
    clear_exception(env);
    let name = label
        .and_then(|label| char_sequence_to_string(env, &label))
        .unwrap_or_else(|| package_name.clone());

    Some(build_entry(env, app_info, package_name, name))
}

/// The package-change sequence number seen last, the argument for the next
/// `getChangedPackages` call.
static LAST_CHANGE_SEQUENCE: AtomicI32 = AtomicI32::new(0);

/// `PackageManager`'s package-change sequence number (API 26+): a counter the
/// system bumps on every install, removal, update or enable-state change.
/// Comparing it with the value read at the last scan tells whether a rescan
/// can find anything, which is the question KISS gets answered by
/// `LauncherApps.Callback`.
///
/// Asked incrementally: `getChangedPackages(last)` returns `null` when
/// nothing changed since `last`, so the usual answer allocates nothing on the
/// Java side. Asking with 0 every time would build the list of every package
/// changed since boot on each check.
///
/// `None` on API 21-25, where the method does not exist, and on any JNI
/// failure: the caller then rescans, which is always correct.
pub fn package_change_sequence() -> Option<u64> {
    let app = get_android_app()?;
    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        return None;
    }
    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr).ok()? };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as jobject) };
    // Runs on the loader thread, like discovery; see `discover_apps_jni`.
    let mut env = vm.attach_current_thread_permanently().ok()?;
    let result = env
        .with_local_frame(8, |env| {
            Ok::<_, jni::errors::Error>(read_change_sequence(env, &activity))
        })
        .ok()
        .flatten();
    clear_exception(&mut env);
    result
}

/// `Build.VERSION.SDK_INT`, read once.
fn sdk_int(env: &mut JNIEnv) -> i32 {
    static SDK_INT: OnceCell<i32> = OnceCell::new();
    if let Some(sdk) = SDK_INT.get() {
        return *sdk;
    }
    let sdk = env
        .get_static_field("android/os/Build$VERSION", "SDK_INT", "I")
        .and_then(|value| value.i());
    clear_exception(env);
    match sdk {
        Ok(sdk) => *SDK_INT.get_or_init(|| sdk),
        Err(_) => 0,
    }
}

fn read_change_sequence(env: &mut JNIEnv, activity: &JObject) -> Option<u64> {
    if sdk_int(env) < 26 {
        return None;
    }
    let pm = env
        .call_method(
            activity,
            "getPackageManager",
            "()Landroid/content/pm/PackageManager;",
            &[],
        )
        .ok()?
        .l()
        .ok()?;
    if pm.is_null() {
        return None;
    }
    let last = LAST_CHANGE_SEQUENCE.load(Ordering::Acquire);
    let changed = env
        .call_method(
            &pm,
            "getChangedPackages",
            "(I)Landroid/content/pm/ChangedPackages;",
            &[JValue::Int(last)],
        )
        .ok()?
        .l()
        .ok()?;
    // `null`: nothing changed since `last`.
    if changed.is_null() {
        return Some(last as u32 as u64);
    }
    let sequence = env
        .call_method(&changed, "getSequenceNumber", "()I", &[])
        .ok()?
        .i()
        .ok()?;
    LAST_CHANGE_SEQUENCE.store(sequence, Ordering::Release);
    Some(sequence as u32 as u64)
}

fn get_app_category(env: &mut JNIEnv, app_info: &JObject) -> String {
    let category_val = match env.get_field(app_info, "category", "I") {
        Ok(val) => val.i().unwrap_or(-1),
        Err(_) => {
            // A failed read leaves a pending JNI exception (the API 21-25
            // edge of #13). If it is left set, the very next JNI call on
            // this thread misfires, so it must be cleared before returning.
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            return String::new();
        }
    };

    match category_val {
        0 => "Game".to_string(),
        1 => "Audio".to_string(),
        2 => "Video".to_string(),
        3 => "Image".to_string(),
        4 => "Social".to_string(),
        5 => "News".to_string(),
        6 => "Maps".to_string(),
        7 => "Productivity".to_string(),
        _ => String::new(),
    }
}

fn build_tags_from_package(package_name: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let parts: Vec<&str> = package_name.split('.').collect();
    for part in parts.iter().rev().take(3) {
        if !["com", "org", "net", "android"].contains(part) && !part.is_empty() {
            tags.push(part.to_string());
        }
    }
    tags.sort();
    tags.dedup();
    tags
}

/// Render an Android application's Drawable into a small RGBA bitmap.
pub fn load_app_icon_jni(package_name: &str) -> Option<IconPixels> {
    let app_guard = get_android_app()?;
    let app: &AndroidApp = &app_guard;
    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        return None;
    }

    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr).ok()? };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr() as jobject) };
    // Called on the icon decoder thread, once per icon: attach it once
    // rather than creating a Java thread per decode. The render runs in a
    // local frame, so no reference outlives the call.
    let mut env = vm.attach_current_thread_permanently().ok()?;
    let result = env
        .with_local_frame(32, |env| {
            Ok::<_, jni::errors::Error>(render_app_icon(env, &activity, package_name))
        })
        .ok()
        .flatten();

    // A package can disappear between discovery and rendering. Do not leave a
    // Java exception pending on the thread if that happens.
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    result
}

fn render_app_icon(env: &mut JNIEnv, activity: &JObject, package_name: &str) -> Option<IconPixels> {
    const ICON_SIZE: i32 = 96;

    let package_manager = env
        .call_method(
            activity,
            "getPackageManager",
            "()Landroid/content/pm/PackageManager;",
            &[],
        )
        .ok()?
        .l()
        .ok()?;
    let package = env.new_string(package_name).ok()?;
    let drawable = env
        .call_method(
            &package_manager,
            "getApplicationIcon",
            "(Ljava/lang/String;)Landroid/graphics/drawable/Drawable;",
            &[JValue::Object(&package)],
        )
        .ok()?
        .l()
        .ok()?;
    let config = env
        .get_static_field(
            "android/graphics/Bitmap$Config",
            "ARGB_8888",
            "Landroid/graphics/Bitmap$Config;",
        )
        .ok()?
        .l()
        .ok()?;
    let bitmap = env
        .call_static_method(
            "android/graphics/Bitmap",
            "createBitmap",
            "(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;",
            &[
                JValue::Int(ICON_SIZE),
                JValue::Int(ICON_SIZE),
                JValue::Object(&config),
            ],
        )
        .ok()?
        .l()
        .ok()?;
    let canvas = env
        .new_object(
            "android/graphics/Canvas",
            "(Landroid/graphics/Bitmap;)V",
            &[JValue::Object(&bitmap)],
        )
        .ok()?;

    env.call_method(
        &drawable,
        "setBounds",
        "(IIII)V",
        &[
            JValue::Int(0),
            JValue::Int(0),
            JValue::Int(ICON_SIZE),
            JValue::Int(ICON_SIZE),
        ],
    )
    .ok()?;
    env.call_method(
        &drawable,
        "draw",
        "(Landroid/graphics/Canvas;)V",
        &[JValue::Object(&canvas)],
    )
    .ok()?;

    let pixels_array: JIntArray = env.new_int_array(ICON_SIZE * ICON_SIZE).ok()?;
    env.call_method(
        &bitmap,
        "getPixels",
        "([IIIIIII)V",
        &[
            JValue::Object(&pixels_array),
            JValue::Int(0),
            JValue::Int(ICON_SIZE),
            JValue::Int(0),
            JValue::Int(0),
            JValue::Int(ICON_SIZE),
            JValue::Int(ICON_SIZE),
        ],
    )
    .ok()?;

    let mut argb_pixels = vec![0; (ICON_SIZE * ICON_SIZE) as usize];
    env.get_int_array_region(&pixels_array, 0, &mut argb_pixels)
        .ok()?;
    let mut rgba = Vec::with_capacity(argb_pixels.len() * 4);
    for pixel in argb_pixels {
        let pixel = pixel as u32;
        rgba.extend_from_slice(&[
            ((pixel >> 16) & 0xff) as u8,
            ((pixel >> 8) & 0xff) as u8,
            (pixel & 0xff) as u8,
            ((pixel >> 24) & 0xff) as u8,
        ]);
    }

    Some((ICON_SIZE as usize, ICON_SIZE as usize, rgba))
}

/// Open a URL in the default browser (the KISS web provider on Android).
pub fn open_url_jni(url: &str) -> Result<(), String> {
    let app_guard = get_android_app().ok_or("AndroidApp not initialized")?;

    let app: &AndroidApp = &app_guard;
    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        return Err("JavaVM pointer is null".to_string());
    }

    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) }
        .map_err(|e| format!("Failed to create JavaVM: {:?}", e))?;

    let activity_obj = app.activity_as_ptr() as jobject;
    let activity = unsafe { JObject::from_raw(activity_obj) };

    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {:?}", e))?;

    // new Intent()
    let intent_class = env
        .find_class("android/content/Intent")
        .map_err(|e| format!("Intent class not found: {:?}", e))?;
    let intent = env
        .new_object(&intent_class, "()V", &[])
        .map_err(|e| format!("Failed to create intent: {:?}", e))?;

    // intent.setAction(Intent.ACTION_VIEW)
    let action: jni::objects::JString = env
        .new_string("android.intent.action.VIEW")
        .map_err(|e| format!("Failed to create action string: {:?}", e))?
        .into();
    env.call_method(
        &intent,
        "setAction",
        "(Ljava/lang/String;)Landroid/content/Intent;",
        &[JValue::Object(&action)],
    )
    .map_err(|e| format!("Failed to set the intent action: {:?}", e))?;

    // intent.setData(Uri.parse(url))
    let url_string: jni::objects::JString = env
        .new_string(url)
        .map_err(|e| format!("Failed to create url string: {:?}", e))?
        .into();
    // `Uri.parse` is a *static* method: looking the class up and then calling
    // "parse" on the class object is an instance call on java.lang.Class, which
    // never resolves — the intent silently failed and left a pending JNI
    // exception behind (issue #59).
    let uri = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&url_string)],
        )
        .map_err(|e| format!("Failed to parse the url: {:?}", e))?
        .l()
        .map_err(|e| format!("Uri.parse returned nothing: {:?}", e))?;
    env.call_method(
        &intent,
        "setData",
        "(Landroid/net/Uri;)Landroid/content/Intent;",
        &[JValue::Object(&uri)],
    )
    .map_err(|e| format!("Failed to set the intent data: {:?}", e))?;

    // activity.startActivity(intent)
    env.call_method(
        &activity,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&intent)],
    )
    .map_err(|e| format!("Failed to open the url: {:?}", e))?;

    info!("Opened: {}", url);
    Ok(())
}

/// Launch an app by its package name
pub fn launch_app_jni(package_name: &str) -> Result<(), String> {
    let app_guard = get_android_app().ok_or("AndroidApp not initialized")?;

    let app: &AndroidApp = &app_guard;
    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        return Err("JavaVM pointer is null".to_string());
    }

    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) }
        .map_err(|e| format!("Failed to create JavaVM: {:?}", e))?;

    let activity_obj = app.activity_as_ptr() as jobject;
    let activity = unsafe { JObject::from_raw(activity_obj) };

    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {:?}", e))?;

    let pm = env
        .call_method(
            &activity,
            "getPackageManager",
            "()Landroid/content/pm/PackageManager;",
            &[],
        )
        .map_err(|e| format!("Failed to get PackageManager: {:?}", e))?
        .l()
        .map_err(|e| format!("Failed to get PM object: {:?}", e))?;

    let package_jstr = env
        .new_string(package_name)
        .map_err(|e| format!("Failed to create string: {:?}", e))?;

    let launch_intent = env
        .call_method(
            &pm,
            "getLaunchIntentForPackage",
            "(Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&package_jstr)],
        )
        .map_err(|e| format!("Failed to get launch intent: {:?}", e))?
        .l()
        .map_err(|e| format!("Failed to get intent: {:?}", e))?;

    if launch_intent.is_null() {
        return Err(format!("No launch intent for {}", package_name));
    }

    // Add FLAG_ACTIVITY_NEW_TASK
    let _ = env.call_method(
        &launch_intent,
        "addFlags",
        "(I)Landroid/content/Intent;",
        &[JValue::Int(0x10000000)],
    );

    env.call_method(
        &activity,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&launch_intent)],
    )
    .map_err(|e| format!("Failed to start activity: {:?}", e))?;

    info!("Launched: {}", package_name);
    Ok(())
}

/// Launch the system package uninstaller for an application
pub fn uninstall_app_jni(package_name: &str) -> Result<(), String> {
    let app_guard = get_android_app().ok_or("AndroidApp not initialized")?;

    let app: &AndroidApp = &app_guard;
    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        return Err("JavaVM pointer is null".to_string());
    }

    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) }
        .map_err(|e| format!("Failed to create JavaVM: {:?}", e))?;

    let activity_obj = app.activity_as_ptr() as jobject;
    let activity = unsafe { JObject::from_raw(activity_obj) };

    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {:?}", e))?;

    let uri_string = env
        .new_string(format!("package:{package_name}"))
        .map_err(|e| format!("Failed to create URI string: {:?}", e))?;

    let uri = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&uri_string)],
        )
        .map_err(|e| format!("Failed to parse Uri: {:?}", e))?
        .l()
        .map_err(|e| format!("Failed to get Uri object: {:?}", e))?;

    let action = env
        .new_string("android.intent.action.DELETE")
        .map_err(|e| format!("Failed to create action string: {:?}", e))?;

    let intent = env
        .new_object(
            "android/content/Intent",
            "(Ljava/lang/String;Landroid/net/Uri;)V",
            &[JValue::Object(&action), JValue::Object(&uri)],
        )
        .map_err(|e| format!("Failed to create Intent: {:?}", e))?;

    let _ = env.call_method(
        &intent,
        "addFlags",
        "(I)Landroid/content/Intent;",
        &[JValue::Int(0x10000000)], // FLAG_ACTIVITY_NEW_TASK
    );

    env.call_method(
        &activity,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&intent)],
    )
    .map_err(|e| format!("Failed to start activity: {:?}", e))?;

    info!("Uninstall launched for: {}", package_name);
    Ok(())
}

/// Open the system Application Details / App Info screen for a package
pub fn open_app_info_jni(package_name: &str) -> Result<(), String> {
    let app_guard = get_android_app().ok_or("AndroidApp not initialized")?;

    let app: &AndroidApp = &app_guard;
    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        return Err("JavaVM pointer is null".to_string());
    }

    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) }
        .map_err(|e| format!("Failed to create JavaVM: {:?}", e))?;

    let activity_obj = app.activity_as_ptr() as jobject;
    let activity = unsafe { JObject::from_raw(activity_obj) };

    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {:?}", e))?;

    let uri_string = env
        .new_string(format!("package:{package_name}"))
        .map_err(|e| format!("Failed to create URI string: {:?}", e))?;

    let uri = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&uri_string)],
        )
        .map_err(|e| format!("Failed to parse Uri: {:?}", e))?
        .l()
        .map_err(|e| format!("Failed to get Uri object: {:?}", e))?;

    let action = env
        .new_string("android.settings.APPLICATION_DETAILS_SETTINGS")
        .map_err(|e| format!("Failed to create action string: {:?}", e))?;

    let intent = env
        .new_object(
            "android/content/Intent",
            "(Ljava/lang/String;Landroid/net/Uri;)V",
            &[JValue::Object(&action), JValue::Object(&uri)],
        )
        .map_err(|e| format!("Failed to create Intent: {:?}", e))?;

    let _ = env.call_method(
        &intent,
        "addFlags",
        "(I)Landroid/content/Intent;",
        &[JValue::Int(0x10000000)], // FLAG_ACTIVITY_NEW_TASK
    );

    env.call_method(
        &activity,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&intent)],
    )
    .map_err(|e| format!("Failed to start activity: {:?}", e))?;

    info!("App info opened for: {}", package_name);
    Ok(())
}

/// Open the package in the app store (or web browser if no store app is available)
pub fn view_in_store_jni(package_name: &str) -> Result<(), String> {
    let app_guard = get_android_app().ok_or("AndroidApp not initialized")?;

    let app: &AndroidApp = &app_guard;
    let vm_ptr = app.vm_as_ptr() as *mut JavaVMPtr;
    if vm_ptr.is_null() {
        return Err("JavaVM pointer is null".to_string());
    }

    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr) }
        .map_err(|e| format!("Failed to create JavaVM: {:?}", e))?;

    let activity_obj = app.activity_as_ptr() as jobject;
    let activity = unsafe { JObject::from_raw(activity_obj) };

    let mut env = vm
        .attach_current_thread()
        .map_err(|e| format!("Failed to attach thread: {:?}", e))?;

    let action = env
        .new_string("android.intent.action.VIEW")
        .map_err(|e| format!("Failed to create action string: {:?}", e))?;

    let start_view = |env: &mut JNIEnv, uri_str: &str| -> Result<(), String> {
        let uri_jstr = env
            .new_string(uri_str)
            .map_err(|e| format!("Failed to create URI string: {:?}", e))?;
        let uri = env
            .call_static_method(
                "android/net/Uri",
                "parse",
                "(Ljava/lang/String;)Landroid/net/Uri;",
                &[JValue::Object(&uri_jstr)],
            )
            .map_err(|e| format!("Failed to parse Uri: {:?}", e))?
            .l()
            .map_err(|e| format!("Failed to get Uri object: {:?}", e))?;

        let intent = env
            .new_object(
                "android/content/Intent",
                "(Ljava/lang/String;Landroid/net/Uri;)V",
                &[JValue::Object(&action), JValue::Object(&uri)],
            )
            .map_err(|e| format!("Failed to create Intent: {:?}", e))?;

        let _ = env.call_method(
            &intent,
            "addFlags",
            "(I)Landroid/content/Intent;",
            &[JValue::Int(0x10000000)], // FLAG_ACTIVITY_NEW_TASK
        );

        env.call_method(
            &activity,
            "startActivity",
            "(Landroid/content/Intent;)V",
            &[JValue::Object(&intent)],
        )
        .map_err(|e| format!("Failed to start activity: {:?}", e))?;

        Ok(())
    };

    let market_uri = format!("market://details?id={package_name}");
    if start_view(&mut env, &market_uri).is_err() {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        let web_uri = format!("https://play.google.com/store/apps/details?id={package_name}");
        start_view(&mut env, &web_uri)?;
    }

    info!("View in store opened for: {}", package_name);
    Ok(())
}

/// `android.graphics.PixelFormat.TRANSLUCENT`: let the system pick a pixel
/// format with alpha bits.
const PIXEL_FORMAT_TRANSLUCENT: i32 = -3;

/// Give the launcher window an alpha channel so the home-screen wallpaper can
/// be seen through it.
///
/// `NativeActivity.onCreate()` hard-codes `getWindow().setFormat(RGB_565)`, and
/// a 16-bit window has no alpha bits at all: the launcher is opaque no matter
/// which theme or background colour it draws, so the wallpaper behind it is
/// never visible (issue #32). `Window.setFormat` is the public way back out —
/// `NativeActivity.setWindowFormat`, i.e. the `ANativeActivity_setWindowFormat`
/// NDK call, is nothing but a wrapper around it.
///
/// The manifest side of this is `Theme.Wallpaper`, which asks the window
/// manager to draw the wallpaper behind the activity; without an alpha channel
/// here that request cannot be honoured.
///
/// Window APIs have to be called on the Java main thread while `android_main`
/// runs on its own thread, so the call is queued to the main looper (which
/// `android_activity` wakes through an event fd). That puts it ahead of the
/// window's first traversal, and the surface is only created by that
/// traversal — so the very first surface already has alpha.
pub fn make_window_translucent_jni() {
    let app = match get_android_app() {
        Some(guard) => guard.clone(),
        None => {
            error!("AndroidApp not initialized; the window keeps its opaque format");
            return;
        }
    };

    // The callback owns its own handle: moving `app` into the closure while
    // `run_on_java_main_thread(&self)` still borrows it is E0505, which broke
    // the Android build of the wallpaper fix.
    let app_cb = app.clone();
    app.run_on_java_main_thread(Box::new(move || {
        let vm_ptr = app_cb.vm_as_ptr() as *mut JavaVMPtr;
        if vm_ptr.is_null() {
            error!("JavaVM pointer is null; cannot make the window translucent");
            return;
        }
        let vm = match unsafe { jni::JavaVM::from_raw(vm_ptr) } {
            Ok(vm) => vm,
            Err(e) => {
                error!("Failed to create JavaVM: {:?}", e);
                return;
            }
        };
        // The main thread is already attached; jni turns that into a no-op
        // guard, so this never detaches it again.
        let mut env = match vm.attach_current_thread() {
            Ok(env) => env,
            Err(e) => {
                error!("Failed to attach thread: {:?}", e);
                return;
            }
        };

        let activity = unsafe { JObject::from_raw(app_cb.activity_as_ptr() as jobject) };
        let window = match env
            .call_method(&activity, "getWindow", "()Landroid/view/Window;", &[])
            .and_then(|value| value.l())
        {
            Ok(window) if !window.is_null() => window,
            Ok(_) => {
                error!("getWindow() returned null; the window stays opaque");
                return;
            }
            Err(e) => {
                error!("getWindow() failed: {:?}", e);
                return;
            }
        };

        // Window.setFormat(PixelFormat.TRANSLUCENT)
        if let Err(e) = env.call_method(
            &window,
            "setFormat",
            "(I)V",
            &[JValue::Int(PIXEL_FORMAT_TRANSLUCENT)],
        ) {
            error!("Failed to set the window format: {:?}", e);
            return;
        }
        info!("Window format set to TRANSLUCENT: the wallpaper can show through");
    }));
}
