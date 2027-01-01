//! Running apps and screens, through AppKit.

use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_foundation::NSString;
use std::path::{Path, PathBuf};

mod launch;
mod process;
#[cfg(test)]
mod tests;
mod wallpaper;

pub(crate) use launch::{open_new_instance, send_reopen_event};
pub(crate) use process::{
    ProcessWatch, all_process_ids, arguments, executable, is_bundle_pid_running, is_pid_running,
    launched_within, parent_pid, peer_pid_version, pid_version, process_identity, process_path,
    process_start, processes_of, running_pid, running_pids, short_name,
};
use wallpaper::support_folder;
pub(crate) use wallpaper::{
    BUILT_IN_PICTURES, choose_wallpaper, custom_wallpaper, forget_screen_names, label_display,
    made_name, screen_name, set_custom_wallpaper, wallpaper_choice,
};
pub(crate) use wallpaper::{
    Screens, Step, finish_label, forget_labels, forget_screen_name, relabel_display,
    remember_screen_name, set_new_display, start_label, unused_pictures,
};

pub(crate) fn is_running(bundle_id: &str) -> bool {
    !NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
        .is_empty()
}

/// The bundle's main executable, as its Info.plist names it.
pub(crate) fn main_executable(bundle: &Path) -> Option<PathBuf> {
    let plist = fs_err::read(bundle.join("Contents/Info.plist")).ok()?;
    let name = info_value(&plist, "CFBundleExecutable")?;
    let path = bundle.join("Contents/MacOS").join(name);
    Some(fs_err::canonicalize(&path).unwrap_or(path))
}

/// A string value from an Info.plist, XML or binary.
fn info_value(plist: &[u8], key: &str) -> Option<String> {
    plist::from_bytes::<plist::Value>(plist)
        .ok()?
        .into_dictionary()?
        .get(key)?
        .as_string()
        .map(String::from)
}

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
        fs_err::read_dir(contents.join(dir))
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
    let plist = fs_err::read(bundle.join("Contents/Info.plist")).ok()?;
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

/// Ask app `pid` to come to the front, through Accessibility, so that it
/// activates itself. Some apps, Electron ones and Dia, may take the write
/// and stay behind. Setting WindowServer's front process instead
/// (`input::give_front`) can leave the windows of the app that had the
/// front above every other app's on their display, whatever is raised
/// there. `None` when nothing was sent. Blocking: the app's turn, then up
/// to the AX timeout.
pub(crate) fn ask_front_if(pid: i32, allowed: impl FnOnce() -> bool) -> Option<bool> {
    super::catch::note_ours(pid);
    super::ax::set_attribute_if(
        &super::ax::application(pid),
        "AXFrontmost",
        objc2_core_foundation::CFBoolean::new(true),
        allowed,
    )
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
    use parking_lot::Mutex;
    static SEEN: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());
    if let Some((_, web)) = SEEN.lock().iter().find(|(p, _)| p == bundle) {
        return *web;
    }
    let web = read_handles_web(bundle);
    SEEN.lock().push((bundle.to_path_buf(), web));
    web
}

fn read_handles_web(bundle: &Path) -> bool {
    let Ok(plist) = fs_err::read(bundle.join("Contents/Info.plist")) else {
        return false;
    };
    plist_handles_web(&plist)
}

fn plist_handles_web(plist: &[u8]) -> bool {
    let Ok(value) = plist::from_bytes::<plist::Value>(plist) else {
        return false;
    };
    value
        .as_dictionary()
        .and_then(|dict| dict.get("CFBundleURLTypes"))
        .and_then(plist::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(plist::Value::as_dictionary)
        .filter_map(|entry| entry.get("CFBundleURLSchemes"))
        .filter_map(plist::Value::as_array)
        .flatten()
        .filter_map(plist::Value::as_string)
        .any(|s| matches!(s, "http" | "https"))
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

/// Whether an app is hidden.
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
    resolve_detailed(app).ok()
}

pub(crate) fn resolve_detailed(
    app: &str,
) -> Result<PathBuf, agent_screen_model::launch::AppLookupError> {
    let home = std::env::var("HOME").unwrap_or_default();
    agent_screen_model::launch::resolve_app(app, &home, &Mac)
}

fn read_installed_bundle(path: PathBuf) -> Option<agent_screen_model::launch::InstalledBundle> {
    let plist_path = path.join("Contents/Info.plist");
    if !plist_path.exists() {
        return None;
    }
    let dict = fs_err::read(&plist_path)
        .ok()
        .and_then(|bytes| plist::from_bytes::<plist::Value>(&bytes).ok())
        .and_then(plist::Value::into_dictionary);
    let field =
        |key: &str| -> Option<String> { dict.as_ref()?.get(key)?.as_string().map(String::from) };
    Some(agent_screen_model::launch::InstalledBundle {
        path,
        bundle_id: field("CFBundleIdentifier"),
        display_name: field("CFBundleDisplayName"),
        bundle_name: field("CFBundleName"),
    })
}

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
        let on_disk = fs_err::read_dir(folder)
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

    fn bundles_in(&self, folder: &Path) -> Vec<agent_screen_model::launch::InstalledBundle> {
        if !folder.is_absolute() {
            return Vec::new();
        }
        let Ok(entries) = fs_err::read_dir(folder) else {
            return Vec::new();
        };
        let mut bundles: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| has_extension(name, &["app"]))
            })
            .filter_map(read_installed_bundle)
            .collect();
        bundles.sort_by(|a, b| a.path.cmp(&b.path));
        bundles
    }
}

/// The bundle id in an app bundle's Info.plist.
pub(crate) fn bundle_id_at(bundle: &Path) -> Option<String> {
    let plist = fs_err::read(bundle.join("Contents/Info.plist")).ok()?;
    info_value(&plist, "CFBundleIdentifier")
}

/// The version of the app at `bundle`, as its build number.
pub(crate) fn bundle_version_at(bundle: &Path) -> Option<String> {
    let plist = fs_err::read(bundle.join("Contents/Info.plist")).ok()?;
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

/// The apps in the Dock that run now, by name, for an agent that asked for
/// one this Mac doesn't have.
pub(crate) fn names_running() -> Vec<String> {
    let mut names: Vec<String> = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .filter_map(|app| app.localizedName().map(|name| name.to_string()))
        .collect();
    names.sort();
    names.dedup();
    names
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

#[cfg(test)]
mod lookup_smoke_tests {
    use super::{agent_browser_profile, bundle_id_at, resolve_detailed};
    use std::path::{Path, PathBuf};

    #[test]
    fn resolves_normalized_text_edit_and_chrome_isolated_profile() {
        assert_eq!(
            resolve_detailed("text edit"),
            Ok(PathBuf::from("/System/Applications/TextEdit.app"))
        );
        let chrome = Path::new("/Applications/Google Chrome.app");
        if chrome.join("Contents/Info.plist").exists() {
            match resolve_detailed("Chrome") {
                Ok(resolved) => {
                    assert_eq!(resolved, chrome);
                    assert_eq!(
                        bundle_id_at(&resolved).as_deref(),
                        Some("com.google.Chrome")
                    );
                    assert!(agent_browser_profile(&resolved).is_some());
                }
                Err(agent_screen_model::launch::AppLookupError::Ambiguous(candidates)) => {
                    assert!(
                        candidates.iter().any(|c| c.path == chrome),
                        "ambiguous Chrome candidates must include {chrome:?}: {candidates:?}"
                    );
                }
                Err(other) => {
                    panic!("Chrome should resolve or report ambiguity when installed: {other:?}")
                }
            }
        }
    }
}
