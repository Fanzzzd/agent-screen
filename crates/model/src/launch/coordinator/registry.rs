use super::{
    BeginError, FailureKind, KEEP, LateWindowProbe, LateWindowRejection, LateWindowVerdict,
    LaunchId, LaunchMode, LaunchOutcome, LaunchPhase, LaunchRequest, LaunchSpec,
    LaunchTransitionError, LaunchedKind, PendingReason, ProcessIdentity, TimeoutStage,
    UnsupportedReason, UserIntervention, normalize_slot_key,
};
use crate::model::{DisplayId, WindowId};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};

/// Unified launch coordinator registry.
///
/// Active requests (`InFlight` RPCs and `RequestedPending` late-window watches)
/// live in an unbounded `active` map so they are never evicted by settled
/// history churn. Settled requests live in `settled`, bounded at [`KEEP`].
/// Execution-slot ownership (`executing` / `slot_owners`) is tracked separately
/// from outcome settlement so an interrupted launch never releases its bundle
/// slot while its async task is still unwinding.
#[derive(Clone, Debug, Default)]
pub struct LaunchCoordinator {
    next_id: u64,
    active: BTreeMap<LaunchId, LaunchRequest>,
    executing: BTreeSet<LaunchId>,
    slot_owners: BTreeMap<String, LaunchId>,
    settled_order: VecDeque<LaunchId>,
    settled: BTreeMap<LaunchId, LaunchRequest>,
}

impl LaunchCoordinator {
    pub const fn new() -> Self {
        Self {
            next_id: 0,
            active: BTreeMap::new(),
            executing: BTreeSet::new(),
            slot_owners: BTreeMap::new(),
            settled_order: VecDeque::new(),
            settled: BTreeMap::new(),
        }
    }

    /// Register a new active launch request and claim its bundle slot (when
    /// `spec.app.path` is present). Fails with [`BeginError::SlotBusy`] if
    /// another executing launch currently holds the same bundle slot.
    pub fn try_begin(&mut self, spec: LaunchSpec, now_ms: u64) -> Result<LaunchId, BeginError> {
        self.expire_pending(now_ms);
        self.trim_settled(now_ms);
        let slot_key = spec
            .app
            .path
            .as_deref()
            .map(normalize_slot_key)
            .filter(|k| !k.is_empty());
        if let Some(key) = &slot_key
            && let Some(&holder) = self.slot_owners.get(key)
        {
            let display_id = self.get(holder).map_or(spec.display_id, |r| r.display_id);
            return Err(BeginError::SlotBusy { holder, display_id });
        }
        self.next_id += 1;
        let id = LaunchId(self.next_id);
        let req = LaunchRequest::new(id, spec, now_ms);
        if let Some(key) = &req.slot_key {
            self.slot_owners.insert(key.clone(), id);
        }
        self.executing.insert(id);
        self.active.insert(id, req);
        Ok(id)
    }

    /// Release the execution and bundle-serialization slot held by `id` once
    /// its async launch task has finished or dropped.
    pub fn release_execution_slot(&mut self, id: LaunchId) {
        self.executing.remove(&id);
        self.release_slot_for(id);
    }

    pub fn is_executing(&self, id: LaunchId) -> bool {
        self.executing.contains(&id)
    }

    /// Record an already-terminal launch attempt (e.g. slot wait timed out or
    /// unsupported display kind) directly in bounded settled history without
    /// acquiring or disturbing any active bundle slot.
    pub fn record_terminal(
        &mut self,
        spec: LaunchSpec,
        outcome: LaunchOutcome,
        now_ms: u64,
    ) -> LaunchId {
        self.next_id += 1;
        let id = LaunchId(self.next_id);
        let mut req = LaunchRequest::new(id, spec, now_ms);
        req.phase = LaunchPhase::Outcome(outcome);
        req.settled_at_ms = Some(now_ms);
        self.insert_settled(id, req, now_ms);
        id
    }

    pub fn get(&self, id: LaunchId) -> Option<&LaunchRequest> {
        self.active.get(&id).or_else(|| self.settled.get(&id))
    }

    pub fn active_len(&self) -> usize {
        self.active.len()
    }

    pub fn settled_len(&self) -> usize {
        self.settled.len()
    }

    pub fn len(&self) -> usize {
        self.active.len() + self.settled.len()
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty() && self.settled.is_empty()
    }

    /// True while at least one launch RPC execution currently holds a launch
    /// ticket (including an interrupted launch still unwinding before dropping).
    pub fn has_in_flight(&self) -> bool {
        !self.executing.is_empty()
    }

    /// True while an in-flight launch RPC holds the bundle slot for `path`.
    pub fn has_in_flight_for_path(&self, path: &str) -> bool {
        let key = normalize_slot_key(path);
        self.slot_owners.contains_key(&key)
    }

    /// True while an active `RequestedPending` document watch already tracks
    /// `(pid, document)` and has not been revoked or expired at `now_ms`.
    pub fn is_watching_document(&self, pid: i32, document: &str, now_ms: u64) -> bool {
        self.active.values().any(|req| {
            req.is_watching_document(pid, document)
                && req
                    .late_window_deadline_ms
                    .is_some_and(|deadline| now_ms <= deadline)
        })
    }

    pub fn user_intervention(&self, id: LaunchId) -> Option<UserIntervention> {
        self.get(id).and_then(LaunchRequest::user_intervention)
    }

    pub fn bind_process(
        &mut self,
        id: LaunchId,
        pid: i32,
        bundle_id: Option<String>,
        was_running: bool,
        mode: LaunchMode,
    ) -> Result<(), LaunchTransitionError> {
        let req = self.active_mut(id)?;
        req.bind_process(pid, bundle_id, was_running, mode)
    }

    pub fn bind_process_identity(
        &mut self,
        id: LaunchId,
        identity: ProcessIdentity,
    ) -> Result<(), LaunchTransitionError> {
        let req = self.active_mut(id)?;
        req.bind_process_identity(identity)
    }

    pub fn bind_process_checked(
        &mut self,
        id: LaunchId,
        pid: i32,
        bundle_id: Option<String>,
        live_identity: Option<ProcessIdentity>,
        was_running: bool,
        mode: LaunchMode,
    ) -> Result<(), LaunchTransitionError> {
        let req = self.active_mut(id)?;
        req.bind_process_checked(pid, bundle_id, live_identity, was_running, mode)
    }

    pub fn bind_document(
        &mut self,
        id: LaunchId,
        document: Option<String>,
    ) -> Result<(), LaunchTransitionError> {
        let req = self.active_mut(id)?;
        req.bind_document(document);
        Ok(())
    }

    pub fn reset_for_shared_retry(&mut self, id: LaunchId) -> Result<(), LaunchTransitionError> {
        let req = self.active_mut(id)?;
        req.reset_for_shared_retry()
    }

    pub fn extend_late_window_deadline(
        &mut self,
        id: LaunchId,
        deadline_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        if let Some(req) = self.active.get_mut(&id) {
            req.extend_late_window_deadline(deadline_ms);
            return Ok(());
        }
        if let Some(req) = self.settled.get_mut(&id) {
            if req.late_window_revoked.is_none() {
                req.extend_late_window_deadline(deadline_ms);
            }
            return Ok(());
        }
        Err(LaunchTransitionError::UnknownRequest { id })
    }

    pub fn finish_launched(
        &mut self,
        id: LaunchId,
        kind: LaunchedKind,
        window_id: Option<WindowId>,
        pid: Option<i32>,
        late_window_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.transition(id, |req| {
            req.finish_launched(kind, window_id, pid, late_window_deadline_ms, now_ms)
        })
    }

    pub fn finish_unsupported(
        &mut self,
        id: LaunchId,
        reason: UnsupportedReason,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.transition(id, |req| req.finish_unsupported(reason, now_ms))
    }

    pub fn finish_pending(
        &mut self,
        id: LaunchId,
        reason: PendingReason,
        late_window_deadline_ms: Option<u64>,
        max_windows: Option<usize>,
    ) -> Result<(), LaunchTransitionError> {
        self.transition(id, |req| {
            req.finish_pending(reason, late_window_deadline_ms, max_windows)
        })
    }

    pub fn finish_timed_out(
        &mut self,
        id: LaunchId,
        stage: TimeoutStage,
        late_window_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.transition(id, |req| {
            req.finish_timed_out(stage, late_window_deadline_ms, now_ms)
        })
    }

    pub fn finish_user_intervened(
        &mut self,
        id: LaunchId,
        intervention: UserIntervention,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.transition(id, |req| req.finish_user_intervened(intervention, now_ms))
    }

    pub fn finish_failed(
        &mut self,
        id: LaunchId,
        kind: FailureKind,
        reason: impl Into<String>,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        let reason = reason.into();
        self.transition(id, |req| req.finish_failed(kind, reason, now_ms))
    }

    /// Record that late window `window_id` was placed for `id`. Moves an active
    /// `RequestedPending` request to `Launched { late_adopted: true }` in
    /// `settled`, or appends `window_id` to an already-settled eligible request.
    pub fn confirm_late_window(
        &mut self,
        id: LaunchId,
        window_id: WindowId,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        if let Some(req) = self.active.get_mut(&id) {
            req.record_late_window(window_id, now_ms)?;
            let settled = req.is_settled();
            if settled && let Some(done) = self.active.remove(&id) {
                self.insert_settled(id, done, now_ms);
            }
            return Ok(());
        }
        if let Some(req) = self.settled.get_mut(&id) {
            req.record_late_window(window_id, now_ms)?;
            return Ok(());
        }
        Err(LaunchTransitionError::UnknownRequest { id })
    }

    /// Expire a single active `RequestedPending` request as `TimedOut`.
    pub fn expire_pending_request(&mut self, id: LaunchId, now_ms: u64) -> bool {
        let is_pending = self
            .active
            .get(&id)
            .is_some_and(LaunchRequest::is_awaiting_late_window);
        if !is_pending {
            return false;
        }
        self.finish_timed_out(id, TimeoutStage::LateWindowExpired, None, now_ms)
            .is_ok()
    }

    /// Expire all active `RequestedPending` requests whose late-window deadline
    /// has passed at `now_ms`.
    pub fn expire_pending(&mut self, now_ms: u64) -> Vec<LaunchId> {
        let expired: Vec<LaunchId> = self
            .active
            .iter()
            .filter_map(|(&id, req)| {
                (req.is_awaiting_late_window()
                    && req
                        .late_window_deadline_ms
                        .is_some_and(|deadline| now_ms > deadline))
                .then_some(id)
            })
            .collect();
        for &id in &expired {
            let _ = self
                .finish_timed_out(id, TimeoutStage::LateWindowExpired, None, now_ms)
                .ok();
        }
        expired
    }

    /// Mark one request as interrupted by user intervention (transitioning
    /// active/pending requests to `UserIntervened` and revoking late-window
    /// eligibility on already-settled requests).
    pub fn note_user_intervened(
        &mut self,
        id: LaunchId,
        intervention: UserIntervention,
        now_ms: u64,
    ) -> bool {
        if let Some(req) = self.active.get_mut(&id) {
            let changed = req.apply_user_intervention(intervention, now_ms);
            let settled = req.is_settled();
            if settled && let Some(done) = self.active.remove(&id) {
                self.insert_settled(id, done, now_ms);
            }
            return changed;
        }
        if let Some(req) = self.settled.get_mut(&id) {
            return req.apply_user_intervention(intervention, now_ms);
        }
        false
    }

    /// Propagate a display-wide user intervention (Takeover or `ClosedByUser`)
    /// across every active and settled request for `(display_id, lifetime)`.
    pub fn note_user_intervened_display(
        &mut self,
        display_id: DisplayId,
        display_lifetime: u64,
        intervention: UserIntervention,
        now_ms: u64,
    ) -> usize {
        self.apply_to_matching(
            |req| req.display_id == display_id && req.display_lifetime == display_lifetime,
            |req| req.apply_user_intervention(intervention, now_ms),
        )
    }

    /// Propagate a per-app user intervention (e.g. Take Back of a window of
    /// `pid`) across every active and settled request for
    /// `(display_id, lifetime, pid)`.
    pub fn note_user_intervened_app(
        &mut self,
        display_id: DisplayId,
        display_lifetime: u64,
        pid: i32,
        intervention: UserIntervention,
        now_ms: u64,
    ) -> usize {
        self.apply_to_matching(
            |req| {
                req.display_id == display_id
                    && req.display_lifetime == display_lifetime
                    && req.app.pid == Some(pid)
            },
            |req| req.apply_user_intervention(intervention, now_ms),
        )
    }

    /// Propagate display end across every active and settled request for
    /// `(display_id, display_lifetime)`.
    pub fn note_display_ended(
        &mut self,
        display_id: DisplayId,
        display_lifetime: u64,
        now_ms: u64,
    ) -> usize {
        self.apply_to_matching(
            |req| req.display_id == display_id && req.display_lifetime == display_lifetime,
            |req| req.apply_display_ended(now_ms),
        )
    }

    /// App `pid`, which display `from` started cold, is display `to`'s now
    /// (#702): the watches for its late windows go on there until the same
    /// deadline, and end when `to` does. Each display comes with its
    /// lifetime. Returns their launches. One still in flight keeps the
    /// display it was asked for, as does a watch for one document.
    pub fn hand_on_cold_starts(
        &mut self,
        pid: i32,
        from: (DisplayId, u64),
        to: (DisplayId, u64),
    ) -> Vec<LaunchId> {
        self.active
            .iter_mut()
            .chain(self.settled.iter_mut())
            .filter(|(_, req)| {
                (req.display_id, req.display_lifetime) == from && req.watches_cold_start_of(pid)
            })
            .map(|(&id, req)| {
                (req.display_id, req.display_lifetime) = to;
                id
            })
            .collect()
    }

    /// Evaluate a late-arriving window directly against a specific launch ticket.
    pub fn evaluate_late_window(&self, id: LaunchId, probe: &LateWindowProbe) -> LateWindowVerdict {
        match self.get(id) {
            Some(req) => req.evaluate_late_window(probe),
            None => LateWindowVerdict::Reject(LateWindowRejection::NoMatchingRequest),
        }
    }

    /// Query active and bounded settled requests for `(probe.display_id,
    /// probe.pid)` newest-first and decide whether `probe` may be adopted under
    /// ADR 0007 rules.
    ///
    /// A newer `UserIntervened` request on the same display lifetime blocks
    /// falling back to any older request for the same app on that display.
    pub fn correlate_late_window(&self, probe: &LateWindowProbe) -> LateWindowVerdict {
        let mut candidates: Vec<&LaunchRequest> = self
            .active
            .values()
            .chain(self.settled.values())
            .filter(|req| req.display_id == probe.display_id && req.app.pid == Some(probe.pid))
            .collect();
        if candidates.is_empty() {
            return LateWindowVerdict::Reject(LateWindowRejection::NoMatchingRequest);
        }
        candidates.sort_by_key(|a| core::cmp::Reverse(a.id));

        let mut best_rejection: Option<LateWindowRejection> = None;
        let mut same_lifetime_rejection: Option<LateWindowRejection> = None;
        for req in candidates {
            let verdict = req.evaluate_late_window(probe);
            match verdict {
                LateWindowVerdict::Accept { .. } => return verdict,
                LateWindowVerdict::Reject(reason) => {
                    if req.display_lifetime == probe.display_lifetime {
                        if matches!(reason, LateWindowRejection::UserIntervened(_)) {
                            return LateWindowVerdict::Reject(reason);
                        }
                        if same_lifetime_rejection.is_none() {
                            same_lifetime_rejection = Some(reason);
                        }
                    } else if best_rejection.is_none() {
                        best_rejection = Some(reason);
                    }
                }
            }
        }
        LateWindowVerdict::Reject(
            same_lifetime_rejection
                .or(best_rejection)
                .unwrap_or(LateWindowRejection::NoMatchingRequest),
        )
    }

    /// Snapshot the most recent launch requests (active and settled) for
    /// `display_id` in newest-first order.
    pub fn recent_for_display(&self, display_id: DisplayId, limit: usize) -> Vec<&LaunchRequest> {
        let mut list: Vec<&LaunchRequest> = self
            .active
            .values()
            .chain(self.settled.values())
            .filter(|req| req.display_id == display_id)
            .collect();
        list.sort_by_key(|a| core::cmp::Reverse(a.id));
        list.truncate(limit);
        list
    }

    fn active_mut(&mut self, id: LaunchId) -> Result<&mut LaunchRequest, LaunchTransitionError> {
        if let Some(req) = self.active.get_mut(&id) {
            return Ok(req);
        }
        if let Some(req) = self.settled.get(&id)
            && let Some(kind) = req.outcome_kind()
        {
            return Err(LaunchTransitionError::AlreadyTerminal { id, current: kind });
        }
        Err(LaunchTransitionError::UnknownRequest { id })
    }

    fn transition(
        &mut self,
        id: LaunchId,
        f: impl FnOnce(&mut LaunchRequest) -> Result<(), LaunchTransitionError>,
    ) -> Result<(), LaunchTransitionError> {
        if let Some(req) = self.active.get_mut(&id) {
            f(req)?;
            let settled = req.is_settled();
            if settled && let Some(done) = self.active.remove(&id) {
                let ts = done.settled_at_ms.unwrap_or(done.started_at_ms);
                self.insert_settled(id, done, ts);
            }
            return Ok(());
        }
        if let Some(req) = self.settled.get(&id)
            && let Some(kind) = req.outcome_kind()
        {
            return Err(LaunchTransitionError::AlreadyTerminal { id, current: kind });
        }
        Err(LaunchTransitionError::UnknownRequest { id })
    }

    fn apply_to_matching(
        &mut self,
        predicate: impl Fn(&LaunchRequest) -> bool,
        mut apply: impl FnMut(&mut LaunchRequest) -> bool,
    ) -> usize {
        let mut count = 0;
        let active_ids: Vec<LaunchId> = self
            .active
            .iter()
            .filter_map(|(&id, req)| predicate(req).then_some(id))
            .collect();
        for id in active_ids {
            if let Some(req) = self.active.get_mut(&id) {
                if apply(req) {
                    count += 1;
                }
                let settled = req.is_settled();
                if settled && let Some(done) = self.active.remove(&id) {
                    let ts = done.settled_at_ms.unwrap_or(done.started_at_ms);
                    self.insert_settled(id, done, ts);
                }
            }
        }
        for req in self.settled.values_mut() {
            if predicate(req) && apply(req) {
                count += 1;
            }
        }
        count
    }

    fn release_slot_for(&mut self, id: LaunchId) {
        self.slot_owners.retain(|_, holder| *holder != id);
    }

    fn insert_settled(&mut self, id: LaunchId, req: LaunchRequest, now_ms: u64) {
        self.settled.insert(id, req);
        self.settled_order.push_back(id);
        self.trim_settled(now_ms);
    }

    /// Evict only expired/finished settled entries beyond [`KEEP`], never
    /// evicting a settled request whose late-window / cold-start watch is still
    /// live or whose execution slot is still held.
    fn trim_settled(&mut self, now_ms: u64) {
        while self.settled.len() > KEEP {
            let victim = self.settled_order.iter().position(|id| {
                !self.executing.contains(id)
                    && self
                        .settled
                        .get(id)
                        .is_none_or(|req| !req.has_live_late_watch(now_ms))
            });
            let Some(idx) = victim else {
                break;
            };
            if let Some(evicted) = self.settled_order.remove(idx) {
                self.settled.remove(&evicted);
            }
        }
    }
}
