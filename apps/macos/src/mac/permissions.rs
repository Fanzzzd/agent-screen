//! Screen Recording and Accessibility: whether Agent Screen has them and
//! the System Settings panes where the user turns them on.
//!
//! On macOS 26 a fresh install has no Screen Recording row in System Settings
//! until the app is dragged in or requested. Rather than invoking macOS's
//! separate permission consent prompts (`CGRequestScreenCaptureAccess` or
//! `AXIsProcessTrustedWithOptions` with prompt), Agent Screen opens the
//! System Settings pane directly with the floating drag helper (`assist`),
//! which adds and enables the app in one drag without leaving macOS's alert
//! and System Settings open together.

use super::cg;
use crate::i18n::t;
pub(crate) use agent_screen_model::tcc_reset::{Script, Tools, reset_commands};
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
use parking_lot::Mutex;
use std::ffi::{CString, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Permission {
    ScreenRecording,
    Accessibility,
}

impl Permission {
    /// Accessibility first (takes effect immediately with no modal sheet),
    /// Screen Recording second (so macOS's "Quit & Reopen" sheet lands only
    /// once both permissions are in place and never blocks Accessibility).
    pub(crate) const ALL: [Self; 2] = [Self::Accessibility, Self::ScreenRecording];

    /// The name System Settings uses.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ScreenRecording => t("Screen & System Audio Recording", "录屏与系统录音"),
            Self::Accessibility => t("Accessibility", "辅助功能"),
        }
    }

    /// The name agents read in errors.
    pub(crate) fn english(self) -> &'static str {
        match self {
            Self::ScreenRecording => "Screen Recording",
            Self::Accessibility => "Accessibility",
        }
    }

    fn service(self) -> &'static str {
        match self {
            Self::ScreenRecording => "kTCCServiceScreenCapture",
            Self::Accessibility => "kTCCServiceAccessibility",
        }
    }

    fn anchor(self) -> &'static str {
        match self {
            Self::ScreenRecording => "Privacy_ScreenCapture",
            Self::Accessibility => "Privacy_Accessibility",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub screen: bool,
    pub accessibility: bool,
    pub reopen: bool,
}

impl Status {
    pub(crate) fn has(self, p: Permission) -> bool {
        match p {
            Permission::ScreenRecording => self.screen,
            Permission::Accessibility => self.accessibility,
        }
    }

    pub(crate) fn missing(self) -> Vec<Permission> {
        Permission::ALL
            .into_iter()
            .filter(|p| !self.has(*p))
            .collect()
    }

    pub(crate) fn complete(self) -> bool {
        self.screen && self.accessibility
    }

    pub(crate) fn ready(self) -> bool {
        self.complete() && !self.reopen
    }

    pub(crate) fn can_stream(self) -> bool {
        self.screen && !self.reopen
    }
}

enum CaptureCheck {
    Unknown,
    RetryAt(Instant),
    Ready,
}

impl CaptureCheck {
    fn ready(&mut self, now: Instant, probe: impl FnOnce() -> bool) -> bool {
        match self {
            Self::Ready => return true,
            Self::RetryAt(at) if now < *at => return false,
            _ => {}
        }
        *self = if probe() {
            Self::Ready
        } else {
            Self::RetryAt(now + Duration::from_secs(2))
        };
        matches!(self, Self::Ready)
    }
}

static LAST: Mutex<Option<Status>> = Mutex::new(None);

fn grants() -> Status {
    let pretend = PRETEND_OFF.load(Ordering::Relaxed);
    Status {
        screen: pretend & 1 == 0 && screen_recording(),
        accessibility: pretend & 2 == 0 && super::ax::is_trusted(),
        reopen: false,
    }
}

/// Refresh both grants off the UI thread. After a mid-session grant,
/// macOS may take time to allow capture or require a new process.
pub(crate) fn status() -> Status {
    static CAPTURE: Mutex<CaptureCheck> = Mutex::new(CaptureCheck::Unknown);
    let mut status = grants();
    if !screen_recording_at_launch() {
        let mut check = CAPTURE.lock();
        if status.screen {
            status.reopen = !check.ready(Instant::now(), super::screenshot::can_capture);
        } else {
            *check = CaptureCheck::Unknown;
        }
    }
    *LAST.lock() = Some(status);
    status
}

/// `debugShow pretend-screen-off` and `pretend-ax-off`: the UI acts as if
/// that permission were off (1 Screen Recording, 2 Accessibility), so
/// scripts can see its states without the user turning one off.
pub(crate) static PRETEND_OFF: AtomicU8 = AtomicU8::new(0);

/// The last check's answer, for drawing: checking costs a window list.
pub(crate) fn last() -> Status {
    *LAST.lock().get_or_insert_with(grants)
}

/// Whether Screen Recording is on now.
///
/// `CGPreflightScreenCaptureAccess` answers for the whole life of the
/// process, so a grant made while Agent Screen runs only shows another way:
/// WindowServer hands out other apps' window titles only to processes that
/// may record the screen.
pub(crate) fn screen_recording() -> bool {
    if CGPreflightScreenCaptureAccess() {
        return true;
    }
    let me = i32::try_from(std::process::id()).unwrap_or(i32::MAX);
    cg::on_screen_windows()
        .iter()
        .any(|w| w.target.pid != me && w.layer == 0 && !w.title.is_empty())
}

/// Whether Screen Recording was on when Agent Screen started. Off then,
/// capture may need a fresh process even after the user turns it on.
pub(crate) fn screen_recording_at_launch() -> bool {
    static AT_LAUNCH: OnceLock<bool> = OnceLock::new();
    *AT_LAUNCH.get_or_init(|| CGPreflightScreenCaptureAccess())
}

/// Raw `TCCAccessPreflight` answer for `p`: 0 granted, 1 denied, 2 no entry
/// yet. None when macOS doesn't expose the symbol.
pub(crate) fn tcc_preflight_raw(p: Permission) -> Option<i32> {
    type Preflight = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;
    static PREFLIGHT: OnceLock<Option<Preflight>> = OnceLock::new();
    // SAFETY: the closure only calls `dlopen`, `dlsym` and a transmute of the symbol it found. `dlopen` and `dlsym` get
    // NUL-terminated names that outlive the calls, and their results are null-checked. `TCCAccessPreflight` has the C
    // signature `(CFStringRef service, CFDictionaryRef options) -> int` that `Preflight` declares, so calling the
    // transmuted pointer is sound.
    let preflight = (*PREFLIGHT.get_or_init(|| unsafe {
        let path = CString::new("/System/Library/PrivateFrameworks/TCC.framework/TCC").ok()?;
        let lib = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
        if lib.is_null() {
            return None;
        }
        let name = CString::new("TCCAccessPreflight").ok()?;
        let f = libc::dlsym(lib, name.as_ptr());
        (!f.is_null()).then(|| std::mem::transmute::<*mut c_void, Preflight>(f))
    }))?;
    let service = objc2_core_foundation::CFString::from_str(p.service());
    // SAFETY: `preflight` is `TCCAccessPreflight` (checked above); `service` is a live CFString for the call, and null options are accepted.
    Some(unsafe { preflight((&raw const *service).cast::<c_void>(), std::ptr::null()) })
}

/// Open the System Settings pane for `p`, without showing macOS's separate
/// permission request alert.
pub(crate) fn open_pane(p: Permission) {
    open_settings_url(&format!(
        "x-apple.systempreferences:com.apple.preference.security?{}",
        p.anchor()
    ));
}

/// Open a System Settings deep-link URL via `NSWorkspace` (no subprocess)
/// and bring an already-running, hidden or background System Settings
/// instance forward.
pub(crate) fn open_settings_url(url_str: &str) {
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
    use objc2_foundation::{NSString, NSURL};
    for app in NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        "com.apple.systempreferences",
    )) {
        app.unhide();
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url_str)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Start a fresh copy of the app once this one has quit, then quit.
pub(crate) fn relaunch() {
    if let Some(bundle) = super::relocate::bundle() {
        relaunch_bundle(&bundle);
    }
}

/// Open `bundle` at Settings once this process has exited: the caller
/// quits next.
pub(crate) fn relaunch_bundle(bundle: &std::path::Path) {
    let pid = std::process::id();
    // --setup: the new process shows the setup window again, at the step
    // after the permissions.
    let script =
        format!("while kill -0 {pid} 2>/dev/null; do sleep 0.1; done; open \"$0\" --args --setup");
    if let Err(error) = std::process::Command::new("/bin/sh")
        .args(["-c", &script])
        .arg(bundle)
        .spawn()
    {
        tracing::warn!("permissions: could not schedule the relaunch: {error}");
    }
}

/// The running bundle's identifier, empty when macOS gives none.
pub(crate) fn bundle_id() -> String {
    objc2_foundation::NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|id| id.to_string())
        .unwrap_or_default()
}

/// The programs Reset Permissions runs: macOS's own, or in a debug build
/// on a named instance the stand-ins `AGENTSCREEN_TCCUTIL` (required) and
/// `AGENTSCREEN_OPEN` name (`tcc_reset::tools_for`). A release build always
/// runs macOS's own, even with `AGENTSCREEN_DEBUG=1`.
pub(crate) fn reset_tools() -> Result<Tools, String> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    agent_screen_model::tcc_reset::tools_for(
        var("AGENTSCREEN_INSTANCE").is_some(),
        agent_screen_model::debug_gate::allow_reset_tools(
            cfg!(debug_assertions),
            agent_screen_mcp::endpoint::instance().as_deref(),
        ),
        var("AGENTSCREEN_TCCUTIL").map(Into::into),
        var("AGENTSCREEN_OPEN").map(Into::into),
    )
}

/// The processes of this bundle that run as an app, other than the `mcp`
/// pipes: what LaunchServices lists for `bundle_id`, and processes of the
/// bundle's executable with no arguments or `--setup`.
pub(crate) fn running_pids(bundle_id: &str) -> Vec<u32> {
    use objc2_app_kit::NSRunningApplication;
    let mut pids: Vec<u32> = if bundle_id.is_empty() {
        Vec::new()
    } else {
        NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &objc2_foundation::NSString::from_str(bundle_id),
        )
        .iter()
        .filter_map(|app| u32::try_from(app.processIdentifier()).ok())
        .collect()
    };
    if let Ok(exe) = std::env::current_exe() {
        let exe = exe.to_string_lossy();
        for pattern in [format!("^{exe}$"), format!("^{exe} --setup$")] {
            let out = std::process::Command::new("/usr/bin/pgrep")
                .args(["-f", &pattern])
                .output();
            if let Ok(out) = out {
                pids.extend(
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .filter_map(|l| l.trim().parse::<u32>().ok()),
                );
            }
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// The helper for this process: resets this bundle's Screen Recording,
/// Accessibility and Input Monitoring entries once it has quit, then
/// opens it at Settings.
pub(crate) fn reset_script() -> Result<Script, String> {
    let bundle = super::relocate::bundle().unwrap_or_default();
    let tools = reset_tools()?;
    reset_commands(&bundle_id(), &bundle, std::process::id(), &tools).map_err(|e| e.to_string())
}

/// Start `script` apart from this process, which it outlives.
pub(crate) fn spawn_reset(script: &Script) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    tracing::info!("reset permissions after exit: {:?}", script.steps);
    std::process::Command::new(&script.program)
        .args(&script.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Its own process group: quitting the app doesn't take it along.
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Clear the instance's `PermissionsSeen` history so post-reset setup opens
/// cleanly without flagging freshly reset permissions as stale.
fn clear_permissions_seen() {
    let _ = crate::state::store().put(&agent_screen_store::records::PermissionsSeen::default());
}

/// Start `script` and clear `PermissionsSeen` once it has been spawned.
pub(crate) fn spawn_reset_and_clear(script: &Script) -> Result<(), String> {
    spawn_reset(script)?;
    clear_permissions_seen();
    Ok(())
}

/// Reset Permissions: start the helper; the caller then quits, which
/// ends every Agent Display.
pub(crate) fn reset_and_relaunch() -> Result<(), String> {
    spawn_reset_and_clear(&reset_script()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_grant_recovers_without_probing_on_every_request() {
        let mut check = CaptureCheck::Unknown;
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert!(!check.ready(at(0), || false));
        assert!(!check.ready(at(1), || panic!("too soon")));
        assert!(!check.ready(at(2), || false));
        assert!(check.ready(at(4), || true));
        assert!(check.ready(at(60), || panic!("already ready")));
    }
}
