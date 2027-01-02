//! Windows Agent Screen application state, display registry, watchdog heartbeat,
//! and typed MCP control request dispatch.

pub mod backend;
mod elements;
pub(crate) mod handover;
#[cfg(test)]
mod handover_tests;
mod input;
#[cfg(test)]
mod input_queue_tests;
#[cfg(test)]
mod input_semantic_tests;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod move_tests;
mod press;
mod queue;
pub mod routing;
#[cfg(test)]
pub(crate) mod semantic_mock;
#[cfg(test)]
mod stale_element_tests;
#[cfg(test)]
pub(crate) mod tests;
mod types;
pub mod ui_snapshot;
mod watchdog;

pub use self::types::{CoreError, ManagedDisplay, WindowsDiagnostics};
pub use self::ui_snapshot::{CoreUiSnapshot, DisplaySummary, PendingApprovalItem, QueueUiSnapshot};
pub use self::watchdog::watchdog_ping_interval;

use self::backend::{HostBackend, LiveWindowsBackend};
use self::elements::ElementTable;
use self::handover::Home;
use self::press::{Releases, release_displays, stop_moves};
use self::queue::InputQueueState;
use self::watchdog::WatchdogState;
use crate::win::ccd::{ActiveDisplay, ScreenRect, compute_park_origin, find_by_target};
use crate::win::sudovda::{AdapterLuid, VirtualDisplayAddParams, WinGuid};
use agent_screen_mcp::protocol::{AgentReadyRequest, CreateDisplayRequest, DisplayOnlyRequest};
use agent_screen_model::arrangement::Side;
use agent_screen_store::Store;
use agent_screen_store::seal::Sealer;
use parking_lot::{Condvar, Mutex, RwLock};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

const DEFAULT_WIDTH: u32 = 1920;
const DEFAULT_HEIGHT: u32 = 1080;
const DEFAULT_REFRESH_HZ: u32 = 60;
const MIN_WIDTH: i64 = 320;
const MAX_WIDTH: i64 = 7680;
const MIN_HEIGHT: i64 = 240;
const MAX_HEIGHT: i64 = 4320;

#[derive(Default)]
pub(super) struct DisplayRegistry {
    pub(super) displays: HashMap<u64, ManagedDisplay>,
    pub(super) closed_connections: HashSet<u64>,
    /// Every screen this process created, including ones whose removal is pending.
    pub(super) agent_screens: HashSet<(AdapterLuid, u32)>,
    /// Windows on their way back to the user, which move once their app responds.
    pub(super) returning: HashMap<u64, Home>,
    pub(super) releases: Arc<Releases>,
    /// The displays and windows that get posted input right now.
    pub(super) posting: Vec<(u64, u64)>,
}

/// Shared state for the Windows Agent Screen daemon.
pub struct WindowsCore {
    store: Store,
    sealer: Arc<dyn Sealer>,
    backend: Arc<dyn HostBackend>,
    registry: Arc<Mutex<DisplayRegistry>>,
    /// Revision of user window moves. Agent input holds a read lock from target
    /// lookup to delivery, so a move never lands between the two.
    placement: Arc<RwLock<u64>>,
    pending_cleanup: Arc<Mutex<Vec<WinGuid>>>,
    next_display_id: AtomicU64,
    park_side: Mutex<Side>,
    watchdog_state: Arc<(Mutex<WatchdogState>, Condvar)>,
    watchdog_thread: Mutex<Option<JoinHandle<()>>>,
    watchdog_error: Arc<Mutex<Option<String>>>,
    watchdog_interval_override: Option<Duration>,
    queue_state: Arc<Mutex<InputQueueState>>,
    elements: Arc<Mutex<ElementTable>>,
    takeover_displays: Arc<Mutex<HashSet<u64>>>,
    loan_cancel: crate::win::input::LoanCancel,
}

/// Default per-user application data directory for Windows state files.
pub fn app_data_dir() -> std::path::PathBuf {
    agent_screen_mcp::endpoint::state_dir()
}

fn current_endpoint_label() -> String {
    #[cfg(windows)]
    {
        agent_screen_mcp::endpoint::pipe_name()
    }
    #[cfg(not(windows))]
    {
        agent_screen_mcp::endpoint::socket_path()
            .display()
            .to_string()
    }
}

impl WindowsCore {
    /// Open persistent SQLite state + DPAPI sealer (on Windows) in the default state directory.
    pub fn open(instance: Option<&str>) -> Self {
        let dir = app_data_dir();
        let sealer: Arc<dyn Sealer> = {
            #[cfg(windows)]
            {
                Arc::new(crate::win::dpapi::DpapiSealer::open(&dir, instance))
            }
            #[cfg(not(windows))]
            {
                Arc::new(agent_screen_store::seal::FileSealer::open(&dir, instance))
            }
        };
        let store = Store::open(&dir, instance);
        Self::from_parts(store, sealer, Arc::new(LiveWindowsBackend::new()), None)
    }

    /// Ephemeral in-memory core for unit tests and stateless CLI probes.
    pub fn in_memory() -> Self {
        Self::with_backend(Arc::new(LiveWindowsBackend::new()))
    }

    /// Ephemeral in-memory core backed by a custom [`HostBackend`] (for tests).
    pub fn with_backend(backend: Arc<dyn HostBackend>) -> Self {
        let dir = std::env::temp_dir().join("agent-screen-win-mem");
        let sealer: Arc<dyn Sealer> = Arc::new(agent_screen_store::seal::FileSealer::open(
            &dir,
            Some("mem"),
        ));
        Self::from_parts(Store::open_in_memory(), sealer, backend, None)
    }

    #[cfg(test)]
    pub(crate) fn with_backend_and_watchdog(
        backend: Arc<dyn HostBackend>,
        watchdog_interval: Duration,
    ) -> Self {
        let dir = std::env::temp_dir().join("agent-screen-win-mem");
        let sealer: Arc<dyn Sealer> = Arc::new(agent_screen_store::seal::FileSealer::open(
            &dir,
            Some("mem"),
        ));
        Self::from_parts(
            Store::open_in_memory(),
            sealer,
            backend,
            Some(watchdog_interval),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_store_and_sealer(
        store: Store,
        sealer: Arc<dyn Sealer>,
        backend: Arc<dyn HostBackend>,
    ) -> Self {
        Self::from_parts(store, sealer, backend, None)
    }

    fn from_parts(
        store: Store,
        sealer: Arc<dyn Sealer>,
        backend: Arc<dyn HostBackend>,
        watchdog_interval_override: Option<Duration>,
    ) -> Self {
        let queue_state = InputQueueState::load(&store, sealer.as_ref());
        Self {
            store,
            sealer,
            backend,
            registry: Arc::new(Mutex::new(DisplayRegistry::default())),
            placement: Arc::new(RwLock::new(0)),
            pending_cleanup: Arc::new(Mutex::new(Vec::new())),
            next_display_id: AtomicU64::new(1),
            park_side: Mutex::new(Side::Right),
            watchdog_state: Arc::new((Mutex::new(WatchdogState::new()), Condvar::new())),
            watchdog_thread: Mutex::new(None),
            watchdog_error: Arc::new(Mutex::new(None)),
            watchdog_interval_override,
            queue_state: Arc::new(Mutex::new(queue_state)),
            elements: Arc::new(Mutex::new(ElementTable::default())),
            takeover_displays: Arc::new(Mutex::new(HashSet::new())),
            loan_cancel: crate::win::input::LoanCancel::new(),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn sealer(&self) -> &dyn Sealer {
        self.sealer.as_ref()
    }

    /// Collect live Windows driver, CCD, WGC, and control endpoint diagnostics.
    pub fn diagnostics(&self) -> WindowsDiagnostics {
        let (sudovda_available, sudovda_protocol, sudovda_error) = match self.backend.probe_driver()
        {
            Ok(ver) => (true, Some(ver), None),
            Err(err) => (false, None, Some(err.to_string())),
        };
        let active_displays = self.backend.query_active_displays().map_or(0, |v| v.len());
        let managed_displays = self.registry.lock().displays.len();
        let pending_cleanup = self.pending_cleanup.lock().len();
        WindowsDiagnostics {
            platform: "windows",
            version: env!("AGENTSCREEN_BUILD_VERSION"),
            pipe_endpoint: current_endpoint_label(),
            state_dir: app_data_dir().display().to_string(),
            sudovda_available,
            sudovda_protocol,
            sudovda_error,
            capture: self.backend.capture_capabilities(),
            active_displays,
            managed_displays,
            pending_cleanup,
            watchdog_error: self.watchdog_error.lock().clone(),
        }
    }

    /// Grant a specific `(hwnd, pid)` pair one-shot permission to be placed onto `display_id`
    /// (used when the user explicitly approves moving a window onto an Agent Display).
    pub fn authorize_window(&self, display_id: u64, hwnd: u64, pid: u32) -> Result<(), CoreError> {
        let mut reg = self.registry.lock();
        let disp = reg
            .displays
            .get_mut(&display_id)
            .ok_or_else(|| CoreError::not_found(format!("display {display_id} does not exist")))?;
        disp.authorized_windows.insert(hwnd, pid);
        Ok(())
    }

    /// Mark `connection` closed and release every virtual display it owns.
    ///
    /// Marking `connection` closed atomically with draining `displays` ensures an
    /// in-flight `createDisplay` on a concurrent worker cannot register an orphaned
    /// display after disconnect cleanup starts. Any display whose driver removal fails
    /// is queued in `pending_cleanup` for watchdog and shutdown retries.
    pub fn release_connection(&self, connection: u64) {
        // Interrupt this connection's loan first: a held key keeps the read lock.
        self.disconnect_queue_connection(connection);
        let ending: Vec<u64> = {
            let reg = self.registry.lock();
            let owned = |d: &&ManagedDisplay| d.owner_connection == connection;
            let ending = reg.displays.values().filter(owned);
            ending.map(|d| d.display_id).collect()
        };
        stop_moves(&self.backend, &self.registry, &ending);
        let mut revision = self.placement.write();
        let owned: Vec<ManagedDisplay> = {
            let mut reg = self.registry.lock();
            reg.closed_connections.insert(connection);
            reg.displays
                .extract_if(|_, d| d.owner_connection == connection)
                .map(|(_, d)| d)
                .collect()
        };
        if !owned.is_empty() {
            *revision = revision.wrapping_add(1);
        }
        // Cancel any active foreground loan and clear queued state for this
        // connection before blocking SudoVDA driver removal loops over displays.
        self.disconnect_queue_connection(connection);
        for disp in &owned {
            self.takeover_displays.lock().remove(&disp.display_id);
            self.elements.lock().clear_display(disp.display_id);
            self.unregister_queue_display(disp.display_id);
        }
        release_displays(&self.backend, &self.registry, &owned);
        let mut had_retry = false;
        for disp in owned {
            self.return_on_disconnect(&disp);
            if let Err(err) = self.backend.remove_display(disp.monitor_guid) {
                tracing::warn!(
                    %err,
                    display_id = disp.display_id,
                    connection,
                    "windows: connection cleanup remove_display failed; queued for retry"
                );
                self.push_pending_cleanup(disp.monitor_guid);
                had_retry = true;
            }
        }
        self.refresh_cursor_guard();
        if had_retry {
            self.ensure_watchdog_running();
        } else {
            let (_, cvar) = &*self.watchdog_state;
            cvar.notify_all();
        }
    }

    /// Reclaim the closed-connection fence once all workers for `connection` have joined.
    pub fn finish_connection_cleanup(&self, connection: u64) {
        self.registry.lock().closed_connections.remove(&connection);
    }

    #[cfg(test)]
    pub(crate) fn closed_connection_count(&self) -> usize {
        self.registry.lock().closed_connections.len()
    }

    /// Dispatch a v1/v2 control request authenticated to `connection`.
    pub fn dispatch(
        &self,
        connection: u64,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        match method {
            "ping" => {
                let mut out = Map::new();
                out.insert("ok".into(), json!(true));
                out.insert("platform".into(), json!("windows"));
                Ok(out)
            }
            "getDiagnostics" | "diagnostics" => {
                let diag = self.diagnostics();
                match serde_json::to_value(diag) {
                    Ok(Value::Object(map)) => Ok(map),
                    _ => Err(CoreError::failed("failed to serialize diagnostics")),
                }
            }
            "agentReady" => {
                let req: AgentReadyRequest = parse_request(params)?;
                let mut out = Map::new();
                out.insert("ready".into(), json!(true));
                out.insert("platform".into(), json!("windows"));
                out.insert("client".into(), json!(req.client));
                Ok(out)
            }
            "listDisplays" => Ok(self.handle_list_displays(connection)),
            "createDisplay" => self.handle_create_display(connection, params),
            "endDisplay" => self.handle_end_display(connection, params),
            "listWindows" => self.handle_list_windows(connection, params),
            "placeWindow" => self.handle_place_window(connection, params),
            "windowState" => self.handle_window_state(connection, params),
            "elementAction" | "click" | "move" | "drag" | "mouseDown" | "mouseUp" | "scroll"
            | "type" | "key" | "holdKey" => self.handle_agent_input(connection, method, params),
            "cursorPosition" => self.handle_cursor_position(connection, params),
            "inputQueue" => self.handle_input_queue(connection, params),
            "screenshot" => self.handle_screenshot(connection, params),
            "settle" => self.handle_settle(connection, params),
            other => Err(CoreError::invalid(format!(
                "method {other:?} is not yet implemented on Windows"
            ))),
        }
    }

    fn handle_agent_input(
        &self,
        connection: u64,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let _placement = self.placement.read();
        match method {
            "elementAction" => self.handle_element_action(connection, params),
            "click" => self.handle_click(connection, params),
            "move" => self.handle_move(connection, params),
            "drag" => self.handle_drag(connection, params),
            "mouseDown" => self.handle_mouse_button(connection, params, true),
            "mouseUp" => self.handle_mouse_button(connection, params, false),
            "scroll" => self.handle_scroll(connection, params),
            "type" => self.handle_type(connection, params),
            "key" => self.handle_key(connection, params),
            _ => self.handle_hold_key(connection, params),
        }
    }

    fn handle_list_displays(&self, connection: u64) -> Map<String, Value> {
        let owned: Vec<ManagedDisplay> = self
            .registry
            .lock()
            .displays
            .values()
            .filter(|d| d.owner_connection == connection)
            .cloned()
            .collect();
        let active_count = self.backend.query_active_displays().map_or(0, |v| v.len());
        let mut out = Map::new();
        out.insert("displays".into(), json!(owned));
        out.insert("activeDisplayCount".into(), json!(active_count));
        out
    }

    fn handle_create_display(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: CreateDisplayRequest = parse_request(params)?;
        if req.session_key.trim().is_empty() {
            return Err(CoreError::invalid("sessionKey must be non-empty"));
        }
        if self
            .registry
            .lock()
            .closed_connections
            .contains(&connection)
        {
            return Err(CoreError::failed("control connection is closing"));
        }
        let width = validate_dim(req.width, DEFAULT_WIDTH, MIN_WIDTH, MAX_WIDTH, "width")?;
        let height = validate_dim(req.height, DEFAULT_HEIGHT, MIN_HEIGHT, MAX_HEIGHT, "height")?;

        if !req.new {
            let existing_id = self
                .registry
                .lock()
                .displays
                .values()
                .find(|d| d.owner_connection == connection && d.session_key == req.session_key)
                .map(|d| d.display_id);
            if let Some(existing_id) = existing_id
                && let Ok(existing_i64) = i64::try_from(existing_id)
                && let Ok(live) = self.live_owned_display(connection, existing_i64)
            {
                return Ok(live.created_reply(true));
            }
        }

        let id = self.next_display_id.fetch_add(1, Ordering::Relaxed);
        let guid = WinGuid::random_v4();
        let label = if req.title.trim().is_empty() {
            format!("AgentScreen{id}")
        } else {
            req.title
        };
        let add_params = VirtualDisplayAddParams::new(
            width,
            height,
            DEFAULT_REFRESH_HZ,
            guid,
            &label,
            &format!("AS{id:04}"),
        );
        let added = self
            .backend
            .add_display(&add_params)
            .map_err(|e| CoreError::failed(e.to_string()))?;
        self.registry
            .lock()
            .agent_screens
            .insert((added.adapter_luid, added.target_id));

        let verified_bounds = self.park_and_verify_display(added, width, height, guid)?;

        let managed = ManagedDisplay {
            display_id: id,
            monitor_guid: guid,
            adapter_luid: added.adapter_luid,
            target_id: added.target_id,
            width: verified_bounds.width,
            height: verified_bounds.height,
            refresh_hz: DEFAULT_REFRESH_HZ,
            bounds: verified_bounds,
            session_key: req.session_key,
            label,
            client: req.client,
            owner_connection: connection,
            authorized_windows: HashMap::new(),
            handovers: HashMap::new(),
            focused_window: None,
            pressed: None,
            cursor_pos: None,
        };
        {
            let mut reg = self.registry.lock();
            if reg.closed_connections.contains(&connection) {
                drop(reg);
                self.rollback_virtual_display(guid, "connection closed during createDisplay");
                return Err(CoreError::failed(
                    "control connection closed before virtual display registration",
                ));
            }
            reg.displays.insert(id, managed.clone());
        }
        self.register_queue_display(&managed);
        self.refresh_cursor_guard();
        *self.watchdog_error.lock() = None;
        self.ensure_watchdog_running();

        Ok(managed.created_reply(false))
    }

    fn park_and_verify_display(
        &self,
        added: crate::win::sudovda::VirtualDisplayAddOut,
        width: u32,
        height: u32,
        guid: WinGuid,
    ) -> Result<ScreenRect, CoreError> {
        let active_displays = match self.wait_for_ccd_target(added.adapter_luid, added.target_id) {
            Ok(list) => list,
            Err(err) => {
                self.rollback_virtual_display(guid, "CCD discovery failed");
                return Err(err);
            }
        };
        let existing_rects: Vec<ScreenRect> = active_displays
            .iter()
            .filter(|d| !(d.adapter_luid == added.adapter_luid && d.target_id == added.target_id))
            .map(|d| d.bounds)
            .collect();
        let side = *self.park_side.lock();
        let (px, py) = compute_park_origin(&existing_rects, width, height, side);

        if let Err(err) =
            self.backend
                .set_display_position(added.adapter_luid, added.target_id, px, py)
        {
            self.rollback_virtual_display(guid, "CCD parking failed");
            return Err(CoreError::failed(format!(
                "failed to park virtual display at ({px}, {py}): {err}"
            )));
        }

        // Confirm the applied geometry directly from CCD and verify it is isolated
        // (not primary, not cloned with another target, and not overlapping any user monitor).
        match self.backend.query_active_displays() {
            Ok(after) => match find_by_target(&after, added.adapter_luid, added.target_id) {
                Some(found) if found.bounds.x == px && found.bounds.y == py => {
                    if let Err(err) = ensure_isolated_virtual_display(found, &after) {
                        self.rollback_virtual_display(guid, "CCD display is not isolated");
                        return Err(err);
                    }
                    Ok(found.bounds)
                }
                Some(found) => {
                    self.rollback_virtual_display(guid, "CCD geometry mismatch");
                    Err(CoreError::failed(format!(
                        "virtual display parked at ({}, {}) instead of ({px}, {py})",
                        found.bounds.x, found.bounds.y
                    )))
                }
                None => {
                    self.rollback_virtual_display(guid, "virtual display vanished after parking");
                    Err(CoreError::failed(
                        "virtual display disappeared from CCD after parking",
                    ))
                }
            },
            Err(err) => {
                self.rollback_virtual_display(guid, "post-park CCD query failed");
                Err(CoreError::failed(format!(
                    "failed to verify virtual display bounds after parking: {err}"
                )))
            }
        }
    }

    fn wait_for_ccd_target(
        &self,
        adapter_luid: AdapterLuid,
        target_id: u32,
    ) -> Result<Vec<ActiveDisplay>, CoreError> {
        let attempts = self.backend.ccd_poll_attempts().max(1);
        let interval = self.backend.ccd_poll_interval();
        let mut last_err = None;
        for attempt in 0..attempts {
            match self.backend.query_active_displays() {
                Ok(displays) => {
                    if find_by_target(&displays, adapter_luid, target_id).is_some() {
                        return Ok(displays);
                    }
                    last_err = Some(format!(
                        "display ({adapter_luid:?}, target {target_id}) not yet present in CCD"
                    ));
                }
                Err(err) => {
                    last_err = Some(err.to_string());
                }
            }
            if attempt + 1 < attempts && !interval.is_zero() {
                std::thread::sleep(interval);
            }
        }
        Err(CoreError::failed(last_err.unwrap_or_else(|| {
            "timed out waiting for virtual display in CCD".into()
        })))
    }

    fn push_pending_cleanup(&self, guid: WinGuid) {
        let mut pending = self.pending_cleanup.lock();
        if !pending.contains(&guid) {
            pending.push(guid);
        }
    }

    fn rollback_virtual_display(&self, guid: WinGuid, reason: &str) {
        if let Err(err) = self.backend.remove_display(guid) {
            tracing::warn!(
                %err,
                reason,
                "windows: rollback remove_display failed; queued for retry"
            );
            self.push_pending_cleanup(guid);
            self.ensure_watchdog_running();
        }
    }

    fn handle_end_display(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: DisplayOnlyRequest = parse_request(params)?;
        let managed = self.owned_display(connection, req.display_id)?;

        self.end_display_from_ui(managed.display_id)?;
        let mut out = Map::new();
        out.insert("ended".into(), json!(true));
        out.insert("displayId".into(), json!(managed.display_id));
        Ok(out)
    }

    pub(super) fn owned_display(
        &self,
        connection: u64,
        display_id: i64,
    ) -> Result<ManagedDisplay, CoreError> {
        let id = u64::try_from(display_id)
            .map_err(|_| CoreError::invalid("displayId must be a positive integer"))?;
        let reg = self.registry.lock();
        let disp = reg
            .displays
            .get(&id)
            .ok_or_else(|| CoreError::not_found(format!("display {id} does not exist")))?;
        if disp.owner_connection != connection {
            return Err(CoreError::forbidden(format!(
                "display {id} belongs to another session; call create_display to get yours"
            )));
        }
        Ok(disp.clone())
    }

    /// Verify display ownership, ensure the virtual display is still isolated in CCD
    /// (not primary, cloned, or overlapping another monitor), and refresh its live geometry.
    pub(super) fn live_owned_display(
        &self,
        connection: u64,
        display_id: i64,
    ) -> Result<ManagedDisplay, CoreError> {
        let mut managed = self.owned_display(connection, display_id)?;
        let active = self.backend.query_active_displays().map_err(|e| {
            CoreError::failed(format!("failed to verify live display geometry: {e}"))
        })?;
        let live =
            find_by_target(&active, managed.adapter_luid, managed.target_id).ok_or_else(|| {
                CoreError::not_found(format!(
                    "display {} is no longer active in CCD",
                    managed.display_id
                ))
            })?;
        ensure_isolated_virtual_display(live, &active)?;
        let changed = managed.bounds != live.bounds;
        managed.bounds = live.bounds;
        managed.width = live.bounds.width;
        managed.height = live.bounds.height;
        if let Some(entry) = self.registry.lock().displays.get_mut(&managed.display_id)
            && entry.owner_connection == connection
        {
            entry.bounds = live.bounds;
            entry.width = live.bounds.width;
            entry.height = live.bounds.height;
        }
        if changed {
            self.end_press(managed.display_id);
            managed.pressed = None;
        }
        Ok(managed)
    }

    fn ensure_watchdog_running(&self) {
        watchdog::ensure_running(
            &self.watchdog_thread,
            &self.watchdog_state,
            &self.backend,
            &self.registry,
            &self.queue_state,
            &self.elements,
            &self.takeover_displays,
            &self.loan_cancel,
            &self.placement,
            &self.pending_cleanup,
            &self.watchdog_error,
            self.watchdog_interval_override,
        );
    }
}

impl Drop for WindowsCore {
    fn drop(&mut self) {
        let (state_lock, cvar) = &*self.watchdog_state;
        state_lock.lock().stop = true;
        cvar.notify_all();
        // Input borrows the core and stops its own moves as it returns. Should one still wait, it
        // must not start while the watchdog ends or once its display has left the registry.
        let ending: Vec<u64> = self.registry.lock().displays.keys().copied().collect();
        stop_moves(&self.backend, &self.registry, &ending);
        if let Some(handle) = self.watchdog_thread.lock().take() {
            handle.join().ok();
        }
        let displays = std::mem::take(&mut self.registry.lock().displays);
        release_displays(&self.backend, &self.registry, displays.values());
        let mut guids: Vec<_> = displays
            .values()
            .map(|d| {
                self.return_on_disconnect(d);
                d.monitor_guid
            })
            .collect();
        for guid in self.pending_cleanup.lock().drain(..) {
            if !guids.contains(&guid) {
                guids.push(guid);
            }
        }
        for guid in guids {
            self.backend.remove_display(guid).ok();
        }
    }
}

/// Reject cloned, primary, or overlapping display geometries so agent operations
/// can never read or drive a mirrored user desktop.
fn ensure_isolated_virtual_display(
    live: &ActiveDisplay,
    active: &[ActiveDisplay],
) -> Result<(), CoreError> {
    if live.primary {
        return Err(CoreError::forbidden(
            "virtual display is marked primary in CCD; refusing to operate on user desktop",
        ));
    }
    for other in active {
        if other.adapter_luid == live.adapter_luid && other.target_id == live.target_id {
            continue;
        }
        if other.adapter_luid == live.adapter_luid && other.source_id == live.source_id {
            return Err(CoreError::forbidden(
                "virtual display shares a cloned CCD source with another display; refusing to operate on mirrored desktop",
            ));
        }
        let overlaps = live.bounds.x < other.bounds.right()
            && live.bounds.right() > other.bounds.x
            && live.bounds.y < other.bounds.bottom()
            && live.bounds.bottom() > other.bounds.y;
        if overlaps {
            return Err(CoreError::forbidden(
                "virtual display overlaps another active display in CCD; refusing to operate on shared desktop area",
            ));
        }
    }
    Ok(())
}

pub(super) fn parse_request<T: DeserializeOwned>(
    params: &Map<String, Value>,
) -> Result<T, CoreError> {
    agent_screen_mcp::protocol::parse(params).map_err(CoreError::invalid)
}

fn validate_dim(
    raw: Option<i64>,
    default: u32,
    min: i64,
    max: i64,
    field: &str,
) -> Result<u32, CoreError> {
    let Some(v) = raw else {
        return Ok(default);
    };
    if !(min..=max).contains(&v) {
        return Err(CoreError::invalid(format!(
            "{field} must be between {min} and {max}, got {v}"
        )));
    }
    u32::try_from(v).map_err(|_| CoreError::invalid(format!("invalid {field}: {v}")))
}
