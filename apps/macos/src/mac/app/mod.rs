//! Running apps and screens, through AppKit.

use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::NSString;
use std::path::{Path, PathBuf};

mod launch;
mod process;
#[cfg(test)]
mod tests;
mod wallpaper;

pub(crate) use launch::{open_new_instance, send_reopen_event};
pub(crate) use process::{
    ProcessWatch, arguments, is_bundle_pid_running, launched_within, parent_pid, peer_pid_version,
    pid_version, process_path, processes_of, running_pid, running_pids,
};
use wallpaper::support_folder;
pub(crate) use wallpaper::{
    BUILT_IN_PICTURES, choose_wallpaper, custom_wallpaper, forget_screen_names, label_display,
    screen_name, set_custom_wallpaper, wallpaper_choice,
};
pub(crate) use wallpaper::{
    Step, finish_label, forget_labels, forget_screen_name, relabel_display, remember_screen_name,
    set_new_display, start_label,
};

pub(crate) fn is_running(bundle_id: &str) -> bool {
    !NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
        .is_empty()
}

/// The bundle's main executable, as its Info.plist names it.
pub(crate) fn main_executable(bundle: &Path) -> Option<PathBuf> {
    let plist = std::fs::read(bundle.join("Contents/Info.plist")).ok()?;
    let name = info_value(&plist, "CFBundleExecutable")?;
    let path = bundle.join("Contents/MacOS").join(name);
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

/// A string value from an Info.plist, XML or binary.
fn info_value(plist: &[u8], key: &str) -> Option<String> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::data::CFData;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::propertylist::{CFPropertyList, create_with_data};
    use core_foundation::string::CFString;
    let (list, _) = create_with_data(CFData::from_buffer(plist), 0).ok()?;
    // SAFETY: `create_with_data` returns an owned (+1) property list, so the
    // create rule takes over that retain count.
    let list =
        unsafe { CFPropertyList::wrap_under_create_rule(list) }.downcast_into::<CFDictionary>()?;
    // SAFETY: `list` is a live CFDictionary; the get rule retains it for the
    // typed wrapper. A plist dictionary has CFString keys and CF values, which
    // the type parameters only describe.
    let list: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_get_rule(list.as_concrete_TypeRef()) };
    list.find(CFString::new(key))?
        .downcast::<CFString>()
        .map(|s| s.to_string())
}

/// Whether `name` ends in one of `extensions`, ignoring case.
fn has_extension(name: &str, extensions: &[&str]) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

fn bundle_from_executable_path(path: &str) -> Option<PathBuf> {
    let (bundle, _) = path.rsplit_once("/Contents/MacOS/")?;
    has_extension(bundle, &["app", "appex", "xpc"]).then(|| PathBuf::from(bundle))
}

/// Where the app or view service with this pid is installed. `ExtensionKit`
/// (`.appex`) and XPC (`.xpc`) processes are not registered as running GUI
/// apps in `NSRunningApplication`, so fall back to `proc_pidpath`.
pub(crate) fn bundle_of(pid: i32) -> Option<PathBuf> {
    if let Some(url) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.bundleURL())
        .and_then(|url| url.path())
    {
        return Some(PathBuf::from(url.to_string()));
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = process::pid_path_into(pid, &mut path)?;
    bundle_from_executable_path(&String::from_utf8_lossy(&path[..n]))
}

/// Whether the app draws its controls with AppKit, so its pop-up buttons
/// are `NSPopUpButtons`: no Qt, Java, Flutter or Chromium runtime in its
/// bundle. None when its bundle can't be found. An app without any of
/// those markers counts as AppKit: every other Mac toolkit we know of
/// ships one of them.
pub(crate) fn is_cocoa(pid: i32) -> Option<bool> {
    let bundle = bundle_of(pid)?;
    Some(!foreign_toolkit(&bundle))
}

/// Whether a bundle carries a toolkit of its own, whose pop-ups may take
/// keys differently from AppKit's.
fn foreign_toolkit(bundle: &Path) -> bool {
    let contents = bundle.join("Contents");
    let names = |dir: &str| -> Vec<String> {
        std::fs::read_dir(contents.join(dir))
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let frameworks = names("Frameworks");
    let plugins = names("PlugIns");
    let has = |list: &[String], f: &dyn Fn(&str) -> bool| list.iter().any(|n| f(n));
    // Qt
    has(&frameworks, &|n| n.starts_with("Qt") && n.ends_with(".framework"))
        || contents.join("PlugIns/platforms/libqcocoa.dylib").exists()
        // Java: a bundled runtime or the launcher's library
        || has(&plugins, &|n| has_extension(n, &["jre", "jdk"]))
        || contents.join("runtime").exists()
        || contents.join("Home/lib/libjli.dylib").exists()
        || has(&frameworks, &|n| n == "JavaVM.framework" || n.ends_with("libjli.dylib"))
        // Flutter
        || has(&frameworks, &|n| n == "FlutterMacOS.framework")
        // Chromium and Electron, whose own controls aren't AppKit's
        || super::devtools::is_chromium(bundle)
}

/// Whether the app is built on Electron, which ships its framework inside.
pub(crate) fn is_electron(pid: i32) -> bool {
    bundle_of(pid).is_some_and(|b| {
        b.join("Contents/Frameworks/Electron Framework.framework")
            .exists()
    })
}

/// Whether the app is built on VS Code, as Cursor and Windsurf are: its
/// workbench ships inside. VS Code runs a menu item Electron reports as a
/// shortcut as its key binding in whatever has focus (#39).
pub(crate) fn is_vs_code_based(pid: i32) -> bool {
    bundle_of(pid).is_some_and(|b| b.join("Contents/Resources/app/out/vs/workbench").exists())
}

/// An app's name as the user sees it.
pub(crate) fn name(pid: i32) -> Option<String> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.localizedName())
        .map(|name| name.to_string())
}

/// The pids of the running apps with `bundle_id`.
pub(crate) fn pids_of_bundle_id(bundle_id: &str) -> Vec<i32> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
        .iter()
        .map(|app| app.processIdentifier())
        .collect()
}

/// A running app's bundle id, which Window Access goes by.
pub(crate) fn bundle_id(pid: i32) -> Option<String> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.bundleIdentifier())
        .map(|id| id.to_string())
}

/// A running app's executable file name, as `app_mode_loader` for a
/// browser's web app shim.
pub(crate) fn executable_name(pid: i32) -> Option<String> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.executableURL())
        .and_then(|url| url.lastPathComponent())
        .map(|name| name.to_string())
}

/// An app the user named, by name or bundle id, as Window Access keeps it:
/// a running app first, then one installed. None when no app has it.
pub(crate) fn identify(app: &str) -> Option<agent_screen_model::access::AppId> {
    use agent_screen_model::access::AppId;
    let wanted = app.trim();
    let running = NSWorkspace::sharedWorkspace().runningApplications();
    for candidate in &running {
        let Some(id) = candidate.bundleIdentifier().map(|i| i.to_string()) else {
            continue;
        };
        let name = candidate.localizedName().map(|n| n.to_string());
        if id.eq_ignore_ascii_case(wanted)
            || name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(wanted))
        {
            return Some(AppId {
                name: name.unwrap_or_else(|| id.clone()),
                bundle_id: id,
            });
        }
    }
    let bundle = resolve(wanted)?;
    let plist = std::fs::read(bundle.join("Contents/Info.plist")).ok()?;
    let bundle_id = info_value(&plist, "CFBundleIdentifier")?;
    let name = info_value(&plist, "CFBundleDisplayName")
        .or_else(|| info_value(&plist, "CFBundleName"))
        .or_else(|| bundle.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| bundle_id.clone());
    Some(AppId { bundle_id, name })
}

/// Bring an app to the front through `NSRunningApplication`; false when
/// macOS refuses.
pub(crate) fn activate(pid: i32) -> bool {
    activate_if(pid, || true)
}

/// Like `activate`, resolving `NSRunningApplication` and calling
/// `catch::note_ours` BEFORE checking `allowed()` so neither lookup nor mutex
/// contention delays activation past a hold budget.
pub(crate) fn activate_if(pid: i32, allowed: impl FnOnce() -> bool) -> bool {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return false;
    };
    super::catch::note_ours(pid);
    if !allowed() {
        return false;
    }
    app.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions::empty())
}

/// The frontmost app's pid.
pub(crate) fn frontmost_pid() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier())
}

/// Whether the user opens files and apps through this process: a click in
/// it can open a window in any app.
pub(crate) fn opens_things(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|id| {
            matches!(
                id.to_string().as_str(),
                "com.apple.finder"
                    | "com.apple.dock"
                    | "com.apple.Spotlight"
                    | "com.raycast.macos"
                    | "com.runningwithcrayons.Alfred"
            )
        })
}

/// Whether `pid` is a launcher, which opens apps from keys typed in a panel
/// that doesn't bring it to the front.
pub(crate) fn is_launcher(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.bundleIdentifier())
        .is_some_and(|id| {
            matches!(
                id.to_string().as_str(),
                "com.apple.Spotlight" | "com.raycast.macos" | "com.runningwithcrayons.Alfred"
            )
        })
}

/// The bundle of a running app, by bundle id.
pub(crate) fn running_bundle(bundle_id: &str) -> Option<PathBuf> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
        .iter()
        .find_map(|app| Some(PathBuf::from(app.bundleURL()?.path()?.to_string())))
}

/// Whether an app opens web pages, by the URL schemes its Info.plist
/// declares.
pub(crate) fn handles_web(bundle: &Path) -> bool {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());
    // A panic elsewhere cannot leave the list half-written, so a poisoned
    // lock is still safe to use.
    let seen = || {
        SEEN.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some((_, web)) = seen().iter().find(|(p, _)| p == bundle) {
        return *web;
    }
    let web = read_handles_web(bundle);
    seen().push((bundle.to_path_buf(), web));
    web
}

fn read_handles_web(bundle: &Path) -> bool {
    let Ok(plist) = std::fs::read(bundle.join("Contents/Info.plist")) else {
        return false;
    };
    plist_handles_web(&plist)
}

fn plist_handles_web(plist: &[u8]) -> bool {
    use core_foundation::array::CFArray;
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::data::CFData;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::propertylist::{CFPropertyList, create_with_data};
    use core_foundation::string::CFString;
    let Ok((list, _)) = create_with_data(CFData::from_buffer(plist), 0) else {
        return false;
    };
    // SAFETY: `create_with_data` returns an owned (+1) property list, so the
    // create rule takes over that retain count.
    let Some(dict) =
        (unsafe { CFPropertyList::wrap_under_create_rule(list) }).downcast_into::<CFDictionary>()
    else {
        return false;
    };
    // SAFETY: `dict` is a live CFDictionary; the get rule retains it for the
    // typed wrapper. A plist dictionary has CFString keys and CF values.
    let dict: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_get_rule(dict.as_concrete_TypeRef()) };
    let Some(types) = dict
        .find(CFString::new("CFBundleURLTypes"))
        .and_then(|v| v.downcast::<CFArray>())
    else {
        return false;
    };
    // SAFETY: `types` is a live CFArray; the get rule retains it for the
    // typed wrapper. A plist array holds CF values.
    let types: CFArray<CFType> =
        unsafe { CFArray::wrap_under_get_rule(types.as_concrete_TypeRef()) };
    let schemes_key = CFString::new("CFBundleURLSchemes");
    for entry in types.iter() {
        let Some(entry) = entry.downcast::<CFDictionary>() else {
            continue;
        };
        // SAFETY: `entry` is a live CFDictionary; the get rule retains it for
        // the typed wrapper. A plist dictionary has CFString keys and CF values.
        let entry: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(entry.as_concrete_TypeRef()) };
        let Some(schemes) = entry
            .find(&schemes_key)
            .and_then(|v| v.downcast::<CFArray>())
        else {
            continue;
        };
        // SAFETY: `schemes` is a live CFArray; the get rule retains it for the
        // typed wrapper. A plist array holds CF values.
        let schemes: CFArray<CFType> =
            unsafe { CFArray::wrap_under_get_rule(schemes.as_concrete_TypeRef()) };
        for scheme in schemes.iter() {
            if let Some(s) = scheme.downcast::<CFString>()
                && matches!(s.to_string().as_str(), "http" | "https")
            {
                return true;
            }
        }
    }
    false
}

/// The names a running app goes by, for its Window menu's item: its
/// localized name and its bundle's name.
pub(crate) fn names(pid: i32) -> Vec<String> {
    let mut names: Vec<String> = name(pid).into_iter().collect();
    if let Some(stem) = bundle_of(pid)
        .as_deref()
        .and_then(Path::file_stem)
        .map(|s| s.to_string_lossy().into_owned())
        && !names.contains(&stem)
    {
        names.push(stem);
    }
    names
}

/// Show a hidden app's windows, where they are now.
pub(crate) fn is_hidden(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .is_some_and(|app| app.isHidden())
}

/// Whether an app is the active one, whose menus the menu bar shows.
pub(crate) fn is_active(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .is_some_and(|app| app.isActive())
}

/// Hide an app, as Command-H would, without touching the front app.
pub(crate) fn hide(pid: i32) {
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        app.hide();
    }
}

/// Ask an app to quit, as its Quit command would, without activating it.
pub(crate) fn terminate(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .is_some_and(|app| app.terminate())
}

/// Let an app Agent Screen started finish its launch before it shows a
/// window. AppKit runs a launched app's open-application handling, which
/// restores its windows, only once the app's main thread wakes for an
/// event; nothing wakes an app started with `posix_spawn` until then, and
/// that took up to 1.85 s. When the handling runs after a window of
/// Chromium's shows, Chromium brings its windows forward and takes the
/// user's front app (#241). An accessibility request wakes the main
/// thread, and the handling began within 2 ms of it; once it has begun,
/// a window that shows doesn't come forward. No signal says it ran:
/// `isFinishedLaunching` turns true before it. So the window waits 300 ms.
pub(crate) fn finish_launch(pid: i32) {
    let _ = super::ax::string_attribute(&super::ax::application(pid), "AXRole");
    std::thread::sleep(std::time::Duration::from_millis(300));
}

/// Show a hidden app without activating it. An app that made itself an
/// accessory after it started hidden, as Electron development builds that
/// open windows in the background do, ignores `unhide`; it takes the
/// accessibility attribute.
pub(crate) fn unhide(pid: i32) {
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        app.unhide();
    }
    super::ax::show_app(pid);
}

/// Like `unhide`, checking `still_valid()` immediately before `app.unhide()`
/// and through `ax::show_app_if` so waiting for App Turn past cancellation
/// never writes `AXHidden`.
pub(crate) fn unhide_if(pid: i32, still_valid: impl Fn() -> bool) -> bool {
    if !still_valid() {
        return false;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        if !still_valid() {
            return false;
        }
        app.unhide();
    }
    super::ax::show_app_if(pid, still_valid).is_some()
}

/// An app by bundle id or name, as an .app path.
pub(crate) fn resolve(app: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    agent_screen_model::launch::find_app(app, &home, &Mac)
}

/// The app lookups `launch_app` makes, answered by this Mac.
struct Mac;

impl agent_screen_model::launch::AppLookup for Mac {
    fn by_bundle_id(&self, id: &str) -> Option<PathBuf> {
        let url = NSWorkspace::sharedWorkspace()
            .URLForApplicationWithBundleIdentifier(&NSString::from_str(id))?;
        Some(PathBuf::from(url.path()?.to_string()))
    }

    /// A bundle by path, as a build under /tmp that LaunchServices skips.
    /// The folder's own entry gives the name's case; a link such as
    /// /Applications/Safari.app stays a link.
    fn bundle_at(&self, path: &Path) -> Option<PathBuf> {
        if !path.join("Contents/Info.plist").exists() {
            return None;
        }
        let (folder, name) = (path.parent()?, path.file_name()?.to_str()?);
        let on_disk = std::fs::read_dir(folder)
            .ok()
            .and_then(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name())
                    .find(|entry| entry.to_str().is_some_and(|e| e.eq_ignore_ascii_case(name)))
            })
            .map(|entry| folder.join(entry));
        Some(on_disk.unwrap_or_else(|| path.to_path_buf()))
    }

    fn by_name(&self, name: &str) -> Option<PathBuf> {
        // Deprecated, but the only LaunchServices lookup by an app's name.
        #[expect(
            deprecated,
            reason = "LaunchServices has no non-deprecated lookup by app display name"
        )]
        let path =
            NSWorkspace::sharedWorkspace().fullPathForApplication(&NSString::from_str(name))?;
        Some(PathBuf::from(path.to_string()))
    }
}

/// The bundle id in an app bundle's Info.plist.
pub(crate) fn bundle_id_at(bundle: &Path) -> Option<String> {
    let plist = std::fs::read(bundle.join("Contents/Info.plist")).ok()?;
    info_value(&plist, "CFBundleIdentifier")
}

/// The version of the app at `bundle`, as its build number.
pub(crate) fn bundle_version_at(bundle: &Path) -> Option<String> {
    let plist = std::fs::read(bundle.join("Contents/Info.plist")).ok()?;
    info_value(&plist, "CFBundleVersion")
}

/// Move `path` to the user's Trash, where they can get it back.
pub(crate) fn trash(path: &Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|e| e.localizedDescription().to_string())
}

/// The agents' profile folder for the browser at `bundle` (ADR 0022), in
/// this instance of Agent Screen's own place.
pub(crate) fn agent_browser_profile(bundle: &Path) -> Option<PathBuf> {
    Some(agent_screen_model::agent_browser::profile_dir(
        &support_folder()?,
        agent_screen_mcp::endpoint::instance().as_deref(),
        &bundle_id_at(bundle)?,
    ))
}

/// The Dock's pid.
pub(crate) fn dock_pid() -> Option<i32> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        "com.apple.dock",
    ))
    .firstObject()
    .map(|app| app.processIdentifier())
}

/// The running apps named `name`, as the Dock and the app switcher name
/// them.
pub(crate) fn pids_named(name: &str) -> Vec<i32> {
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|app| app.localizedName().is_some_and(|n| n.to_string() == name))
        .map(|app| app.processIdentifier())
        .collect()
}
