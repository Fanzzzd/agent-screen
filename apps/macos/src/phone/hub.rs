//! Route-dispatched facade over every [`PhoneDriver`] adapter (ADR 0037).
//!
//! Callers in `control/` and `ui/` go through this module (re-exported at the
//! root of `crate::phone`) instead of branching on `PhonePlatform` or naming
//! backend submodules directly.

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::setup::{SetupAction, SetupPlan, plan_for_coredevice_stub};
use super::{
    ActionKind, ActionOutput, ActionRequest, DirectInput, PhoneShot, android, ios_mirroring,
    ios_sim, ios_usb, remote, synthetic, viewer_input, wda,
};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute};
use agent_screen_model::phone_caps::{PhoneCaps, PointerMode, base_caps};
use agent_screen_model::phone_tree::PhoneTree;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

static ANDROID: android::AndroidDriver = android::AndroidDriver;
static IOS_WDA: ios_usb::IosWdaDriver = ios_usb::IosWdaDriver;
static IOS_COREDEVICE_STUB: IosCoreDeviceStubDriver = IosCoreDeviceStubDriver;
static IOS_MIRRORING: ios_mirroring::IosMirroringDriver = ios_mirroring::IosMirroringDriver;
static IOS_SIM: ios_sim::IosSimDriver = ios_sim::IosSimDriver;
static SYNTHETIC: synthetic::SyntheticDriver = synthetic::SyntheticDriver;

/// Temporary Phase 2 placeholder for `IosCoreDevice` and `IosUsbPending`
/// routes; Phase 3a swaps this arm onto the live CoreDevice driver in `ios_cd/`.
struct IosCoreDeviceStubDriver;

impl PhoneDriver for IosCoreDeviceStubDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        Vec::new()
    }

    fn caps(&self, info: &PhoneInfo) -> PhoneCaps {
        base_caps(info.route)
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_coredevice_stub(info, retrying)
    }

    fn run_setup(
        &self,
        _info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::Retry => {
                changed();
                Ok(())
            }
            SetupAction::OpenMirroring => ios_mirroring::run_open_app_setup(changed),
            _ => Err(PhoneError::needs_setup(
                "iOS CoreDevice USB control is not wired yet (Phase 3a).",
            )),
        }
    }

    fn capture(&self, _info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        Err(PhoneError::needs_setup(
            "iOS CoreDevice USB control is not wired yet (Phase 3a).",
        ))
    }

    fn ui_tree(&self, _info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        Err(PhoneError::unsupported(
            "This iPhone connection has no element tree. Use computer with screenshot and coordinates.",
        ))
    }

    fn perform(&self, _info: &PhoneInfo, _req: &ActionRequest) -> Result<ActionOutput, PhoneError> {
        Err(PhoneError::needs_setup(
            "iOS CoreDevice USB control is not wired yet (Phase 3a).",
        ))
    }

    fn live_input(&self, _info: &PhoneInfo, _input: DirectInput) -> Result<(), PhoneError> {
        Err(PhoneError::needs_setup(
            "iOS CoreDevice USB control is not wired yet (Phase 3a).",
        ))
    }

    fn release(&self, _id: &PhoneId) {}

    fn disconnect(&self, _id: &PhoneId) {}

    fn debug(&self) -> Value {
        json!({})
    }
}

/// The single exhaustive `PhoneRoute` -> `PhoneDriver` dispatch table.
fn driver(route: PhoneRoute) -> &'static dyn PhoneDriver {
    match route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => &ANDROID,
        PhoneRoute::IosCoreDevice | PhoneRoute::IosUsbPending => &IOS_COREDEVICE_STUB,
        PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint => &IOS_WDA,
        PhoneRoute::IphoneMirroring => &IOS_MIRRORING,
        PhoneRoute::IosSimulator => &IOS_SIM,
        PhoneRoute::Synthetic => &SYNTHETIC,
    }
}

/// Discover all connected phones across every local, remote, and synthetic
/// driver concurrently. Blocking: call off the main thread.
pub fn discover_all() -> Vec<PhoneInfo> {
    let h_android = std::thread::spawn(|| ANDROID.discover());
    let h_usb = std::thread::spawn(|| IOS_WDA.discover());
    let h_cd = std::thread::spawn(|| IOS_COREDEVICE_STUB.discover());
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
pub fn caps(info: &PhoneInfo) -> PhoneCaps {
    driver(info.route).caps(info)
}

/// Whether the Viewer streams pointer events live to `info` instead of
/// classifying press..release gestures locally.
pub fn takes_direct(info: &PhoneInfo) -> bool {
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

/// Clear cached probe/backoff state for `info` before a manual Reconnect scan.
pub fn prepare_retry(info: &PhoneInfo) {
    let noop: Changed = Arc::new(|| {});
    if let Err(err) = driver(info.route).run_setup(info, SetupAction::Retry, noop) {
        log::debug!("phone {}: prepare_retry ignored: {err}", info.id);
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
/// when `req.screenshot` is true. Blocking: call off the main thread.
pub(crate) fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, PhoneError> {
    let drv = driver(info.route);
    let mut out = drv.perform(info, req)?;
    if req.screenshot && out.shot.is_none() {
        if !matches!(req.kind, ActionKind::ListApps) && info.route != PhoneRoute::Synthetic {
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
pub fn mirroring_installed() -> bool {
    ios_mirroring::is_installed()
}

/// Open macOS iPhone Mirroring from UI controls (Add Device / setup).
pub fn open_iphone_mirroring() -> Result<(), String> {
    ios_mirroring::open_app()
}

/// Restart the local ADB server from UI setup controls.
pub fn restart_adb() -> Result<(), String> {
    android::restart_server()
}

/// Stop active leases, held presses, and cached connections when `phone_id` is
/// no longer used by any agent or shown by any UI surface.
pub fn released(phone_id: &str) {
    viewer_input::release_for_phone(phone_id);
    let pid = phone_id.to_string();
    ANDROID.release(&pid);
    IOS_WDA.release(&pid);
    IOS_COREDEVICE_STUB.release(&pid);
    IOS_MIRRORING.release(&pid);
    IOS_SIM.release(&pid);
    SYNTHETIC.release(&pid);
}

/// Tear down managed helpers, cached sessions, and Viewer worker threads when
/// `phone_id` disconnects or is removed by the user.
pub fn disconnected(phone_id: &str) {
    viewer_input::stop_for_phone(phone_id);
    let pid = phone_id.to_string();
    ANDROID.disconnect(&pid);
    IOS_WDA.disconnect(&pid);
    IOS_COREDEVICE_STUB.disconnect(&pid);
    IOS_MIRRORING.disconnect(&pid);
    IOS_SIM.disconnect(&pid);
    SYNTHETIC.disconnect(&pid);
}

/// Stop all managed helpers, cached connections, and Viewer workers on quit.
pub fn shutdown() {
    viewer_input::shutdown_all();
    wda::shutdown_all();
    ios_usb::shutdown_tunnels();
}

/// At launch, off the main thread: stop any orphaned tunnels an earlier run of
/// this instance left behind when it ended without [`shutdown`].
pub fn reap_leftovers() {
    if let Err(err) = std::thread::Builder::new()
        .name("phone-reap-leftovers".into())
        .spawn(ios_usb::reap_leftover_tunnels)
    {
        log::warn!("phone: failed to spawn leftover-tunnel cleanup thread: {err}");
    }
}

/// Assemble the phone-subsystem portion of `debugPhones`, preserving every
/// existing key (`phoneStreams`, `phoneDirect`, `adbSource`, `wda`, `mesh`)
/// and adding `coredevice`.
pub fn debug_state(phones: &[PhoneInfo], streams: Value) -> Value {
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
        "coredevice": IOS_COREDEVICE_STUB.debug(),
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

        for rel in ["ui/viewer.rs", "ui/shell.rs", "ui/device_card.rs"] {
            let path = root.join(rel);
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            assert!(
                !src.contains("PhonePlatform::"),
                "{rel} must not branch on PhonePlatform:: (use phone::caps / phone::setup / PhoneRoute)"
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
            json!({ "ios-mirror:test": { "tier": "sc-window" } }),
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
    fn coredevice_stub_returns_needs_setup_and_unsupported_tree() {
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
            capture(&info).unwrap_err().kind,
            super::super::driver::PhoneErrorKind::NeedsSetup
        );
        assert_eq!(
            ui_tree(&info).unwrap_err().kind,
            super::super::driver::PhoneErrorKind::Unsupported
        );
        assert!(setup(&info, false).is_some());
    }
}
