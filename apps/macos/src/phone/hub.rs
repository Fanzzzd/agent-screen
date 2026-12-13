//! Route-dispatched facade over every [`PhoneDriver`] adapter (ADR 0037).
//!
//! Callers in `control/` and `ui/` go through this module (re-exported at the
//! root of `crate::phone`) instead of branching on `PhonePlatform` or naming
//! backend submodules directly.

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::setup::{SetupAction, SetupPlan};
use super::{
    ActionOutput, ActionRequest, DirectInput, PhoneAction, PhoneShot, android, ios_cd,
    ios_mirroring, ios_sim, ios_usb, remote, synthetic, viewer_input, wda, window,
};
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use agent_screen_model::phone_caps::{PhoneCaps, PointerMode};
use agent_screen_model::phone_tree::PhoneTree;
use serde_json::{Map, Value, json};
use std::time::Duration;

static ANDROID: android::AndroidDriver = android::AndroidDriver;
static IOS_WDA: wda::IosWdaDriver = wda::IosWdaDriver;
static IOS_COREDEVICE: ios_cd::IosCoreDeviceDriver = ios_cd::IosCoreDeviceDriver;
static IOS_MIRRORING: ios_mirroring::IosMirroringDriver = ios_mirroring::IosMirroringDriver;
static IOS_SIM: ios_sim::IosSimDriver = ios_sim::IosSimDriver;
static SYNTHETIC: synthetic::SyntheticDriver = synthetic::SyntheticDriver;

/// The single exhaustive `PhoneRoute` -> `PhoneDriver` dispatch table.
fn driver(route: PhoneRoute) -> &'static dyn PhoneDriver {
    match route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => &ANDROID,
        PhoneRoute::IosCoreDevice | PhoneRoute::IosUsbPending => &IOS_COREDEVICE,
        PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint => &IOS_WDA,
        PhoneRoute::IphoneMirroring => &IOS_MIRRORING,
        PhoneRoute::IosSimulator => &IOS_SIM,
        PhoneRoute::Synthetic => &SYNTHETIC,
    }
}

/// Discover all connected phones across every local, remote, and synthetic
/// driver concurrently. Blocking: call off the main thread.
pub(crate) fn discover_all() -> Vec<PhoneInfo> {
    let h_android = std::thread::spawn(|| ANDROID.discover());
    // USB iPhones on every iOS USB route, from one usbmuxd pass.
    let h_usb = std::thread::spawn(ios_usb::discover);
    let h_cd = std::thread::spawn(|| IOS_COREDEVICE.discover());
    let h_mirror = std::thread::spawn(|| IOS_MIRRORING.discover());
    let h_sim = std::thread::spawn(|| IOS_SIM.discover());
    let h_remote_ios = std::thread::spawn(remote::discover_remote_ios);

    let mut all = Vec::new();
    for (label, handle) in [
        ("android", h_android),
        ("ios_usb", h_usb),
        ("ios_cd", h_cd),
        ("ios_mirroring", h_mirror),
        ("ios_sim", h_sim),
    ] {
        match handle.join() {
            Ok(list) => all.extend(list),
            Err(_) => log::warn!("phone: {label} discovery thread panicked"),
        }
    }
    match h_remote_ios.join() {
        Ok(list) => {
            for info in list {
                if let Some(existing) = all.iter_mut().find(|p| p.id == info.id) {
                    *existing = info;
                } else {
                    all.push(info);
                }
            }
        }
        Err(_) => log::warn!("phone: remote_ios discovery thread panicked"),
    }
    all.extend(SYNTHETIC.discover());

    // Only probe the local Xcode/WDA environment when a local WDA-routed USB
    // iPhone actually needs setup — never for CoreDevice or remote endpoints.
    if all
        .iter()
        .any(|p| p.route == PhoneRoute::IosWda && !p.available)
    {
        let _ = wda::probe_environment(false);
    }

    all
}

/// Capabilities of `info`'s current connection (no I/O, main-thread safe).
pub(crate) fn caps(info: &PhoneInfo) -> PhoneCaps {
    driver(info.route).caps(info)
}

/// What `info`'s stream leaves out on a locked phone (the passcode keypad),
/// from a screenshot, for the Viewer to paint over the picture.
pub(crate) fn secure_overlay(
    info: &PhoneInfo,
) -> Option<std::sync::Arc<ios_cd::secure::SecureOverlay>> {
    ios_cd::secure_overlay(info)
}

/// Whether `info` refuses its screen's stream because its microphone or
/// camera is in use, as during a call.
pub(crate) fn media_busy(info: &PhoneInfo) -> bool {
    ios_cd::media_busy(info)
}

/// Why `info` is no longer ready by its route's own state, as after a
/// capture on a USB iPhone whose tunnel died (#452); `None` while ready or
/// for a route that keeps no such state. No I/O: reads what the last
/// operation left.
pub(crate) fn not_ready_note(info: &PhoneInfo) -> Option<String> {
    match info.route {
        PhoneRoute::IosCoreDevice => ios_cd::not_ready_note(&info.serial),
        PhoneRoute::IosUsbPending
        | PhoneRoute::Adb
        | PhoneRoute::AdbEndpoint
        | PhoneRoute::IosWda
        | PhoneRoute::IosWdaEndpoint
        | PhoneRoute::IphoneMirroring
        | PhoneRoute::IosSimulator
        | PhoneRoute::Synthetic => None,
    }
}

/// Whether the Viewer streams pointer events live to `info` instead of
/// classifying press..release gestures locally.
pub(crate) fn takes_direct(info: &PhoneInfo) -> bool {
    caps(info).pointer == PointerMode::Live
}

/// Data-driven setup screen plan for `info`, or `None` when live (no I/O).
pub(crate) fn setup(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    driver(info.route).setup(info, retrying)
}

/// Execute a setup button action for `info`; returns immediately while work
/// runs in the background and calls `changed` on progress.
pub(crate) fn run_setup(
    info: &PhoneInfo,
    action: SetupAction,
    changed: Changed,
) -> Result<(), PhoneError> {
    driver(info.route).run_setup(info, action, changed)
}

/// Peek or the Viewer started showing `info`: start background pairing for
/// `IosUsbPending` or CoreDevice preparation for `IosCoreDevice`. Idempotent;
/// a no-op for every other route or when work is already running.
pub(crate) fn on_surface_opened(info: &PhoneInfo, changed: Changed) {
    match info.route {
        PhoneRoute::IosUsbPending | PhoneRoute::IosCoreDevice => {
            ios_cd::on_surface_opened(info, changed);
        }
        PhoneRoute::Adb
        | PhoneRoute::AdbEndpoint
        | PhoneRoute::IosWda
        | PhoneRoute::IosWdaEndpoint
        | PhoneRoute::IphoneMirroring
        | PhoneRoute::IosSimulator
        | PhoneRoute::Synthetic => {}
    }
}

/// Capture a PNG screenshot from `info`. Blocking: call off the main thread.
pub(crate) fn capture(info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
    driver(info.route).capture(info)
}

/// Read the UI accessibility hierarchy of `info`. Blocking: call off the main thread.
pub(crate) fn ui_tree(info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
    driver(info.route).ui_tree(info)
}

/// Perform an action on `info` and capture the single post-action screenshot
/// when `req.screenshot` is true. `req` is parsed here, once, into the
/// [`PhoneAction`] every driver encodes. Blocking: call off the main thread.
pub(crate) fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, PhoneError> {
    let action = PhoneAction::parse(req).map_err(PhoneError::failed)?;
    let drv = driver(info.route);
    let mut out = drv.perform(info, &action)?;
    if req.screenshot && out.shot.is_none() {
        if action != PhoneAction::ListApps && info.route != PhoneRoute::Synthetic {
            std::thread::sleep(Duration::from_millis(120));
        }
        match drv.capture(info) {
            Ok(shot) => out.shot = Some(shot),
            Err(err) if matches!(info.route, PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint) => {
                log::warn!(
                    "phone {}: post-action screenshot failed: {}",
                    info.id,
                    err.message
                );
            }
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

/// Forward a real-time pointer/wheel event to `info`'s driver.
pub(crate) fn live_input(info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError> {
    driver(info.route).live_input(info, input)
}

/// Whether macOS iPhone Mirroring is installed on this Mac (for Add Device).
pub(crate) fn mirroring_installed() -> bool {
    ios_mirroring::is_installed()
}

/// Open macOS iPhone Mirroring from UI controls (Add Device / setup).
pub(crate) fn open_iphone_mirroring() -> Result<(), String> {
    ios_mirroring::open_app()
}

/// Restart the local ADB server from UI setup controls.
pub(crate) fn restart_adb() -> Result<(), String> {
    android::restart_server()
}

/// How a window-backed phone's macOS window is looked up (iPhone Mirroring,
/// iOS Simulator), so the Viewer's scroll worker resolves it once per
/// trackpad gesture; `None` for every other route.
pub(crate) fn phone_window_lookup(route: PhoneRoute) -> Option<window::FindWindow> {
    match route {
        PhoneRoute::IphoneMirroring => Some(ios_mirroring::phone_window),
        PhoneRoute::IosSimulator => Some(ios_sim::phone_window),
        _ => None,
    }
}

/// Lift the Viewer press a window-backed phone `phone_id` still holds, if
/// any. Runs on the phone's Viewer input queue.
pub(crate) fn lift_held_press(phone_id: &str) {
    window::release_held_press(phone_id);
}

/// Stop active leases, held presses, and cached connections when `phone_id` is
/// no longer used by any agent or shown by any UI surface.
pub(crate) fn released(phone_id: &str) {
    viewer_input::release_for_phone(phone_id);
    let pid = phone_id.to_string();
    ANDROID.release(&pid);
    IOS_WDA.release(&pid);
    IOS_COREDEVICE.release(&pid);
    IOS_MIRRORING.release(&pid);
    IOS_SIM.release(&pid);
    SYNTHETIC.release(&pid);
}

/// Tear down managed helpers, cached sessions, and Viewer worker threads when
/// `phone_id` disconnects or is removed by the user.
pub(crate) fn disconnected(phone_id: &str) {
    viewer_input::stop_for_phone(phone_id);
    let pid = phone_id.to_string();
    ANDROID.disconnect(&pid);
    IOS_WDA.disconnect(&pid);
    IOS_COREDEVICE.disconnect(&pid);
    IOS_MIRRORING.disconnect(&pid);
    IOS_SIM.disconnect(&pid);
    SYNTHETIC.disconnect(&pid);
}

/// Stop all managed helpers, cached connections, and Viewer workers on quit.
pub(crate) fn shutdown() {
    viewer_input::shutdown_all();
    ios_cd::shutdown_all();
    wda::shutdown_all();
    wda::shutdown_tunnels();
}

/// At launch, off the main thread: stop any orphaned tunnels an earlier run of
/// this instance left behind when it ended without [`shutdown`].
pub(crate) fn reap_leftovers() {
    if let Err(err) = std::thread::Builder::new()
        .name("phone-reap-leftovers".into())
        .spawn(wda::reap_leftover_tunnels)
    {
        log::warn!("phone: failed to spawn leftover-tunnel cleanup thread: {err}");
    }
}

/// Assemble the phone-subsystem portion of `debugPhones`, preserving every
/// existing key (`phoneStreams`, `phoneDirect`, `adbSource`, `wda`, `mesh`)
/// and adding `coredevice`.
pub(crate) fn debug_state(phones: &[PhoneInfo], streams: &Value) -> Value {
    let phone_direct: Map<String, Value> = phones
        .iter()
        .map(|info| (info.id.clone(), json!(takes_direct(info))))
        .collect();
    let android_dbg = ANDROID.debug();
    json!({
        "phoneStreams": streams,
        "phoneDirect": phone_direct,
        "adbSource": android_dbg.get("adbSource").cloned().unwrap_or(Value::Null),
        "wda": IOS_WDA.debug(),
        "mesh": remote::debug_state(),
        "coredevice": IOS_COREDEVICE.debug(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::phone::PhonePlatform;
    use std::path::PathBuf;

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn ui_and_control_do_not_leak_phone_platform_or_backend_submodules() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");

        let mut ui_files = Vec::new();
        for dir in ["ui/viewer", "ui/device_card", "ui/shell"] {
            collect_rs_files(&root.join(dir), &mut ui_files);
        }
        for path in ui_files {
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            assert!(
                !src.contains("PhonePlatform::"),
                "{} must not branch on PhonePlatform:: (use phone::caps / phone::setup / PhoneRoute)",
                path.display()
            );
        }

        let mut stream_files = Vec::new();
        collect_rs_files(&root.join("phone/stream"), &mut stream_files);
        assert!(
            !stream_files.is_empty(),
            "expected Rust source files under src/phone/stream"
        );
        for path in stream_files {
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            assert!(
                !src.contains("PhonePlatform::"),
                "{} must not branch on PhonePlatform:: (dispatch strictly by PhoneRoute)",
                path.display()
            );
        }

        let forbidden_backends = [
            "phone::wda",
            "phone::android",
            "phone::ios_usb",
            "phone::ios_mirroring",
            "phone::ios_sim",
            "phone::scrcpy",
        ];
        for subdir in ["ui", "control"] {
            let mut files = Vec::new();
            collect_rs_files(&root.join(subdir), &mut files);
            assert!(
                !files.is_empty(),
                "expected Rust source files under src/{subdir}"
            );
            for path in files {
                let src = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
                for needle in forbidden_backends {
                    assert!(
                        !src.contains(needle),
                        "{} must not name backend submodule `{needle}` (go through phone::hub / phone::endpoints)",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn debug_state_preserves_existing_keys_and_adds_coredevice() {
        let phone = PhoneInfo {
            id: "ios-mirror:test".into(),
            platform: PhonePlatform::IphoneMirroring,
            route: PhoneRoute::IphoneMirroring,
            name: "iPhone Mirroring".into(),
            serial: "com.apple.ScreenContinuity".into(),
            os_version: None,
            screen_size: (428, 930),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let state = debug_state(
            &[phone],
            &json!({ "ios-mirror:test": { "tier": "sc-window" } }),
        );
        let obj = state.as_object().expect("debug_state must be an object");
        for key in [
            "phoneStreams",
            "phoneDirect",
            "adbSource",
            "wda",
            "mesh",
            "coredevice",
        ] {
            assert!(obj.contains_key(key), "missing debugPhones key `{key}`");
        }
        assert_eq!(state["phoneDirect"]["ios-mirror:test"], json!(true));
    }

    #[test]
    fn coredevice_driver_returns_unsupported_tree_and_setup_plan() {
        let info = PhoneInfo {
            id: "ios-usb:cd-test".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosCoreDevice,
            name: "iPhone".into(),
            serial: "cd-test".into(),
            os_version: Some("iOS 27.2".into()),
            screen_size: (1296, 2816),
            available: false,
            status_note: None,
            is_physical: true,
        };
        assert_eq!(
            ui_tree(&info).unwrap_err().kind,
            super::super::driver::PhoneErrorKind::Unsupported
        );
        let plan = setup(&info, false).expect("unavailable CoreDevice returns a setup plan");
        assert_eq!(plan.code, "ios-ddi");
    }
}
