//! Route-dispatched facade over every [`PhoneDriver`] adapter.
//!
//! Callers in `control/` and `ui/` go through this module (re-exported at the
//! root of `crate::phone`) instead of branching on `PhonePlatform` or naming
//! backend submodules directly.

use super::driver::{Changed, PhoneDriver, PhoneError};
use super::setup::{SetupAction, SetupPlan};
use super::{
    ActionOutput, DirectInput, PhoneAction, PhoneShot, android, ios_cd, ios_mirroring, ios_sim,
    ios_usb, remote, synthetic, viewer_input, window,
};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute};
use agent_screen_model::phone_caps::{PhoneCaps, PointerMode};
use agent_screen_model::phone_tree::PhoneTree;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

static ANDROID: android::AndroidDriver = android::AndroidDriver;
static IOS_COREDEVICE: ios_cd::IosCoreDeviceDriver = ios_cd::IosCoreDeviceDriver;
static IOS_MIRRORING: ios_mirroring::IosMirroringDriver = ios_mirroring::IosMirroringDriver;
static IOS_SIM: ios_sim::IosSimDriver = ios_sim::IosSimDriver;
static SYNTHETIC: synthetic::SyntheticDriver = synthetic::SyntheticDriver;

/// The single exhaustive `PhoneRoute` -> `PhoneDriver` dispatch table.
fn driver(route: PhoneRoute) -> &'static dyn PhoneDriver {
    match route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => &ANDROID,
        PhoneRoute::IosCoreDevice | PhoneRoute::IosUsbPending | PhoneRoute::IosUsbUnsupported => {
            &IOS_COREDEVICE
        }
        PhoneRoute::IphoneMirroring => &IOS_MIRRORING,
        PhoneRoute::IosSimulator => &IOS_SIM,
        PhoneRoute::Synthetic => &SYNTHETIC,
    }
}

#[cfg(test)]
mod scan_tests {
    use super::Scan;
    #[test]
    fn idle_and_local_discovery_skip_unselected_network_transports() {
        let mut scan = Scan::default();
        let network = "android:10.0.0.2:5555";
        assert!(!scan.wants("android:"));
        scan.local = true;
        assert!(scan.android("android:usb"));
        assert!(!scan.android(network));
        scan.network = true;
        assert!(scan.android(network));
        scan.selected.insert(network.into());
        scan.local = false;
        scan.network = false;
        assert!(scan.android(network));
        assert!(!scan.android("android:usb"));
        assert!(!scan.wants("ios-usb:"));
    }
}

#[derive(Default)]
pub(crate) struct Discovery {
    /// Later scans have larger numbers, in the order they started.
    pub(crate) started: u64,
    pub(crate) devices: Vec<PhoneInfo>,
    pub(crate) hardware: BTreeMap<String, String>,
    pub(crate) transports: BTreeMap<String, (String, u64)>,
}

impl From<Vec<PhoneInfo>> for Discovery {
    fn from(devices: Vec<PhoneInfo>) -> Self {
        Self {
            devices,
            ..Self::default()
        }
    }
}

#[derive(Default)]
pub(crate) struct Scan {
    pub(crate) selected: std::collections::BTreeSet<String>,
    pub(crate) local: bool,
    pub(crate) network: bool,
}

impl Scan {
    fn wants(&self, prefix: &str) -> bool {
        self.local || self.selected.iter().any(|id| id.starts_with(prefix))
    }
    pub(super) fn android(&self, id: &str) -> bool {
        self.selected.contains(id)
            || (self.local
                && (self.network
                    || (!id.trim_start_matches("android:").contains(':')
                        && !id.contains("_adb-tls-"))))
    }
}

pub(crate) fn discover_all() -> Discovery {
    discover(Scan {
        local: true,
        ..Scan::default()
    })
}

/// Discovery sources run concurrently. A single USB scan selects the driver
/// for each iPhone. Device drivers operate on already selected routes.
pub(crate) fn discover(scan: Scan) -> Discovery {
    static STARTED: AtomicU64 = AtomicU64::new(1);
    let started = STARTED.fetch_add(1, Ordering::Relaxed);
    let mut sources = Vec::new();
    if scan.wants("ios-usb:") {
        sources.push(("ios_usb", std::thread::spawn(|| ios_usb::discover().into())));
    }
    if scan.wants("ios-mirror:") {
        sources.push((
            "ios_mirroring",
            std::thread::spawn(|| ios_mirroring::discover().into()),
        ));
    }
    if scan.wants("ios-sim:") {
        let selected = scan.selected.clone();
        sources.push((
            "ios_sim",
            std::thread::spawn(move || ios_sim::discover(&selected).into()),
        ));
    }
    if scan.wants("android:") {
        sources.push((
            "android",
            std::thread::spawn(move || {
                let mut identities = BTreeMap::new();
                let mut adb_transports = BTreeMap::new();
                let mut devices = android::discover(&scan, &mut identities, &mut adb_transports);
                remote::merge_remote_android(
                    &mut devices,
                    &scan,
                    &mut identities,
                    &mut adb_transports,
                );
                devices.retain(|p| scan.android(&p.id));
                let hardware: BTreeMap<String, String> = devices
                    .iter()
                    .filter(|p| p.available)
                    .filter(|p| {
                        adb_transports
                            .get(&p.serial)
                            .is_some_and(|(_, epoch)| android::is_adb_epoch_live(*epoch))
                    })
                    .filter_map(|p| Some((p.id.clone(), identities.get(&p.serial)?.clone())))
                    .collect();
                let transports = devices
                    .iter()
                    .filter(|p| p.available && hardware.contains_key(&p.id))
                    .filter_map(|p| {
                        let (tid, epoch) = adb_transports.get(&p.serial)?;
                        android::is_adb_epoch_live(*epoch)
                            .then(|| (p.id.clone(), (tid.clone(), *epoch)))
                    })
                    .collect();
                Discovery {
                    devices,
                    hardware,
                    transports,
                    ..Discovery::default()
                }
            }),
        ));
    }
    let mut all = Discovery::from(synthetic::discover());
    for (label, handle) in sources {
        if let Ok(found) = handle.join() {
            all.devices.extend(found.devices);
            all.hardware.extend(found.hardware);
            all.transports.extend(found.transports);
        } else {
            tracing::warn!("phone: {label} discovery thread panicked");
        }
    }
    all.started = started;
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
        | PhoneRoute::IosUsbUnsupported
        | PhoneRoute::IphoneMirroring
        | PhoneRoute::IosSimulator
        | PhoneRoute::Synthetic => {}
    }
}

/// Capture a PNG screenshot from `info` only while its route remains at
/// `expected_gen`. Blocking: call off the main thread.
pub(crate) fn capture_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneShot, PhoneError> {
    if route_generation(&info.id) != expected_gen {
        return Err(PhoneError::failed("the phone is no longer available"));
    }
    match info.route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => {
            android::capture_at_generation(info, expected_gen)
        }
        _ => driver(info.route).capture(info),
    }
}

/// Read the UI accessibility hierarchy of `info`. Blocking: call off the main thread.
#[cfg(test)]
pub(crate) fn ui_tree(info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
    ui_tree_at_generation(info, route_generation(&info.id))
}

/// Read the UI accessibility hierarchy of `info` only while its route remains
/// at `expected_gen`. Blocking: call off the main thread.
pub(crate) fn ui_tree_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneTree, PhoneError> {
    if route_generation(&info.id) != expected_gen {
        return Err(PhoneError::failed("the phone is no longer available"));
    }
    match info.route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => {
            android::ui_tree_at_generation(info, expected_gen)
        }
        _ => driver(info.route).ui_tree(info),
    }
}

#[derive(Default)]
struct RouteState {
    generation: u64,
    adb_transport: Option<String>,
}

#[derive(Default)]
struct RouteRegistry {
    adb_daemon_epoch: u64,
    routes: HashMap<PhoneId, RouteState>,
}

fn route_registry() -> &'static Mutex<RouteRegistry> {
    static REGISTRY: OnceLock<Mutex<RouteRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

/// Current local ADB daemon epoch (increments on every ADB server restart).
pub(crate) fn adb_daemon_epoch() -> u64 {
    route_registry().lock().adb_daemon_epoch
}

/// Advance the ADB daemon epoch and invalidate every Android route and
/// verified transport when the local ADB daemon restarts (its `transport_id`
/// counter resets to 1).
pub(crate) fn invalidate_all_android_routes() {
    let mut reg = route_registry().lock();
    reg.adb_daemon_epoch = reg.adb_daemon_epoch.wrapping_add(1);
    for (id, state) in &mut reg.routes {
        if id.starts_with("android:") {
            state.generation = state.generation.wrapping_add(1);
            state.adb_transport = None;
        }
    }
}

/// Atomically invalidate all Android routes only if `adb_daemon_epoch` is
/// still at `expected_epoch`, so a stale daemon watcher cannot clobber a
/// newer daemon's routes.
pub(crate) fn invalidate_android_routes_if_epoch(expected_epoch: u64) {
    let mut reg = route_registry().lock();
    if reg.adb_daemon_epoch != expected_epoch {
        return;
    }
    reg.adb_daemon_epoch = reg.adb_daemon_epoch.wrapping_add(1);
    for (id, state) in &mut reg.routes {
        if id.starts_with("android:") {
            state.generation = state.generation.wrapping_add(1);
            state.adb_transport = None;
        }
    }
}

#[cfg(test)]
pub(crate) fn adb_epoch_test_lock() -> &'static parking_lot::RwLock<()> {
    static LOCK: OnceLock<parking_lot::RwLock<()>> = OnceLock::new();
    LOCK.get_or_init(|| parking_lot::RwLock::new(()))
}

/// Current route generation for `phone_id` (0 before any revocation).
pub(crate) fn route_generation(phone_id: &str) -> u64 {
    route_registry()
        .lock()
        .routes
        .get(phone_id)
        .map_or(0, |s| s.generation)
}

/// Advance `phone_id`'s route generation and clear its verified ADB transport
/// when the device becomes unavailable, disconnects, or is revoked, so queued
/// actions and ADB fallback stop immediately.
pub(crate) fn revoke_route_generation(phone_id: &str) {
    let mut reg = route_registry().lock();
    let state = reg.routes.entry(phone_id.to_string()).or_default();
    state.generation = state.generation.wrapping_add(1);
    state.adb_transport = None;
}

/// Record the verified ADB `transport_id` for `phone_id`'s current route
/// generation only while the local ADB daemon remains at `adb_epoch`.
pub(crate) fn set_verified_transport(phone_id: &str, transport_id: String, adb_epoch: u64) {
    let mut reg = route_registry().lock();
    if reg.adb_daemon_epoch != adb_epoch {
        return;
    }
    reg.routes
        .entry(phone_id.to_string())
        .or_default()
        .adb_transport = Some(transport_id);
}

/// Return the verified ADB `(transport_id, adb_epoch)` for `phone_id` only
/// while it remains at `expected_gen`.
pub(crate) fn verified_transport_at_generation(
    phone_id: &str,
    expected_gen: u64,
) -> Result<(String, u64), String> {
    let reg = route_registry().lock();
    let state = reg.routes.get(phone_id);
    let current_gen = state.map_or(0, |s| s.generation);
    if current_gen != expected_gen {
        return Err("the phone is no longer available".into());
    }
    let tid = state
        .and_then(|s| s.adb_transport.clone())
        .ok_or_else(|| "the phone is no longer available".to_string())?;
    Ok((tid, reg.adb_daemon_epoch))
}

/// Perform `action` only while `info.id` remains at `expected_gen`, preventing
/// a revoked or replaced device from receiving queued input or ADB fallback.
pub(crate) fn perform_at_generation(
    info: &PhoneInfo,
    action: &PhoneAction,
    expected_gen: u64,
) -> Result<ActionOutput, PhoneError> {
    if route_generation(&info.id) != expected_gen {
        return Err(PhoneError::failed("the phone is no longer available"));
    }
    match info.route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => {
            android::perform_at_generation(info, action, expected_gen)
        }
        _ => driver(info.route).perform(info, action),
    }
}

/// Forward a real-time pointer/wheel event to `info`'s driver only while
/// `info.id` remains at `expected_gen` (non-Android window drivers still allow
/// best-effort `PointerUp` lifts when a phone just became unavailable).
pub(crate) fn live_input_at_generation(
    info: &PhoneInfo,
    input: DirectInput,
    expected_gen: u64,
) -> Result<(), PhoneError> {
    if !matches!(input, DirectInput::PointerUp { .. }) && route_generation(&info.id) != expected_gen
    {
        return Err(PhoneError::failed("the phone is no longer available"));
    }
    match info.route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => {
            android::live_input_at_generation(info, input, expected_gen)
        }
        _ => driver(info.route).live_input(info, input),
    }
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
    IOS_COREDEVICE.release(&pid);
    IOS_MIRRORING.release(&pid);
    IOS_SIM.release(&pid);
    SYNTHETIC.release(&pid);
}

/// Tear down managed helpers, cached sessions, and Viewer worker threads when
/// `phone_id` disconnects or is removed by the user.
pub(crate) fn disconnected(phone_id: &str) {
    revoke_route_generation(phone_id);
    viewer_input::stop_for_phone(phone_id);
    let pid = phone_id.to_string();
    ANDROID.disconnect(&pid);
    IOS_COREDEVICE.disconnect(&pid);
    IOS_MIRRORING.disconnect(&pid);
    IOS_SIM.disconnect(&pid);
    SYNTHETIC.disconnect(&pid);
}

/// Stop all managed helpers, cached connections, and Viewer workers on quit.
pub(crate) fn shutdown() {
    viewer_input::shutdown_all();
    ios_cd::shutdown_all();
}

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
        let Ok(entries) = fs_err::read_dir(dir) else {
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
            let src = fs_err::read_to_string(&path)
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
            let src = fs_err::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            assert!(
                !src.contains("PhonePlatform::"),
                "{} must not branch on PhonePlatform:: (dispatch strictly by PhoneRoute)",
                path.display()
            );
        }

        let forbidden_backends = [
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
                let src = fs_err::read_to_string(&path)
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
    fn debug_state_includes_streams_and_drivers() {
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

    #[test]
    fn verified_transport_is_cleared_on_revocation_and_daemon_restart() {
        let _epoch_guard = adb_epoch_test_lock().write();
        let id = "android:verified-transport-test";
        let gen0 = route_generation(id);
        let epoch0 = adb_daemon_epoch();
        assert!(verified_transport_at_generation(id, gen0).is_err());

        set_verified_transport(id, "42".into(), epoch0);
        assert_eq!(
            verified_transport_at_generation(id, gen0).unwrap(),
            ("42".into(), epoch0)
        );

        revoke_route_generation(id);
        let gen1 = route_generation(id);
        assert_ne!(gen0, gen1);
        assert!(verified_transport_at_generation(id, gen0).is_err());
        assert!(verified_transport_at_generation(id, gen1).is_err());

        // A replacement device at the same phone ID gets its own generation and transport.
        set_verified_transport(id, "99".into(), epoch0);
        assert!(verified_transport_at_generation(id, gen0).is_err());
        assert_eq!(
            verified_transport_at_generation(id, gen1).unwrap(),
            ("99".into(), epoch0)
        );

        // An ADB daemon restart invalidates all Android transports and rejects old-epoch writes.
        invalidate_all_android_routes();
        let gen2 = route_generation(id);
        let epoch1 = adb_daemon_epoch();
        assert_ne!(gen1, gen2);
        assert_ne!(epoch0, epoch1);
        assert!(verified_transport_at_generation(id, gen1).is_err());
        assert!(verified_transport_at_generation(id, gen2).is_err());
        set_verified_transport(id, "1".into(), epoch0);
        assert!(verified_transport_at_generation(id, gen2).is_err());
        set_verified_transport(id, "1".into(), epoch1);
        assert_eq!(
            verified_transport_at_generation(id, gen2).unwrap(),
            ("1".into(), epoch1)
        );
    }
}
