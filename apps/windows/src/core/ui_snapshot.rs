//! UI-facing snapshots, Takeover enforcement, live frame capture, and
//! sealed Autonomy Mode controls on [`super::WindowsCore`].
//!
//! Layer rule: `core/` exposes read-only snapshots and explicit user actions
//! without importing `ui/`.

use super::queue::{InputQueueState, operation_base, reconcile_queue, to_model_display_id};
use super::{
    CoreError, ManagedDisplay, WindowsCore, WindowsDiagnostics, ensure_isolated_virtual_display,
};
use crate::win::capture::CapturedFrame;
use crate::win::ccd::{ScreenRect, find_by_target};
use crate::win::windows::window_belongs_to_display;
use agent_screen_model::autonomy::{Mode, Setting};
use serde::Serialize;
use std::collections::HashSet;

/// Summary of one live Agent Display shown in Peek and the Viewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplaySummary {
    pub display_id: u64,
    pub label: String,
    pub client: String,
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
        let all_windows = self.agent_windows().unwrap_or_default();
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
                    label: disp.label.clone(),
                    client: disp.client.clone(),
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
    /// actions targeting that display are rejected, active loans are interrupted,
    /// and any open Input Queue grant covering the display is revoked.
    pub fn set_takeover(&self, display_id: u64, active: bool) -> Result<bool, CoreError> {
        if !self.registry.lock().displays.contains_key(&display_id) {
            return Err(CoreError::not_found(format!(
                "display {display_id} does not exist"
            )));
        }
        {
            let mut set = self.takeover_displays.lock();
            if active {
                if set.insert(display_id) {
                    self.elements.lock().taken_over(display_id);
                }
            } else if set.remove(&display_id) {
                self.elements.lock().sent(
                    display_id,
                    agent_screen_model::numbers::Sent::Navigate,
                    None,
                );
            }
        }
        self.apply_queue_takeover(display_id, active);
        Ok(active)
    }

    /// Whether the user currently holds Takeover on `display_id`.
    pub fn is_takeover_active(&self, display_id: u64) -> bool {
        self.takeover_displays.lock().contains(&display_id)
    }

    /// End a managed display directly from the user UI (Peek / Viewer).
    pub fn end_display_from_ui(&self, display_id: u64) -> Result<(), CoreError> {
        self.display_for_transfer(display_id)?;
        // Leave the queue before waiting for agent input that is already running:
        // this interrupts a held key and stops a request that is still being admitted.
        self.unregister_queue_display(display_id);
        let mut revision = self.placement.write();
        *revision = revision.wrapping_add(1);
        let managed = self.display_for_transfer(display_id)?;
        // Restoring may succeed where removing fails: old element numbers must not outlive it.
        self.elements.lock().retire_display(display_id);
        let removed = self.restore_handovers(&managed).and_then(|()| {
            self.backend
                .remove_display(managed.monitor_guid)
                .map_err(|e| CoreError::failed(e.to_string()))
        });
        if let Err(err) = removed {
            self.register_queue_display(&managed);
            self.apply_queue_takeover(display_id, self.is_takeover_active(display_id));
            return Err(err);
        }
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

    /// Approve waiting Input Queue requests only when every request that would
    /// be admitted by `approval` is explicitly listed in `reviewed_ids`.
    pub fn allow_input_queue_reviewed(&self, approval: u64, reviewed_ids: &[u64]) -> bool {
        let unrestricted = self.queue_state.lock().setting.unrestricted;
        let probed = self.backend.probe_user_hands(unrestricted);
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        if approval != qs.queue.approval() {
            return false;
        }
        let affected = affected_allow_ids(&qs, &self.takeover_displays.lock());
        if affected.is_empty() || !affected.iter().all(|id| reviewed_ids.contains(id)) {
            return false;
        }
        let allowed = qs
            .queue
            .allow_matching(approval, now, |id| reviewed_ids.contains(&id));
        if allowed {
            let (hands, stamp) = qs.effective_hands(probed);
            qs.last_observed_input_stamp = stamp;
            qs.last_observed_idle_ms = Some(hands.idle_ms);
        }
        reconcile_queue(&mut qs, now);
        allowed
    }

    /// Approve all currently waiting Input Queue requests matching `approval`
    /// (programmatic helper for tests where every waiting request is reviewed).
    pub fn allow_input_queue(&self, approval: u64) -> bool {
        let reviewed_ids: Vec<u64> = {
            let mut qs = self.queue_state.lock();
            let now = qs.now_ms();
            reconcile_queue(&mut qs, now);
            qs.queue.waiting().map(|r| r.id).collect()
        };
        self.allow_input_queue_reviewed(approval, &reviewed_ids)
    }

    /// Decline waiting Input Queue requests only when every request that would
    /// be declined by `approval` is explicitly listed in `reviewed_ids`.
    pub fn decline_input_queue_reviewed(&self, approval: u64, reviewed_ids: &[u64]) -> bool {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        if approval != qs.queue.approval() {
            return false;
        }
        let affected = affected_decline_ids(&qs);
        if affected.is_empty() || !affected.iter().all(|id| reviewed_ids.contains(id)) {
            return false;
        }
        let before = qs.queue.approval();
        qs.queue
            .decline_matching(approval, now, |id| reviewed_ids.contains(&id));
        reconcile_queue(&mut qs, now);
        qs.queue.approval() != before
    }

    /// Decline all currently waiting Input Queue requests matching `approval`.
    pub fn decline_input_queue(&self, approval: u64) -> bool {
        let reviewed_ids: Vec<u64> = {
            let mut qs = self.queue_state.lock();
            let now = qs.now_ms();
            reconcile_queue(&mut qs, now);
            qs.queue.waiting().map(|r| r.id).collect()
        };
        self.decline_input_queue_reviewed(approval, &reviewed_ids)
    }

    /// Stop Autonomy Mode (resets to Ask, revokes active/open loans, and persists
    /// sealed state). On persistence failure, retires the stored seal domain so a
    /// permissive setting cannot reload after restart, and returns an error.
    pub fn stop_autonomy(&self) -> Result<(), CoreError> {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        qs.setting.stop();
        qs.queue.stop();
        self.loan_cancel.trigger();
        reconcile_queue(&mut qs, now);
        self.persist_ask_fail_closed(&qs.setting)
    }

    /// Update the user's Autonomy Mode from the desktop UI and seal it to the store.
    pub fn set_autonomy_mode(&self, mode: Mode) -> Result<Mode, CoreError> {
        if mode == Mode::Ask {
            self.stop_autonomy()?;
            return Ok(Mode::Ask);
        }
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        let previous = qs.setting.clone();
        qs.setting.choose(mode);
        if !self.store.put_sealed(&qs.setting, self.sealer.as_ref()) {
            qs.setting = previous;
            return Err(CoreError::failed(
                "failed to persist sealed Autonomy Mode setting",
            ));
        }
        reconcile_queue(&mut qs, now);
        Ok(qs.setting.mode())
    }

    fn persist_ask_fail_closed(&self, setting: &Setting) -> Result<(), CoreError> {
        if self.store.put_sealed(setting, self.sealer.as_ref()) {
            return Ok(());
        }
        let voided = self.store.void_seal::<Setting>(self.sealer.as_ref());
        if voided {
            tracing::warn!(
                "autonomy: failed to persist Stop to store; retired stored seal so restart loads as Ask"
            );
            Err(CoreError::failed(
                "autonomy stopped for this session, but saving to disk failed; the stored seal was retired so restart loads as Ask",
            ))
        } else {
            tracing::error!("autonomy: failed to persist Stop and failed to retire stored seal");
            Err(CoreError::failed(
                "autonomy stopped for this session, but saving to disk and retiring the stored seal both failed; check local storage before restarting",
            ))
        }
    }

    /// Synchronize display Takeover into the Input Queue, revoking active loans
    /// and any open grant covering `display_id` immediately when `active` is true.
    fn apply_queue_takeover(&self, display_id: u64, active: bool) {
        let model_id = to_model_display_id(display_id);
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        qs.queue.takeover(model_id, active, now);
        if active {
            let covers_display = qs
                .queue
                .owner(model_id)
                .is_some_and(|owner| qs.queue.grant().is_some_and(|g| g.admits(owner)));
            if covers_display {
                qs.queue.stop();
            }
            self.loan_cancel.trigger();
        }
        reconcile_queue(&mut qs, now);
    }

    /// Snapshot Input Queue state and pending user approval items for the desktop UI.
    pub(crate) fn queue_ui_snapshot(&self) -> QueueUiSnapshot {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        let mode_grant = qs.queue.mode_grant().is_some();
        let pending = qs
            .queue
            .waiting()
            .filter(|req| !mode_grant || req.ask_only)
            .map(|req| PendingApprovalItem {
                request_id: req.id,
                display_id: req.owner.display,
                owner_label: InputQueueState::peer_label(&req.owner),
                operation: operation_base(&req.operation).to_owned(),
                reason: req.reason.clone(),
                purpose: req.purpose.clone(),
                ask_only: req.ask_only,
            })
            .collect();
        QueueUiSnapshot {
            mode: qs.setting.mode(),
            approval: qs.queue.approval(),
            grant_open: qs.queue.grant().is_some(),
            pending,
        }
    }
}

fn affected_allow_ids(qs: &InputQueueState, takeovers: &HashSet<u64>) -> Vec<u64> {
    let takeover_models: HashSet<u32> =
        takeovers.iter().copied().map(to_model_display_id).collect();
    if qs.queue.mode_grant().is_some() {
        qs.queue
            .waiting()
            .filter(|r| r.ask_only && !takeover_models.contains(&r.owner.display))
            .map(|r| r.id)
            .collect()
    } else if qs.queue.grant().is_none() {
        qs.queue
            .waiting()
            .filter(|r| !takeover_models.contains(&r.owner.display))
            .map(|r| r.id)
            .collect()
    } else {
        Vec::new()
    }
}

fn affected_decline_ids(qs: &InputQueueState) -> Vec<u64> {
    if qs.queue.mode_grant().is_some() {
        qs.queue
            .waiting()
            .filter(|r| r.ask_only)
            .map(|r| r.id)
            .collect()
    } else if qs.queue.grant().is_none() {
        qs.queue.waiting().map(|r| r.id).collect()
    } else {
        Vec::new()
    }
}
