//! Running apps and screens, through AppKit.

use crate::i18n::t;
use crate::model::DisplayId;
use agent_screen_model::wallpaper::Choice;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSRunningApplication, NSScreen, NSWorkspace};
use objc2_foundation::{NSNumber, NSObjectProtocol, NSString};
use std::path::{Path, PathBuf};

pub fn is_running(bundle_id: &str) -> bool {
    !NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
        .is_empty()
}

/// Every running instance of the app at `bundle`. Reads the process table
/// rather than asking AppKit for every running app and its bundle, which
/// takes tens of milliseconds on a busy Mac; launch_app asks every 20 ms
/// while an app starts, so this is safe to call off the main thread too.
pub fn running_pids(bundle: &Path) -> Vec<i32> {
    processes_of(bundle)
        .into_iter()
        // A command-line run of the same binary isn't the app.
        .filter(|&pid| NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some())
        .collect()
}

/// Every process running the bundle's main executable, also one that
/// hasn't registered as an app yet, as in its first moments.
pub fn processes_of(bundle: &Path) -> Vec<i32> {
    let Some(executable) = cached_main_executable(bundle) else {
        return Vec::new();
    };
    let wanted = executable.as_os_str().as_encoded_bytes();
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    process_ids()
        .into_iter()
        .filter(|&pid| pid_matches_executable(pid, wanted, &mut buffer))
        .collect()
}

/// Whether one known `pid` is still a running app instance of `bundle`,
/// without scanning every process on the Mac.
pub fn is_bundle_pid_running(pid: i32, bundle: &Path) -> bool {
    let Some(executable) = cached_main_executable(bundle) else {
        return false;
    };
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    pid_matches_executable(pid, executable.as_os_str().as_encoded_bytes(), &mut buffer)
        && NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some()
}

fn pid_matches_executable(pid: i32, wanted: &[u8], buffer: &mut [u8]) -> bool {
    matches!(
        check_pid_executable(pid, wanted, buffer),
        PidPathCheck::Match
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PidPathCheck {
    Match,
    Other,
    /// Launch trampoline (such as `/usr/libexec/xpcproxy`) that may `exec()`
    /// into the target binary under the same PID; never cached as unrelated.
    Trampoline,
    Failed,
}

fn is_launch_trampoline(path: &[u8]) -> bool {
    matches!(path.rsplit(|&b| b == b'/').next(), Some(b"xpcproxy"))
}

fn classify_pid_path(path: &[u8], wanted: &[u8]) -> PidPathCheck {
    if path == wanted {
        PidPathCheck::Match
    } else if is_launch_trampoline(path) {
        PidPathCheck::Trampoline
    } else {
        PidPathCheck::Other
    }
}

fn check_pid_executable(pid: i32, wanted: &[u8], buffer: &mut [u8]) -> PidPathCheck {
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        PidPathCheck::Failed
    } else {
        classify_pid_path(&buffer[..length as usize], wanted)
    }
}

/// Incremental 20 ms process poller for `launch_app`. Records only PIDs that
/// were already running another non-trampoline executable during the first
/// (pre-launch) scan, evicting any PID that exits. Every launch trampoline
/// (such as `/usr/libexec/xpcproxy`, even if already present at the first
/// scan), every PID whose `proc_pidpath` failed, and every PID that appears
/// after the first scan is re-checked on every 20 ms tick so cold launches are
/// never delayed.
pub struct ProcessWatch {
    wanted: Option<Vec<u8>>,
    only: Option<i32>,
    seeded: bool,
    preexisting_other: std::collections::HashSet<i32>,
}

impl ProcessWatch {
    pub fn new(bundle: &Path, only: Option<i32>) -> Self {
        let wanted =
            cached_main_executable(bundle).map(|p| p.as_os_str().as_encoded_bytes().to_vec());
        Self::with_wanted(wanted, only)
    }

    fn with_wanted(wanted: Option<Vec<u8>>, only: Option<i32>) -> Self {
        Self {
            wanted,
            only,
            seeded: false,
            preexisting_other: std::collections::HashSet::new(),
        }
    }

    /// Running app PIDs matching the bundle (and `only` if set), matching
    /// `running_pids(bundle)` without re-probing pre-existing unrelated PIDs.
    pub fn poll_running_pids(&mut self) -> Vec<i32> {
        let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        self.poll_with(
            process_ids,
            |pid, wanted| check_pid_executable(pid, wanted, &mut buffer),
            |pid| NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some(),
        )
    }

    fn poll_with(
        &mut self,
        list_pids: impl FnOnce() -> Vec<i32>,
        mut check_path: impl FnMut(i32, &[u8]) -> PidPathCheck,
        mut is_app: impl FnMut(i32) -> bool,
    ) -> Vec<i32> {
        let Some(wanted) = self.wanted.as_deref() else {
            return Vec::new();
        };
        if let Some(only) = self.only {
            return if check_path(only, wanted) == PidPathCheck::Match && is_app(only) {
                vec![only]
            } else {
                Vec::new()
            };
        }
        let all = list_pids();
        if self.seeded {
            let present: std::collections::HashSet<i32> = all.iter().copied().collect();
            self.preexisting_other.retain(|pid| present.contains(pid));
        }
        let first_scan = !self.seeded;
        self.seeded = true;
        let mut found = Vec::new();
        for pid in all {
            if !first_scan && self.preexisting_other.contains(&pid) {
                continue;
            }
            match check_path(pid, wanted) {
                PidPathCheck::Match => {
                    if is_app(pid) {
                        found.push(pid);
                    }
                }
                PidPathCheck::Other => {
                    // Only cache PIDs confirmed unrelated before launch; every
                    // PID that appears later is re-checked on every tick.
                    if first_scan {
                        self.preexisting_other.insert(pid);
                    }
                }
                PidPathCheck::Trampoline | PidPathCheck::Failed => {}
            }
        }
        found
    }
}

fn cached_main_executable(bundle: &Path) -> Option<PathBuf> {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use std::time::SystemTime;
    type Entry = (Option<SystemTime>, Option<PathBuf>);
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Default::default);

    let plist_path = bundle.join("Contents/Info.plist");
    let mtime = std::fs::metadata(&plist_path)
        .ok()
        .and_then(|m| m.modified().ok());
    if let Some((cached_mtime, exe)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(bundle)
        && *cached_mtime == mtime
    {
        return exe.clone();
    }
    // Safari's /Applications entry is a link into a cryptex; the running
    // app reports where it really is.
    let canonical = std::fs::canonicalize(bundle).unwrap_or_else(|_| bundle.to_path_buf());
    let exe = main_executable(&canonical);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() > 256 {
        cache.clear();
    }
    cache.insert(bundle.to_path_buf(), (mtime, exe.clone()));
    exe
}

pub fn running_pid(bundle: &Path) -> Option<i32> {
    running_pids(bundle).into_iter().next()
}

/// The bundle's main executable, as its Info.plist names it.
pub fn main_executable(bundle: &Path) -> Option<PathBuf> {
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
    let list =
        unsafe { CFPropertyList::wrap_under_create_rule(list) }.downcast_into::<CFDictionary>()?;
    let list: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_get_rule(list.as_concrete_TypeRef()) };
    list.find(CFString::new(key))?
        .downcast::<CFString>()
        .map(|s| s.to_string())
}

/// Every process id on the Mac.
fn process_ids() -> Vec<i32> {
    let mut pids = vec![0i32; 4096];
    let bytes = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            (pids.len() * std::mem::size_of::<i32>()) as i32,
        )
    };
    if bytes <= 0 {
        return Vec::new();
    }
    pids.truncate(bytes as usize);
    pids.retain(|&pid| pid > 0);
    pids
}

/// The executable a process runs.
pub fn process_path(pid: i32) -> Option<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        return None;
    }
    buffer.truncate(length as usize);
    Some(PathBuf::from(String::from_utf8(buffer).ok()?))
}

/// The pid of a process's parent.
pub fn parent_pid(pid: i32) -> Option<i32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (read == size).then_some(info.pbi_ppid as i32)
}

/// An audit token's eight words; word 7 is the pid version, which macOS
/// changes whenever it gives the pid to a new process.
type AuditToken = [u32; 8];

unsafe extern "C" {
    fn task_name_for_pid(
        target: libc::mach_port_t,
        pid: libc::c_int,
        name: *mut libc::mach_port_t,
    ) -> libc::kern_return_t;
    fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;
}

/// `task_info` flavor for a task's audit token.
const TASK_AUDIT_TOKEN: libc::task_flavor_t = 15;

/// The pid version of the process that has `pid` now, one of this user's.
// libc marks its mach calls deprecated in favour of the mach2 crate.
#[allow(deprecated)]
pub fn pid_version(pid: i32) -> Option<u32> {
    let mut name: libc::mach_port_t = 0;
    // SAFETY: task_name_for_pid writes one port name; it is released below.
    let found = unsafe { task_name_for_pid(libc::mach_task_self(), pid, &mut name) };
    if found != libc::KERN_SUCCESS {
        return None;
    }
    let mut token: AuditToken = [0; 8];
    let mut count = 8 as libc::mach_msg_type_number_t;
    // SAFETY: task_info writes at most `count` words into `token`.
    let read = unsafe {
        libc::task_info(
            name,
            TASK_AUDIT_TOKEN,
            token.as_mut_ptr().cast(),
            &mut count,
        )
    };
    unsafe {
        mach_port_deallocate(libc::mach_task_self(), name);
    }
    (read == libc::KERN_SUCCESS && token[5] as i32 == pid).then_some(token[7])
}

/// The pid version of the process that opened Unix socket `fd`'s other
/// end, from its audit token when it connected.
pub fn peer_pid_version(fd: std::os::fd::RawFd) -> Option<u32> {
    let mut token: AuditToken = [0; 8];
    let mut size = std::mem::size_of::<AuditToken>() as libc::socklen_t;
    // SAFETY: getsockopt writes at most `size` bytes into `token`.
    let read = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (read == 0 && size as usize == std::mem::size_of::<AuditToken>()).then_some(token[7])
}

/// A process's arguments, its own path first.
pub fn arguments(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let probe = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if probe != 0 || size < 4 {
        return None;
    }
    let mut buffer = vec![0u8; size];
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    // argc, the executable's path, padding, then argc strings.
    let argc = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?) as usize;
    let rest = &buffer[4..];
    let path_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[path_end..];
    let start = rest.iter().position(|&b| b != 0)?;
    Some(
        rest[start..]
            .split(|&b| b == 0)
            .take(argc)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

fn bundle_from_executable_path(path: &str) -> Option<PathBuf> {
    let (bundle, _) = path.rsplit_once("/Contents/MacOS/")?;
    (bundle.ends_with(".app") || bundle.ends_with(".appex") || bundle.ends_with(".xpc"))
        .then(|| PathBuf::from(bundle))
}

/// Where the app or view service with this pid is installed. ExtensionKit
/// (`.appex`) and XPC (`.xpc`) processes are not registered as running GUI
/// apps in `NSRunningApplication`, so fall back to `proc_pidpath`.
pub fn bundle_of(pid: i32) -> Option<PathBuf> {
    if let Some(url) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.bundleURL())
        .and_then(|url| url.path())
    {
        return Some(PathBuf::from(url.to_string()));
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    (n > 0)
        .then(|| String::from_utf8_lossy(&path[..n as usize]).into_owned())
        .and_then(|p| bundle_from_executable_path(&p))
}

/// Whether the app draws its controls with AppKit, so its pop-up buttons
/// are NSPopUpButtons: no Qt, Java, Flutter or Chromium runtime in its
/// bundle. None when its bundle can't be found. An app without any of
/// those markers counts as AppKit: every other Mac toolkit we know of
/// ships one of them.
pub fn is_cocoa(pid: i32) -> Option<bool> {
    let bundle = bundle_of(pid)?;
    Some(!foreign_toolkit(&bundle))
}

/// Whether a bundle carries a toolkit of its own, whose pop-ups may take
/// keys differently from AppKit's.
fn foreign_toolkit(bundle: &std::path::Path) -> bool {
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
        || has(&plugins, &|n| n.ends_with(".jre") || n.ends_with(".jdk"))
        || contents.join("runtime").exists()
        || contents.join("Home/lib/libjli.dylib").exists()
        || has(&frameworks, &|n| n == "JavaVM.framework" || n.ends_with("libjli.dylib"))
        // Flutter
        || has(&frameworks, &|n| n == "FlutterMacOS.framework")
        // Chromium and Electron, whose own controls aren't AppKit's
        || super::devtools::is_chromium(bundle)
}

/// Whether the app is built on Electron, which ships its framework inside.
pub fn is_electron(pid: i32) -> bool {
    bundle_of(pid).is_some_and(|b| {
        b.join("Contents/Frameworks/Electron Framework.framework")
            .exists()
    })
}

/// Whether the app is built on VS Code, as Cursor and Windsurf are: its
/// workbench ships inside. VS Code runs a menu item Electron reports as a
/// shortcut as its key binding in whatever has focus (#39).
pub fn is_vs_code_based(pid: i32) -> bool {
    bundle_of(pid).is_some_and(|b| b.join("Contents/Resources/app/out/vs/workbench").exists())
}

/// Whether the app started less than `span` ago.
pub fn launched_within(pid: i32, span: std::time::Duration) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.launchDate())
        .is_some_and(|date| -date.timeIntervalSinceNow() < span.as_secs_f64())
}

/// An app's name as the user sees it.
pub fn name(pid: i32) -> Option<String> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.localizedName())
        .map(|name| name.to_string())
}

/// The pids of the running apps with `bundle_id`.
pub fn pids_of_bundle_id(bundle_id: &str) -> Vec<i32> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
        .iter()
        .map(|app| app.processIdentifier())
        .collect()
}

/// A running app's bundle id, which Window Access goes by.
pub fn bundle_id(pid: i32) -> Option<String> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.bundleIdentifier())
        .map(|id| id.to_string())
}

/// An app the user named, by name or bundle id, as Window Access keeps it:
/// a running app first, then one installed. None when no app has it.
pub fn identify(app: &str) -> Option<agent_screen_model::access::AppId> {
    use agent_screen_model::access::AppId;
    let wanted = app.trim();
    let running = NSWorkspace::sharedWorkspace().runningApplications();
    for candidate in running.iter() {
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

/// Bring an app to the front through NSRunningApplication; false when
/// macOS refuses.
pub fn activate(pid: i32) -> bool {
    activate_if(pid, || true)
}

/// Like `activate`, resolving `NSRunningApplication` and calling
/// `catch::note_ours` BEFORE checking `allowed()` so neither lookup nor mutex
/// contention delays activation past a hold budget.
pub fn activate_if(pid: i32, allowed: impl FnOnce() -> bool) -> bool {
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
pub fn frontmost_pid() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier())
}

/// Whether the user opens files and apps through this process: a click in
/// it can open a window in any app.
pub fn opens_things(pid: i32) -> bool {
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
pub fn is_launcher(pid: i32) -> bool {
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
pub fn running_bundle(bundle_id: &str) -> Option<PathBuf> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
        .iter()
        .find_map(|app| Some(PathBuf::from(app.bundleURL()?.path()?.to_string())))
}

/// Whether an app opens web pages, by the URL schemes its Info.plist
/// declares.
pub fn handles_web(bundle: &Path) -> bool {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());
    if let Some((_, web)) = SEEN.lock().unwrap().iter().find(|(p, _)| p == bundle) {
        return *web;
    }
    let web = read_handles_web(bundle);
    SEEN.lock().unwrap().push((bundle.to_path_buf(), web));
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
    let Some(dict) =
        (unsafe { CFPropertyList::wrap_under_create_rule(list) }).downcast_into::<CFDictionary>()
    else {
        return false;
    };
    let dict: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_get_rule(dict.as_concrete_TypeRef()) };
    let Some(types) = dict
        .find(CFString::new("CFBundleURLTypes"))
        .and_then(|v| v.downcast::<CFArray>())
    else {
        return false;
    };
    let types: CFArray<CFType> =
        unsafe { CFArray::wrap_under_get_rule(types.as_concrete_TypeRef()) };
    let schemes_key = CFString::new("CFBundleURLSchemes");
    for entry in types.iter() {
        let Some(entry) = entry.downcast::<CFDictionary>() else {
            continue;
        };
        let entry: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(entry.as_concrete_TypeRef()) };
        let Some(schemes) = entry
            .find(&schemes_key)
            .and_then(|v| v.downcast::<CFArray>())
        else {
            continue;
        };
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

unsafe extern "C" {
    /// AECreateAppleEvent and AESendMessage, through the shim.
    fn SSSendReopenEvent(pid: i32) -> i32;
}

/// Send `pid` the Reopen Application Apple Event, as a click on its Dock
/// icon does, without activating it (#413). Ok once macOS sent it; the
/// OSStatus when it refused, as -1743 where Automation consent applies.
pub fn send_reopen_event(pid: i32) -> Result<(), i32> {
    super::catch::note_ours(pid);
    match unsafe { SSSendReopenEvent(pid) } {
        0 => Ok(()),
        err => Err(err),
    }
}

/// The names a running app goes by, for its Window menu's item: its
/// localized name and its bundle's name.
pub fn names(pid: i32) -> Vec<String> {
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
pub fn is_hidden(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .is_some_and(|app| app.isHidden())
}

/// Whether an app is the active one, whose menus the menu bar shows.
pub fn is_active(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .is_some_and(|app| app.isActive())
}

/// Hide an app, as Command-H would, without touching the front app.
pub fn hide(pid: i32) {
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        app.hide();
    }
}

/// Ask an app to quit, as its Quit command would, without activating it.
pub fn terminate(pid: i32) -> bool {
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
pub fn finish_launch(pid: i32) {
    let _ = super::ax::string_attribute(&super::ax::application(pid), "AXRole");
    std::thread::sleep(std::time::Duration::from_millis(300));
}

/// Show a hidden app without activating it. An app that made itself an
/// accessory after it started hidden, as Electron development builds that
/// open windows in the background do, ignores `unhide`; it takes the
/// accessibility attribute.
pub fn unhide(pid: i32) {
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        app.unhide();
    }
    super::ax::show_app(pid);
}

/// Like `unhide`, checking `still_valid()` immediately before `app.unhide()`
/// and through `ax::show_app_if` so waiting for App Turn past cancellation
/// never writes `AXHidden`.
pub fn unhide_if(pid: i32, still_valid: impl Fn() -> bool) -> bool {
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
pub fn resolve(app: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    agent_screen_model::launch::find_app(app, &home, &Mac)
}

/// The app lookups launch_app makes, answered by this Mac.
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
        #[allow(deprecated)]
        let path =
            NSWorkspace::sharedWorkspace().fullPathForApplication(&NSString::from_str(name))?;
        Some(PathBuf::from(path.to_string()))
    }
}

/// Where Agent Screen keeps the picture the user chose for Agent Displays.
fn support_folder() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join("Library/Application Support/Agent Screen"))
}

/// The bundle id in an app bundle's Info.plist.
pub fn bundle_id_at(bundle: &Path) -> Option<String> {
    let plist = std::fs::read(bundle.join("Contents/Info.plist")).ok()?;
    info_value(&plist, "CFBundleIdentifier")
}

/// The version of the app at `bundle`, as its build number.
pub fn bundle_version_at(bundle: &Path) -> Option<String> {
    let plist = std::fs::read(bundle.join("Contents/Info.plist")).ok()?;
    info_value(&plist, "CFBundleVersion")
}

/// Move `path` to the user's Trash, where they can get it back.
pub fn trash(path: &Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|e| e.localizedDescription().to_string())
}

/// The agents' profile folder for the browser at `bundle` (ADR 0022), in
/// this instance of Agent Screen's own place.
pub fn agent_browser_profile(bundle: &Path) -> Option<std::path::PathBuf> {
    Some(agent_screen_model::agent_browser::profile_dir(
        &support_folder()?,
        agent_screen_mcp::endpoint::instance().as_deref(),
        &bundle_id_at(bundle)?,
    ))
}

/// The picture the user chose for Agent Displays, if any: a copy, so moving
/// or deleting the original changes nothing.
pub fn custom_wallpaper() -> Option<std::path::PathBuf> {
    std::fs::read_dir(support_folder()?)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("wallpaper-"))
        })
}

/// Keep a copy of `picture` as the user's picture for Agent Displays and
/// choose it. Each copy gets a new name: macOS skips setting a picture
/// whose URL it already shows.
pub fn set_custom_wallpaper(picture: &Path) -> Result<(), String> {
    let folder = support_folder().ok_or("no home folder")?;
    if let Some(old) = custom_wallpaper() {
        std::fs::remove_file(&old).map_err(|e| format!("{}: {e}", old.display()))?;
    }
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let extension = picture
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let copy = folder.join(format!("wallpaper-{stamp}.{extension}"));
    std::fs::copy(picture, &copy).map_err(|e| format!("{}: {e}", picture.display()))?;
    choose_wallpaper(Choice::Custom)
}

/// The built-in pictures, `wallpaper::BUILT_IN`'s ids with each picture and
/// its Settings thumbnail. Inside the binary, so they work wherever the app
/// runs from, as `own_picture` does.
pub const BUILT_IN_PICTURES: [(&str, &[u8], &[u8]); 5] = [
    (
        "indigo",
        include_bytes!("../../assets/wallpapers/indigo.png"),
        include_bytes!("../../assets/wallpapers/thumbs/indigo.png"),
    ),
    (
        "paper",
        include_bytes!("../../assets/wallpapers/paper.png"),
        include_bytes!("../../assets/wallpapers/thumbs/paper.png"),
    ),
    (
        "mist",
        include_bytes!("../../assets/wallpapers/mist.png"),
        include_bytes!("../../assets/wallpapers/thumbs/mist.png"),
    ),
    (
        "amber",
        include_bytes!("../../assets/wallpapers/amber.png"),
        include_bytes!("../../assets/wallpapers/thumbs/amber.png"),
    ),
    (
        "sky",
        include_bytes!("../../assets/wallpapers/sky.png"),
        include_bytes!("../../assets/wallpapers/thumbs/sky.png"),
    ),
];

/// The picture Agent Displays wear (`wallpaper::Choice::load`), kept in
/// the instance's store: the e2e instance has its own, so a test never
/// changes the user's.
pub fn wallpaper_choice() -> Choice {
    use agent_screen_store::records::DesktopPicture;
    let stored = crate::state::store().get::<DesktopPicture>().map(|p| p.0);
    Choice::load(stored.as_deref(), custom_wallpaper().is_some())
}

/// Keep `choice` for Agent Displays. Showing it is `label_display`'s job.
pub fn choose_wallpaper(choice: Choice) -> Result<(), String> {
    use agent_screen_store::records::DesktopPicture;
    if crate::state::store().put(&DesktopPicture(choice.as_str().into())) {
        Ok(())
    } else {
        Err("couldn't save the choice".into())
    }
}

/// The copy of built-in picture `id` that `setDesktopImageURL` takes, in
/// this instance's folder, named by its content (`wallpaper::file_name`).
/// Written the first time, when older copies of it go. Each instance has
/// its own folder, so a build with other artwork, or a test, never removes
/// the copy another instance's displays show.
fn built_in_picture(id: &str) -> Option<std::path::PathBuf> {
    use agent_screen_model::wallpaper;
    static NAMES: std::sync::OnceLock<Vec<(&'static str, String)>> = std::sync::OnceLock::new();
    let names = NAMES.get_or_init(|| {
        BUILT_IN_PICTURES
            .iter()
            .map(|(id, bytes, _)| (*id, wallpaper::file_name(id, bytes)))
            .collect()
    });
    let (_, name) = names.iter().find(|(i, _)| *i == id)?;
    let folder = support_folder()?.join(match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("Wallpapers {instance}"),
        None => "Wallpapers".into(),
    });
    let path = folder.join(name);
    if path.exists() {
        return Some(path);
    }
    let (_, bytes, _) = BUILT_IN_PICTURES.iter().find(|(i, _, _)| *i == id)?;
    std::fs::create_dir_all(&folder).ok()?;
    for old in std::fs::read_dir(&folder).ok()?.flatten() {
        let stale = old
            .file_name()
            .to_str()
            .is_some_and(|n| wallpaper::is_copy_of(n, id));
        if stale {
            let _ = std::fs::remove_file(old.path());
        }
    }
    if let Err(error) = std::fs::write(&path, bytes) {
        log::warn!("wallpaper: {}: {error}", path.display());
        return None;
    }
    Some(path)
}

/// The file the chosen picture is in, for a screen. Agent Screen's own
/// when the choice's picture can't be had.
fn chosen_picture(screen: &NSScreen) -> Option<std::path::PathBuf> {
    match wallpaper_choice() {
        Choice::Default => None,
        Choice::BuiltIn(id) => built_in_picture(id),
        Choice::Custom => custom_wallpaper(),
    }
    .or_else(|| own_picture(screen))
}

/// Agent Screen's own picture for `screen`: drawn at the screen's size
/// with its name (`display_picture`), kept in the support folder, where it
/// stays put however the app was opened, from a disk image or a moved
/// bundle. Drawn once per name, size and language.
fn own_picture(screen: &NSScreen) -> Option<std::path::PathBuf> {
    use agent_screen_model::display_picture;
    let name = screen.localizedName().to_string();
    let frame = screen.frame();
    let scale = screen.backingScaleFactor().max(1.0);
    let (width, height) = (
        (frame.size.width * scale).round() as u32,
        (frame.size.height * scale).round() as u32,
    );
    if width == 0 || height == 0 {
        return None;
    }
    let lang = match crate::i18n::lang() {
        crate::i18n::Lang::En => "en",
        crate::i18n::Lang::ZhHans => "zh",
    };
    let folder = support_folder()?.join("Display Pictures");
    let path = folder.join(display_picture::file_name(&name, width, height, lang));
    if path.exists() {
        return Some(path);
    }
    std::fs::create_dir_all(&folder).ok()?;
    let drawing = std::time::Instant::now();
    let drawn = draw_picture(&name, width, height, &path);
    log::info!(
        "drew the desktop picture for {name} at {width}x{height} in {} ms: {drawn}",
        drawing.elapsed().as_millis()
    );
    drawn.then_some(path)
}

/// Draw Agent Screen's picture, `name` over a line on what the display is,
/// `width` × `height` pixels, as a PNG at `path`.
fn draw_picture(name: &str, width: u32, height: u32, path: &Path) -> bool {
    use agent_screen_model::display_picture::{self, BACKGROUND};
    use objc2::AnyThread;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSColorSpace,
        NSDeviceRGBColorSpace, NSFont, NSFontAttributeName, NSForegroundColorAttributeName,
        NSGraphicsContext, NSStringDrawing,
    };
    use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize};

    let Some(rep) = (unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }) else {
        return false;
    };
    let Some(rep) = rep.bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())
    else {
        return false;
    };
    let Some(context) = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep) else {
        return false;
    };
    let (w, h) = (f64::from(width), f64::from(height));
    let layout = display_picture::layout(w, h);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    let channel = |c: u8| f64::from(c) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(
        channel(BACKGROUND.0),
        channel(BACKGROUND.1),
        channel(BACKGROUND.2),
        1.0,
    )
    .setFill();
    NSBezierPath::fillRect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h)));
    // One centered line of `text` at `size`, shrunk to fit the width.
    let line = |text: &str, size: f64, bold: bool, alpha: f64, center: f64| {
        let text = NSString::from_str(text);
        let attributes = |size: f64| {
            let font = if bold {
                NSFont::boldSystemFontOfSize(size)
            } else {
                NSFont::systemFontOfSize(size)
            };
            let color = NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha);
            let (font, color): (&AnyObject, &AnyObject) = (&font, &color);
            let keys: [&NSAttributedStringKey; 2] =
                unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
            NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(&keys, &[font, color])
        };
        let measured = unsafe { text.sizeWithAttributes(Some(&attributes(size))) };
        let size = display_picture::fit(size, measured.width, layout.max_width);
        let attributes = attributes(size);
        let fitted = unsafe { text.sizeWithAttributes(Some(&attributes)) };
        unsafe {
            text.drawAtPoint_withAttributes(
                NSPoint::new(
                    ((w - fitted.width) / 2.0).round(),
                    (center - fitted.height / 2.0).round(),
                ),
                Some(&attributes),
            )
        };
    };
    line(name, layout.title_size, true, 1.0, layout.title_center);
    line(
        t(
            "An AI agent's display, removed when it's done",
            "AI 智能体的显示器，用完即移除",
        ),
        layout.tagline_size,
        false,
        0.78,
        layout.tagline_center,
    );
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let Some(png) = (unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }) else {
        return false;
    };
    png.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true)
}

/// Give an Agent Display its desktop picture: the user's choice, or
/// Agent Screen's own, which names it, so System Settings, which shows
/// each display with its desktop, tells it apart from the user's monitors.
/// False when its screen isn't listed yet or the picture couldn't be set.
/// Main thread only (`NSWorkspace.setDesktopImageURL` requires the main
/// thread).
pub fn label_display(display: DisplayId, mtm: MainThreadMarker) -> bool {
    let Some(screen) = NSScreen::screens(mtm).iter().find(|screen| {
        screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"))
            .and_then(|n| n.downcast::<NSNumber>().ok())
            .is_some_and(|n| n.unsignedIntValue() == display)
    }) else {
        return false;
    };
    let Some(picture) = chosen_picture(&screen) else {
        return false;
    };
    let url =
        objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&picture.to_string_lossy()));
    // macOS remembers a display's picture by its serial, and serials come
    // back: setting it again costs up to seconds for nothing.
    let workspace = NSWorkspace::sharedWorkspace();
    if workspace
        .desktopImageURLForScreen(&screen)
        .is_some_and(|now| now.isEqual(Some(&url)))
    {
        log::debug!("display {display}: desktop picture already set");
        return true;
    }
    let options = objc2_foundation::NSDictionary::new();
    match unsafe { workspace.setDesktopImageURL_forScreen_options_error(&url, &screen, &options) } {
        Ok(()) => true,
        Err(error) => {
            log::warn!(
                "display {display}: macOS refused the desktop picture {}: {}",
                picture.display(),
                error.localizedDescription()
            );
            false
        }
    }
}

thread_local! {
    static SCREEN_NAMES: std::cell::RefCell<(u64, std::collections::HashMap<DisplayId, String>)> =
        std::cell::RefCell::new((0, std::collections::HashMap::new()));
}

pub fn forget_screen_names() {
    SCREEN_NAMES.with(|c| c.borrow_mut().1.clear());
}

/// The localized name of the screen showing `display`. Main thread only.
/// Cached per `cg::display_change_stamp()` and cleared on screen parameter
/// changes to avoid repeated `SLSCopyDisplayInfoDictionary` IPCs.
pub fn screen_name(display: DisplayId, mtm: MainThreadMarker) -> Option<String> {
    let stamp = super::cg::display_change_stamp();
    if let Some(name) = SCREEN_NAMES.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.0 != stamp {
            cache.0 = stamp;
            cache.1.clear();
            return None;
        }
        cache.1.get(&display).cloned()
    }) {
        return Some(name);
    }
    let found = NSScreen::screens(mtm).iter().find_map(|screen| {
        let number = screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"))?;
        let number = number.downcast::<NSNumber>().ok()?;
        (number.unsignedIntValue() == display).then(|| screen.localizedName().to_string())
    });
    if let Some(ref name) = found {
        SCREEN_NAMES.with(|c| {
            let mut cache = c.borrow_mut();
            if cache.0 != stamp {
                cache.0 = stamp;
                cache.1.clear();
            }
            cache.1.insert(display, name.clone());
        });
    }
    found
}

/// Start a new process of the app at `bundle` through LaunchServices, as
/// a Dock click would, on its default profile, opening `url` when given,
/// with `arguments`. LaunchServices starts it, so it is its own
/// responsible process and inherits none of Agent Screen's privacy grants.
/// Waits up to 10 s for LaunchServices to say it opened; an address
/// NSURL can't read opens nothing. Blocks: call it off the main thread.
pub fn open_new_instance(
    bundle: &Path,
    url: Option<&str>,
    arguments: &[String],
) -> Result<(), String> {
    let app =
        objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&bundle.to_string_lossy()));
    let configuration = objc2_app_kit::NSWorkspaceOpenConfiguration::configuration();
    configuration.setCreatesNewApplicationInstance(true);
    configuration.setAddsToRecentItems(false);
    let workspace = NSWorkspace::sharedWorkspace();
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let done = block2::RcBlock::new(
        move |_: *mut NSRunningApplication, error: *mut objc2_foundation::NSError| {
            let _ = tx.send(match unsafe { error.as_ref() } {
                Some(e) => Err(e.localizedDescription().to_string()),
                None => Ok(()),
            });
        },
    );
    if !arguments.is_empty() {
        // A test's headless stand-in: it takes the URL as an argument, as
        // it may not answer the open event, and never takes the front.
        let arguments: Vec<_> = arguments
            .iter()
            .map(String::as_str)
            .chain(url)
            .map(NSString::from_str)
            .collect();
        configuration.setArguments(&objc2_foundation::NSArray::from_retained_slice(&arguments));
        configuration.setActivates(false);
        workspace.openApplicationAtURL_configuration_completionHandler(
            &app,
            &configuration,
            Some(&done),
        );
    } else if let Some(url) = url {
        let Some(url) = objc2_foundation::NSURL::URLWithString(&NSString::from_str(url)) else {
            return Err(format!("not an address NSURL reads: {url}"));
        };
        let urls = objc2_foundation::NSArray::from_retained_slice(&[url]);
        workspace.openURLs_withApplicationAtURL_configuration_completionHandler(
            &urls,
            &app,
            &configuration,
            Some(&done),
        );
    } else {
        workspace.openApplicationAtURL_configuration_completionHandler(
            &app,
            &configuration,
            Some(&done),
        );
    }
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| Err("LaunchServices didn't answer in 10 s".into()))
}

/// The Dock's pid.
pub fn dock_pid() -> Option<i32> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        "com.apple.dock",
    ))
    .firstObject()
    .map(|app| app.processIdentifier())
}

/// The running apps named `name`, as the Dock and the app switcher name
/// them.
pub fn pids_named(name: &str) -> Vec<i32> {
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|app| app.localizedName().is_some_and(|n| n.to_string() == name))
        .map(|app| app.processIdentifier())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings shows `wallpaper::BUILT_IN`; each needs its picture here.
    #[test]
    fn every_built_in_wallpaper_has_its_picture() {
        let ids: Vec<&str> = BUILT_IN_PICTURES.iter().map(|(id, _, _)| *id).collect();
        let listed: Vec<&str> = agent_screen_model::wallpaper::BUILT_IN
            .iter()
            .map(|b| b.id)
            .collect();
        assert_eq!(ids, listed);
        for (id, picture, thumb) in BUILT_IN_PICTURES {
            assert!(picture.starts_with(b"\x89PNG"), "{id}");
            assert!(thumb.starts_with(b"\x89PNG"), "{id}");
        }
    }

    /// Finder lives in /System/Library/CoreServices (#168).
    #[test]
    fn finder_resolves_by_name_and_bundle_id() {
        let finder = Some(PathBuf::from("/System/Library/CoreServices/Finder.app"));
        assert_eq!(resolve("Finder"), finder);
        assert_eq!(resolve("finder"), finder);
        assert_eq!(resolve("com.apple.finder"), finder);
        assert_eq!(
            resolve("Calculator"),
            Some(PathBuf::from("/System/Applications/Calculator.app"))
        );
        assert_eq!(resolve("No Such App Anywhere"), None);
    }

    #[test]
    fn bundle_path_extracts_app_appex_and_xpc_bundles() {
        assert_eq!(
            bundle_from_executable_path(
                "/System/Library/ExtensionKit/Extensions/TimeMachineSettings.appex/Contents/MacOS/TimeMachineSettings"
            ),
            Some(PathBuf::from(
                "/System/Library/ExtensionKit/Extensions/TimeMachineSettings.appex"
            ))
        );
        assert_eq!(bundle_from_executable_path("/usr/bin/true"), None);
    }

    #[test]
    fn handles_web_parses_info_plist_in_process() {
        let safari = Path::new("/Applications/Safari.app");
        if safari.join("Contents/Info.plist").exists() {
            assert!(read_handles_web(safari));
        }
        assert!(!read_handles_web(Path::new(
            "/System/Applications/Calculator.app"
        )));
    }

    #[test]
    fn process_watch_and_single_pid_check_match_running_pids() {
        let finder = Path::new("/System/Library/CoreServices/Finder.app");
        let expected = running_pids(finder);
        let mut watch = ProcessWatch::new(finder, None);
        // First tick (full scan) and subsequent incremental ticks must agree.
        assert_eq!(watch.poll_running_pids(), expected);
        assert_eq!(watch.poll_running_pids(), expected);
        if let Some(&pid) = expected.first() {
            assert!(is_bundle_pid_running(pid, finder));
            assert!(!is_bundle_pid_running(
                pid,
                Path::new("/System/Applications/Calculator.app")
            ));
            let mut only_watch = ProcessWatch::new(finder, Some(pid));
            assert_eq!(only_watch.poll_running_pids(), vec![pid]);
        }
    }

    #[test]
    fn process_watch_catches_xpcproxy_exec_failed_pidpath_and_pid_reuse_immediately() {
        use std::collections::HashMap;

        let target = b"/Applications/Demo.app/Contents/MacOS/Demo";
        let mut watch = ProcessWatch::with_wanted(Some(target.to_vec()), None);
        let mut probed = Vec::new();

        let run = |watch: &mut ProcessWatch,
                   pids: Vec<i32>,
                   paths: &HashMap<i32, Option<&[u8]>>,
                   apps: &[i32],
                   probed: &mut Vec<i32>| {
            probed.clear();
            watch.poll_with(
                || pids,
                |pid, wanted| {
                    probed.push(pid);
                    match paths.get(&pid).copied().flatten() {
                        None => PidPathCheck::Failed,
                        Some(p) => classify_pid_path(p, wanted),
                    }
                },
                |pid| apps.contains(&pid),
            )
        };

        // Tick 1 (pre-launch): 10 and 20 are unrelated, 15 is an already-running
        // xpcproxy trampoline, and 30 fails proc_pidpath.
        let mut paths: HashMap<i32, Option<&[u8]>> = HashMap::from([
            (10, Some(b"/usr/sbin/syslogd".as_slice())),
            (15, Some(b"/usr/libexec/xpcproxy".as_slice())),
            (20, Some(b"/usr/bin/other".as_slice())),
            (30, None),
        ]);
        assert_eq!(
            run(&mut watch, vec![10, 15, 20, 30], &paths, &[], &mut probed),
            Vec::<i32>::new()
        );
        assert_eq!(probed, vec![10, 15, 20, 30]);

        // Tick 2: new PID 99 spawns as xpcproxy (not yet exec'd into Demo),
        // preexisting PID 15 is still xpcproxy, preexisting PID 20 exits,
        // and PID 30 still fails proc_pidpath.
        paths.insert(99, Some(b"/usr/libexec/xpcproxy".as_slice()));
        assert_eq!(
            run(&mut watch, vec![10, 15, 30, 99], &paths, &[], &mut probed),
            Vec::<i32>::new()
        );
        // Preexisting PID 10 is skipped; 15 (pre-existing xpcproxy), 30 (failed),
        // and 99 (new) are all probed.
        assert_eq!(probed, vec![15, 30, 99]);

        // Tick 3: both 15 (pre-existing xpcproxy) and 99 (post-launch xpcproxy)
        // exec into Demo under the same PIDs; PID 20 is reused by another Demo
        // instance; PID 30 stops failing and matches.
        paths.insert(15, Some(target.as_slice()));
        paths.insert(99, Some(target.as_slice()));
        paths.insert(20, Some(target.as_slice()));
        paths.insert(30, Some(target.as_slice()));
        assert_eq!(
            run(
                &mut watch,
                vec![10, 15, 20, 30, 99],
                &paths,
                &[15, 20, 30, 99],
                &mut probed
            ),
            vec![15, 20, 30, 99]
        );
        // Preexisting PID 10 was still skipped; 15 (pre-existing xpcproxy -> exec),
        // 20 (reused), 30 (previously failed), and 99 (new xpcproxy -> exec)
        // were all caught on the very next tick.
        assert_eq!(probed, vec![15, 20, 30, 99]);
    }
}
