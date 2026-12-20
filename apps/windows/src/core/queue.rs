//! Input Queue, Autonomy Mode enforcement, UIPI/Protected-App policy,
//! foreground `SendInput` loan permits, and `WH_MOUSE_LL` cursor guard syncing
//! for [`super::WindowsCore`].

use super::ui_snapshot::{PendingApprovalItem, QueueUiSnapshot};
use super::{CoreError, ManagedDisplay, WindowsCore, parse_request};
use crate::win::cursor_guard::build_guard_layout;
use crate::win::input::{LoanPermit, UserHandsSnapshot, is_protected_process_name};
use agent_screen_mcp::protocol::InputQueueRequest;
use agent_screen_model::autonomy::{self, Crossing, Decision, Mode, Setting, Subject};
use agent_screen_model::input_queue::{Action, EnqueueError, Owner, Queue, RequestId, Status};
use agent_screen_model::model::DisplayId;
use agent_screen_model::user_activity::Hands;
use agent_screen_store::Store;
use agent_screen_store::seal::{Sealed, Sealer};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// Policy evaluation result for a target process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TargetPolicy {
    pub(super) protected: bool,
    pub(super) unrestricted: bool,
}

impl TargetPolicy {
    pub(super) fn blocks_background(self) -> bool {
        self.protected && !self.unrestricted
    }
}

/// Core state coordinating the Input Queue, sealed Autonomy setting, and CDP port bindings.
pub(super) struct InputQueueState {
    pub(super) queue: Queue,
    pub(super) setting: Setting,
    pub(super) last_observed_input_stamp: Option<u64>,
    pub(super) last_observed_idle_ms: Option<u64>,
    pub(super) interrupted: bool,
    #[cfg(test)]
    pub(super) test_hands: Option<Hands>,
    #[cfg(test)]
    pub(super) clock_offset_ms: u64,
    pub(super) started_at: Instant,
    pub(super) next_op_seq: u64,
    pub(super) cdp_pid_ports: HashMap<u32, u16>,
    pub(super) cdp_hwnd_ports: HashMap<u64, u16>,
}

impl InputQueueState {
    pub(super) fn load(store: &Store, sealer: &dyn Sealer) -> Self {
        let setting = match store.get_sealed::<Setting>(sealer) {
            Sealed::Good(s) => s,
            Sealed::Rejected { raw, .. } => Setting::unsealed(Some(&raw)),
            Sealed::Missing => Setting::default(),
        };
        Self {
            queue: Queue::default(),
            setting,
            last_observed_input_stamp: None,
            last_observed_idle_ms: None,
            interrupted: false,
            #[cfg(test)]
            test_hands: None,
            #[cfg(test)]
            clock_offset_ms: 0,
            started_at: Instant::now(),
            next_op_seq: 0,
            cdp_pid_ports: HashMap::new(),
            cdp_hwnd_ports: HashMap::new(),
        }
    }

    pub(super) fn now_ms(&self) -> u64 {
        let base = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        #[cfg(test)]
        {
            base.saturating_add(self.clock_offset_ms)
        }
        #[cfg(not(test))]
        {
            base
        }
    }

    fn effective_hands(&self, probed: UserHandsSnapshot) -> (Hands, Option<u64>) {
        let (mut hands, stamp) = {
            #[cfg(test)]
            {
                match self.test_hands {
                    Some(h) => (h, None),
                    None => (probed.hands, probed.last_input_stamp),
                }
            }
            #[cfg(not(test))]
            {
                (probed.hands, probed.last_input_stamp)
            }
        };
        hands.unrestricted = self.setting.unrestricted;
        hands.interrupted = hands.interrupted || self.interrupted;
        (hands, stamp)
    }

    pub(super) fn peer_label(owner: &Owner) -> String {
        format!("display-{}", owner.display)
    }

    pub(super) fn queue_summary(&self, now: u64) -> Vec<Value> {
        self.queue
            .entries(now, Self::peer_label)
            .into_iter()
            .map(|entry| entry.to_json())
            .collect()
    }
}

/// RAII guard that pauses the cursor guard for the duration of a foreground loan
/// and guarantees queue loan completion + grant-end acknowledgement on exit.
struct ActiveLoanGuard<'a> {
    core: &'a WindowsCore,
    request_id: RequestId,
}

impl<'a> ActiveLoanGuard<'a> {
    fn enter(core: &'a WindowsCore, request_id: RequestId) -> Self {
        core.backend.set_cursor_guard_loan(true);
        Self { core, request_id }
    }
}

fn reconcile_queue(qs: &mut InputQueueState, now: u64) {
    let _ = qs.queue.tick(now);
    if let Some(end) = qs.queue.pending_end()
        && qs.queue.active().is_none()
    {
        let _ = qs.queue.acknowledge_end(end.id);
    }
}

fn operation_base(operation: &str) -> &str {
    operation
        .rsplit_once('#')
        .map_or(operation, |(base, _)| base)
}

pub(super) fn unregister_queue_display_locked(
    queue_state: &Mutex<InputQueueState>,
    display_id: u64,
) {
    let mut qs = queue_state.lock();
    let now = qs.now_ms();
    qs.queue.end_display(to_model_display_id(display_id), now);
    reconcile_queue(&mut qs, now);
}

impl Drop for ActiveLoanGuard<'_> {
    fn drop(&mut self) {
        self.core.backend.set_cursor_guard_loan(false);
        let mut qs = self.core.queue_state.lock();
        let now = qs.now_ms();
        let had_mode_grant = qs.queue.mode_grant().is_some();
        qs.queue.finish(self.request_id, now);
        if had_mode_grant
            && qs
                .queue
                .request(self.request_id)
                .is_some_and(|r| r.status == Status::Completed)
        {
            qs.interrupted = false;
        }
        reconcile_queue(&mut qs, now);
    }
}

fn to_model_display_id(display_id: u64) -> DisplayId {
    u32::try_from(display_id).unwrap_or(u32::MAX)
}

impl WindowsCore {
    /// Register a loopback CDP debugging port (`127.0.0.1:<port>`) for a specific window HWND.
    pub fn register_cdp_window_port(&self, hwnd: u64, port: u16) -> Result<(), CoreError> {
        if port == 0 {
            return Err(CoreError::invalid("CDP port must be non-zero"));
        }
        self.queue_state.lock().cdp_hwnd_ports.insert(hwnd, port);
        Ok(())
    }

    /// Register a loopback CDP debugging port (`127.0.0.1:<port>`) for a Chromium/Electron PID.
    pub fn register_cdp_pid_port(&self, pid: u32, port: u16) -> Result<(), CoreError> {
        if port == 0 {
            return Err(CoreError::invalid("CDP port must be non-zero"));
        }
        self.queue_state.lock().cdp_pid_ports.insert(pid, port);
        Ok(())
    }

    /// Remove any registered CDP port binding for `hwnd`.
    pub fn unregister_cdp_window_port(&self, hwnd: u64) {
        self.queue_state.lock().cdp_hwnd_ports.remove(&hwnd);
    }

    pub(super) fn lookup_cdp_port(&self, hwnd: u64, pid: u32) -> Option<u16> {
        let qs = self.queue_state.lock();
        qs.cdp_hwnd_ports
            .get(&hwnd)
            .copied()
            .or_else(|| qs.cdp_pid_ports.get(&pid).copied())
    }

    /// Approve currently waiting Input Queue requests (called from the user approval UI).
    pub fn allow_input_queue(&self, approval: u64) -> bool {
        let unrestricted = self.queue_state.lock().setting.unrestricted;
        let probed = self.backend.probe_user_hands(unrestricted);
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        let allowed = qs.queue.allow_matching(approval, now, |_| true);
        if allowed {
            let (hands, stamp) = qs.effective_hands(probed);
            qs.last_observed_input_stamp = stamp;
            qs.last_observed_idle_ms = Some(hands.idle_ms);
        }
        reconcile_queue(&mut qs, now);
        allowed
    }

    /// Current Input Queue approval revision (carried by user approval UI cards).
    pub fn input_queue_approval(&self) -> u64 {
        self.queue_state.lock().queue.approval()
    }

    /// Notify the Input Queue of physical user input, revoking any open grant.
    pub fn notify_user_input(&self) {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        if qs.queue.mode_grant().is_some() {
            qs.interrupted = true;
        }
        qs.queue.user_input();
        reconcile_queue(&mut qs, now);
    }

    /// Stop Autonomy Mode (resets to Ask, persists sealed state, and ends any open grant).
    pub fn stop_autonomy(&self) {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        qs.setting.stop();
        qs.queue.stop();
        self.store.put_sealed(&qs.setting, self.sealer.as_ref());
        reconcile_queue(&mut qs, now);
    }

    /// Update the user's Autonomy Mode from the desktop UI and seal it to the store.
    pub fn set_autonomy_mode(&self, mode: Mode) -> Result<Mode, CoreError> {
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
        if mode == Mode::Ask {
            qs.queue.stop();
        }
        reconcile_queue(&mut qs, now);
        Ok(qs.setting.mode())
    }

    /// Decline currently waiting Input Queue requests matching `approval` from the UI.
    pub fn decline_input_queue(&self, approval: u64) -> bool {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        let before = qs.queue.approval();
        qs.queue.decline_matching(approval, now, |_| true);
        reconcile_queue(&mut qs, now);
        qs.queue.approval() != before
    }

    /// Snapshot Input Queue state and pending user approval items for the desktop UI.
    pub(super) fn queue_ui_snapshot(&self) -> QueueUiSnapshot {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        let pending = qs
            .queue
            .waiting()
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

    #[cfg(test)]
    pub(crate) fn set_autonomy_for_test(&self, setting: Setting, hands: Hands) {
        let mut qs = self.queue_state.lock();
        let mut merged_hands = hands;
        merged_hands.unrestricted = setting.unrestricted;
        qs.setting = setting;
        qs.test_hands = Some(merged_hands);
        qs.interrupted = merged_hands.interrupted;
    }

    #[cfg(test)]
    pub(crate) fn set_autonomy_mode_only_for_test(&self, setting: Setting) {
        let mut qs = self.queue_state.lock();
        qs.setting = setting;
        qs.test_hands = None;
    }

    #[cfg(test)]
    pub(crate) fn advance_queue_clock_for_test(&self, delta_ms: u64) {
        let mut qs = self.queue_state.lock();
        qs.clock_offset_ms = qs.clock_offset_ms.saturating_add(delta_ms);
    }

    pub(super) fn register_queue_display(&self, managed: &ManagedDisplay) {
        let mut qs = self.queue_state.lock();
        let _ = qs.queue.register(
            managed.session_key.clone(),
            managed.owner_connection,
            to_model_display_id(managed.display_id),
        );
    }

    pub(super) fn unregister_queue_display(&self, display_id: u64) {
        unregister_queue_display_locked(&self.queue_state, display_id);
    }

    pub(super) fn disconnect_queue_connection(&self, connection: u64) {
        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        qs.queue.disconnect(connection, now);
        reconcile_queue(&mut qs, now);
    }

    /// Rebuild and push the `WH_MOUSE_LL` cursor guard display layout from CCD + registry.
    pub(super) fn refresh_cursor_guard(&self) {
        let agent_targets: HashSet<(crate::win::sudovda::AdapterLuid, u32)> = self
            .registry
            .lock()
            .displays
            .values()
            .map(|d| (d.adapter_luid, d.target_id))
            .collect();
        let Ok(active) = self.backend.query_active_displays() else {
            return;
        };
        let layout = build_guard_layout(&active, &agent_targets, &HashSet::new());
        self.backend.update_cursor_guard(layout);
    }

    /// Enforce Windows UIPI elevation boundaries and evaluate Protected App policy.
    pub(super) fn check_target_policy(&self, pid: u32) -> Result<TargetPolicy, CoreError> {
        let elevated = self
            .backend
            .is_process_elevated(pid)
            .map_err(|e| CoreError::failed(format!("failed to inspect target privilege: {e}")))?;
        if elevated {
            return Err(CoreError::forbidden(
                "target window runs elevated (UIPI blocks non-elevated input and UI Automation); use request_help to ask the user",
            ));
        }
        let image = self.backend.process_image_name(pid);
        let qs = self.queue_state.lock();
        let protected = match image.as_deref() {
            Some(name) if !name.trim().is_empty() => {
                is_protected_process_name(name, &qs.setting.protected)
            }
            // Fail closed when target process identity cannot be resolved.
            _ => true,
        };
        Ok(TargetPolicy {
            protected,
            unrestricted: qs.setting.unrestricted,
        })
    }

    /// Acquire a single-operation foreground `SendInput` loan permit through the
    /// Input Queue and Autonomy Mode, pause the cursor guard, run `op`, and restore
    /// everything via RAII.
    #[expect(
        clippy::too_many_arguments,
        reason = "explicit authorization parameters for foreground loan requests"
    )]
    pub(super) fn with_foreground_loan<T>(
        &self,
        managed: &ManagedDisplay,
        target_pid: u32,
        extra_target_pid: Option<u32>,
        operation: &str,
        reason: String,
        purpose: Option<&str>,
        expect_seconds: Option<u64>,
        op: impl FnOnce(&LoanPermit) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let mut policy = self.check_target_policy(target_pid)?;
        if let Some(other_pid) = extra_target_pid
            && other_pid != target_pid
        {
            let other = self.check_target_policy(other_pid)?;
            policy.protected |= other.protected;
        }
        let op_key = match extra_target_pid.filter(|&p| p != target_pid) {
            Some(other) => format!("pid:{target_pid}+{other}:{operation}"),
            None => format!("pid:{target_pid}:{operation}"),
        };
        let request_id =
            self.admit_foreground_loan(managed, policy, &op_key, reason, purpose, expect_seconds)?;
        let _loan_guard = ActiveLoanGuard::enter(self, request_id);
        let permit = LoanPermit::new_authorized(request_id);
        op(&permit)
    }

    fn admit_foreground_loan(
        &self,
        managed: &ManagedDisplay,
        policy: TargetPolicy,
        op_key: &str,
        reason: String,
        purpose: Option<&str>,
        expect_seconds: Option<u64>,
    ) -> Result<RequestId, CoreError> {
        let ask_only = policy.blocks_background();
        let display = to_model_display_id(managed.display_id);
        let unrestricted = self.queue_state.lock().setting.unrestricted;
        let probed = self.backend.probe_user_hands(unrestricted);

        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);

        let (mut hands, stamp) = qs.effective_hands(probed);
        let new_input = match (qs.last_observed_input_stamp, stamp) {
            (Some(prev), Some(curr)) => prev != curr,
            // Fail closed if OS timestamp probing stops working while a grant is open.
            (Some(_), None) => true,
            _ => qs
                .last_observed_idle_ms
                .is_some_and(|prev| hands.idle_ms < prev),
        };
        let physical_activity = hands.button_down
            || hands.key_down
            || hands.composing
            || hands.locked
            || (!hands.unrestricted && (hands.secure_input || hands.system_prompt))
            || new_input;
        qs.last_observed_input_stamp = stamp;
        qs.last_observed_idle_ms = Some(hands.idle_ms);
        if physical_activity && qs.queue.grant().is_some() {
            if qs.queue.mode_grant().is_some() {
                qs.interrupted = true;
                hands.interrupted = true;
            }
            qs.queue.user_input();
            reconcile_queue(&mut qs, now);
        }

        let owner = qs
            .queue
            .owner(display)
            .cloned()
            .or_else(|| {
                qs.queue.register(
                    managed.session_key.clone(),
                    managed.owner_connection,
                    display,
                )
            })
            .ok_or_else(|| CoreError::failed("display is no longer registered in input queue"))?;

        // Reuse an existing waiting request only when owner, `ask_only`, and exact
        // target-bound operation key match so an approved protected action can never
        // authorize a different operation or target.
        let existing_id = qs
            .queue
            .waiting()
            .find(|r| {
                r.owner == owner && r.ask_only == ask_only && operation_base(&r.operation) == op_key
            })
            .map(|r| r.id);
        let req_id = if let Some(id) = existing_id {
            id
        } else {
            qs.next_op_seq = qs.next_op_seq.wrapping_add(1);
            let token = format!("{op_key}#{}", qs.next_op_seq);
            let id = qs
                .queue
                .enqueue_for(owner.clone(), token, reason, ask_only, now)
                .map_err(map_enqueue_error)?;
            reconcile_queue(&mut qs, now);
            id
        };
        qs.queue.set_intent(req_id, &owner, purpose, expect_seconds);

        let subject = Subject {
            protected: policy.protected,
            ..Subject::default()
        };
        let decision = autonomy::decide(qs.setting.mode(), Crossing::RealInput, subject, &hands);

        if qs.queue.mode_grant().is_some() && decision != Decision::Go {
            qs.queue.user_input();
            reconcile_queue(&mut qs, now);
        }
        if qs.queue.grant().is_none() && !ask_only && decision == Decision::Go {
            let mode = qs.setting.mode();
            let _ = qs.queue.open_by_mode(mode, now);
        }

        // Only call `start` when our own request is the next covered FIFO
        // candidate; never pop and orphan another peer's queued request.
        let next_covered_id = qs
            .queue
            .waiting()
            .find(|r| qs.queue.grant_covers(r))
            .map(|r| r.id);
        let started = if qs.queue.ready() && next_covered_id == Some(req_id) {
            qs.queue.start(now)
        } else {
            None
        };

        if started == Some(req_id) && qs.queue.may_send(req_id, &owner) {
            Ok(req_id)
        } else {
            let waiting_on = match decision {
                Decision::AskPath => "userApproval",
                Decision::WaitHands(busy) => busy.waiting_on(),
                Decision::WaitWindow => "windowInUse",
                Decision::Go => "queue",
            };
            let summary = qs.queue_summary(now);
            let msg = if ask_only {
                format!(
                    "foreground input on a Protected App requires user approval (requestId {req_id}); call input_queue status/wait or ask the user to allow"
                )
            } else if qs.setting.mode() == Mode::Ask {
                format!(
                    "foreground input requires user approval in Ask mode (requestId {req_id}); call input_queue status/wait"
                )
            } else {
                format!(
                    "foreground input queued while {waiting_on} (requestId {req_id}); call input_queue status/wait"
                )
            };
            Err(CoreError::input_pending(req_id, waiting_on, msg, summary))
        }
    }

    pub(super) fn handle_input_queue(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: InputQueueRequest = parse_request(params)?;
        let managed = self.owned_display(connection, req.display_id)?;
        let display = to_model_display_id(managed.display_id);
        let req_id_opt = match req.request_id {
            Some(v) if v >= 1 => Some(u64::try_from(v).unwrap_or(0)),
            Some(_) => return Err(CoreError::invalid("requestId must be positive")),
            None => None,
        };
        let action = Action::parse(&req.action, req_id_opt).map_err(CoreError::invalid)?;

        let mut qs = self.queue_state.lock();
        let now = qs.now_ms();
        reconcile_queue(&mut qs, now);
        let owner = qs
            .queue
            .owner(display)
            .cloned()
            .or_else(|| {
                qs.queue.register(
                    managed.session_key.clone(),
                    managed.owner_connection,
                    display,
                )
            })
            .ok_or_else(|| CoreError::failed("display is not registered in input queue"))?;

        let mut out = Map::new();
        out.insert("displayId".into(), json!(managed.display_id));
        out.insert("mode".into(), json!(qs.setting.mode().as_str()));

        match action {
            Action::Request => {
                let operation = req.operation.unwrap_or_default();
                let reason = req.reason.unwrap_or_default();
                let id = qs
                    .queue
                    .enqueue_for(owner.clone(), operation, reason, false, now)
                    .map_err(map_enqueue_error)?;
                reconcile_queue(&mut qs, now);
                qs.queue
                    .set_intent(id, &owner, req.purpose.as_deref(), req.expect_seconds);
                out.insert("requestId".into(), json!(id));
                out.insert("status".into(), json!("queued"));
            }
            Action::Status(status_id) => {
                if let Some(id) = status_id {
                    let item = qs
                        .queue
                        .request(id)
                        .filter(|r| r.owner.connection == connection)
                        .ok_or_else(|| CoreError::not_found(format!("request {id} not found")))?;
                    out.insert("requestId".into(), json!(item.id));
                    out.insert("status".into(), json!(status_label(item.status)));
                    out.insert("askOnly".into(), json!(item.ask_only));
                } else {
                    out.insert("grantOpen".into(), json!(qs.queue.grant().is_some()));
                    out.insert("approval".into(), json!(qs.queue.approval()));
                }
            }
            Action::Wait(id) => {
                let next_covered_id = qs
                    .queue
                    .waiting()
                    .find(|r| qs.queue.grant_covers(r))
                    .map(|r| r.id);
                let item = qs
                    .queue
                    .request(id)
                    .filter(|r| r.owner.connection == connection)
                    .ok_or_else(|| CoreError::not_found(format!("request {id} not found")))?;
                let ready = qs.queue.ready()
                    && qs.queue.grant_covers(item)
                    && next_covered_id == Some(item.id);
                out.insert("requestId".into(), json!(item.id));
                out.insert("status".into(), json!(status_label(item.status)));
                out.insert("ready".into(), json!(ready));
            }
            Action::Withdraw(id) => {
                if !qs.queue.withdraw(id, &owner, now) {
                    return Err(CoreError::not_found(format!(
                        "request {id} is not active or does not belong to this display"
                    )));
                }
                reconcile_queue(&mut qs, now);
                out.insert("requestId".into(), json!(id));
                out.insert("withdrawn".into(), json!(true));
            }
            Action::Defer(id) => {
                let after = req
                    .after
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| CoreError::invalid("defer requires after peer label"))?;
                let target = after.clone();
                let deferred = qs.queue.defer_after(id, &owner, after, |other| {
                    InputQueueState::peer_label(other) == target
                });
                out.insert("requestId".into(), json!(id));
                out.insert("deferred".into(), json!(deferred));
            }
            Action::Done => {
                qs.queue.done(&owner, now);
                reconcile_queue(&mut qs, now);
                out.insert("done".into(), json!(true));
            }
        }

        out.insert("queue".into(), Value::Array(qs.queue_summary(now)));
        Ok(out)
    }
}

fn map_enqueue_error(err: EnqueueError) -> CoreError {
    match err {
        EnqueueError::Closed => CoreError::failed("display is no longer open in input queue"),
        EnqueueError::Invalid => {
            CoreError::invalid("input queue operation and reason are required")
        }
        EnqueueError::SessionFull => {
            CoreError::failed("session input queue is full; withdraw or finish old requests")
        }
        EnqueueError::Full => CoreError::failed("input queue is full"),
    }
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Queued => "queued",
        Status::Running => "running",
        Status::Stopping(_) => "stopping",
        Status::Stopped(_) => "stopped",
        Status::Completed => "completed",
        Status::Declined => "declined",
    }
}
