//! UI-facing snapshots, Takeover enforcement, live frame capture, and
//! sealed Autonomy Mode controls on [`super::WindowsCore`].
//!
//! Layer rule: `core/` exposes read-only snapshots and explicit user actions
//! without importing `ui/`.

use super::{
    CoreError, ManagedDisplay, WindowsCore, WindowsDiagnostics, ensure_isolated_virtual_display,
};
use crate::win::capture::CapturedFrame;
use crate::win::ccd::{ScreenRect, find_by_target};
use crate::win::windows::window_belongs_to_display;
use agent_screen_model::autonomy::Mode;
use serde::Serialize;

/// Summary of one live Agent Display shown in Peek and the Viewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplaySummary {
    pub display_id: u64,
    pub session_key: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bounds: ScreenRect,
    pub takeover_active: bool,
    pub window_count: usize,
}

/// One waiting Input Queue request presented on the user approval surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalItem {
    pub request_id: u64,
    pub display_id: u32,
    pub owner_label: String,
    pub operation: String,
    pub reason: String,
    pub purpose: Option<String>,
    pub ask_only: bool,
}

/// Snapshot of the Input Queue and sealed Autonomy Mode for the desktop UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueUiSnapshot {
    pub mode: Mode,
    pub approval: u64,
    pub grant_open: bool,
    pub pending: Vec<PendingApprovalItem>,
}

/// Combined live snapshot consumed by the Windows GPUI desktop shell.
#[derive(Clone, Debug)]
pub struct CoreUiSnapshot {
    pub diagnostics: WindowsDiagnostics,
    pub displays: Vec<DisplaySummary>,
    pub queue: QueueUiSnapshot,
}

impl WindowsCore {
    /// Collect a coherent UI snapshot of diagnostics, displays, Takeover flags,
    /// and pending Input Queue approvals.
    pub fn ui_snapshot(&self) -> CoreUiSnapshot {
        let diagnostics = self.diagnostics();
        let all_windows = self.backend.list_windows().unwrap_or_default();
        let takeover = self.takeover_displays.lock().clone();
        let mut displays: Vec<DisplaySummary> = self
            .registry
            .lock()
            .displays
            .values()
            .map(|disp| {
                let window_count = all_windows
                    .iter()
                    .filter(|w| !w.minimized && window_belongs_to_display(w.bounds, disp.bounds))
                    .count();
                DisplaySummary {
                    display_id: disp.display_id,
                    session_key: disp.session_key.clone(),
                    width: disp.width,
                    height: disp.height,
                    refresh_hz: disp.refresh_hz,
                    bounds: disp.bounds,
                    takeover_active: takeover.contains(&disp.display_id),
                    window_count,
                }
            })
            .collect();
        displays.sort_by_key(|d| d.display_id);

        CoreUiSnapshot {
            diagnostics,
            displays,
            queue: self.queue_ui_snapshot(),
        }
    }

    /// Capture a live frame of an isolated Agent Display for Peek or the Viewer.
    pub fn capture_display_frame(&self, display_id: u64) -> Result<CapturedFrame, CoreError> {
        let managed = self
            .registry
            .lock()
            .displays
            .get(&display_id)
            .cloned()
            .ok_or_else(|| CoreError::not_found(format!("display {display_id} does not exist")))?;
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
        self.backend
            .capture_display(live.bounds)
            .map_err(|e| CoreError::failed(e.to_string()))
    }

    /// Toggle user Takeover on `display_id`. While active, agent input and element
    /// actions targeting that display are rejected until the user hands control back.
    pub fn set_takeover(&self, display_id: u64, active: bool) -> Result<bool, CoreError> {
        if !self.registry.lock().displays.contains_key(&display_id) {
            return Err(CoreError::not_found(format!(
                "display {display_id} does not exist"
            )));
        }
        let mut set = self.takeover_displays.lock();
        if active {
            set.insert(display_id);
        } else {
            set.remove(&display_id);
        }
        Ok(active)
    }

    /// Whether the user currently holds Takeover on `display_id`.
    pub fn is_takeover_active(&self, display_id: u64) -> bool {
        self.takeover_displays.lock().contains(&display_id)
    }

    /// End a managed display directly from the user UI (Peek / Viewer).
    pub fn end_display_from_ui(&self, display_id: u64) -> Result<(), CoreError> {
        let managed = self
            .registry
            .lock()
            .displays
            .get(&display_id)
            .cloned()
            .ok_or_else(|| CoreError::not_found(format!("display {display_id} does not exist")))?;
        self.backend
            .remove_display(managed.monitor_guid)
            .map_err(|e| CoreError::failed(e.to_string()))?;
        self.registry.lock().displays.remove(&managed.display_id);
        self.takeover_displays.lock().remove(&managed.display_id);
        self.elements.lock().clear_display(managed.display_id);
        self.unregister_queue_display(managed.display_id);
        self.refresh_cursor_guard();
        let (_, cvar) = &*self.watchdog_state;
        cvar.notify_all();
        Ok(())
    }

    /// Verify display ownership, live CCD isolation, and that the user is not
    /// currently in Takeover before allowing an agent input or element mutation.
    pub(super) fn live_owned_display_for_action(
        &self,
        connection: u64,
        display_id: i64,
    ) -> Result<ManagedDisplay, CoreError> {
        let managed = self.live_owned_display(connection, display_id)?;
        if self.is_takeover_active(managed.display_id) {
            return Err(CoreError::forbidden(format!(
                "display {} is in user takeover; wait for the user to hand control back",
                managed.display_id
            )));
        }
        Ok(managed)
    }
}
