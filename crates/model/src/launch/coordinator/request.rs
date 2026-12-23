use super::{
    FailureKind, LateWindowProbe, LateWindowRejection, LateWindowRevocation, LateWindowVerdict,
    LaunchApp, LaunchId, LaunchMode, LaunchOutcome, LaunchOutcomeKind, LaunchPhase, LaunchSpec,
    LaunchTransitionError, LaunchedKind, PendingReason, ProcessIdentity, TimeoutStage,
    UnsupportedReason, UserIntervention, normalize_slot_key,
};
use crate::model::{DisplayId, WindowId};
use crate::new_window::{Owner, Seen};
#[cfg(not(test))]
use crate::prelude::*;

/// Explicit ownership and lifecycle record for one app-launch attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub id: LaunchId,
    pub display_id: DisplayId,
    pub display_lifetime: u64,
    pub session_key: Option<String>,
    pub app: LaunchApp,
    /// Captured live OS process identity (start time, pid version, bundle id)
    /// bound to this launch so PID reuse cannot authorize an unrelated app.
    pub process_identity: Option<ProcessIdentity>,
    pub slot_key: Option<String>,
    pub target: Option<String>,
    pub document: Option<String>,
    pub mode: LaunchMode,
    pub requested_args_or_env: bool,
    pub was_running: Option<bool>,
    pub shared_browser: bool,
    pub started_at_ms: u64,
    pub settled_at_ms: Option<u64>,
    pub phase: LaunchPhase,
    /// Monotonic deadline (`elapsed_ms`) until which late-arriving windows may
    /// correlate with this request under ADR 0007.
    pub late_window_deadline_ms: Option<u64>,
    /// Maximum windows this launch may adopt (`Some(1)` for running app /
    /// reopen, `None` for cold start).
    pub max_windows: Option<usize>,
    /// Windows confirmed placed by this launch (primary + late-adopted).
    pub adopted_windows: Vec<WindowId>,
    /// Sticky revocation of late-window eligibility on already-settled requests.
    pub late_window_revoked: Option<LateWindowRevocation>,
}

impl LaunchRequest {
    pub fn new(id: LaunchId, spec: LaunchSpec, started_at_ms: u64) -> Self {
        let slot_key = spec
            .app
            .path
            .as_deref()
            .map(normalize_slot_key)
            .filter(|k| !k.is_empty());
        Self {
            id,
            display_id: spec.display_id,
            display_lifetime: spec.display_lifetime,
            session_key: spec.session_key,
            app: spec.app,
            process_identity: None,
            slot_key,
            target: spec.target,
            document: None,
            mode: spec.mode,
            requested_args_or_env: spec.requested_args_or_env,
            was_running: None,
            shared_browser: false,
            started_at_ms,
            settled_at_ms: None,
            phase: LaunchPhase::InFlight,
            late_window_deadline_ms: None,
            max_windows: None,
            adopted_windows: Vec::new(),
            late_window_revoked: None,
        }
    }

    pub const fn is_in_flight(&self) -> bool {
        matches!(self.phase, LaunchPhase::InFlight)
    }

    pub const fn outcome(&self) -> Option<&LaunchOutcome> {
        match &self.phase {
            LaunchPhase::InFlight => None,
            LaunchPhase::Outcome(outcome) => Some(outcome),
        }
    }

    pub const fn outcome_kind(&self) -> Option<LaunchOutcomeKind> {
        match &self.phase {
            LaunchPhase::InFlight => None,
            LaunchPhase::Outcome(outcome) => Some(outcome.kind()),
        }
    }

    /// True once the request reached a terminal outcome and leaves the `active`
    /// partition for bounded `settled` history.
    pub const fn is_settled(&self) -> bool {
        match &self.phase {
            LaunchPhase::InFlight => false,
            LaunchPhase::Outcome(LaunchOutcome::RequestedPending {
                awaiting_late_window,
                ..
            }) => !*awaiting_late_window,
            LaunchPhase::Outcome(_) => true,
        }
    }

    /// True when the request is `RequestedPending` with an active late-window watch.
    pub const fn is_awaiting_late_window(&self) -> bool {
        matches!(
            self.phase,
            LaunchPhase::Outcome(LaunchOutcome::RequestedPending {
                awaiting_late_window: true,
                ..
            })
        )
    }

    /// True while a settled request (`Launched` cold start or `TimedOut` settle
    /// grace) still has a live, non-revoked late-window watch at `now_ms` and
    /// must not be evicted from bounded history.
    pub fn has_live_late_watch(&self, now_ms: u64) -> bool {
        !self.is_late_window_revoked()
            && self
                .late_window_deadline_ms
                .is_some_and(|deadline| now_ms <= deadline)
            && self
                .max_windows
                .is_none_or(|max| self.adopted_windows.len() < max)
    }

    /// True when this request started app `pid` and may still take any late
    /// window of it.
    pub fn watches_cold_start_of(&self, pid: i32) -> bool {
        self.mode == LaunchMode::ColdStart
            && self.app.pid == Some(pid)
            && !self.is_in_flight()
            && !self.is_late_window_revoked()
            && self.late_window_deadline_ms.is_some()
            && !(self.is_awaiting_late_window() && self.document.is_some())
    }

    /// True when this request is watching a specific `(pid, document)` pair.
    pub fn is_watching_document(&self, pid: i32, document: &str) -> bool {
        self.is_awaiting_late_window()
            && self.late_window_revoked.is_none()
            && self.app.pid == Some(pid)
            && self.document.as_deref() == Some(document)
    }

    pub const fn user_intervention(&self) -> Option<UserIntervention> {
        if let Some(LateWindowRevocation::UserIntervened(intervention)) = self.late_window_revoked {
            return Some(intervention);
        }
        match &self.phase {
            LaunchPhase::Outcome(LaunchOutcome::UserIntervened { intervention }) => {
                Some(*intervention)
            }
            _ => None,
        }
    }

    pub const fn is_late_window_revoked(&self) -> bool {
        self.late_window_revoked.is_some()
            || matches!(
                self.phase,
                LaunchPhase::Outcome(
                    LaunchOutcome::UserIntervened { .. }
                        | LaunchOutcome::Unsupported { .. }
                        | LaunchOutcome::Failed { .. }
                )
            )
    }

    pub fn bind_process(
        &mut self,
        pid: i32,
        bundle_id: Option<String>,
        was_running: bool,
        mode: LaunchMode,
    ) -> Result<(), LaunchTransitionError> {
        if let Some(existing_pid) = self.app.pid {
            if existing_pid != pid {
                return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
            }
            if let (Some(existing_bundle), Some(new_bundle)) =
                (self.app.bundle_id.as_deref(), bundle_id.as_deref())
                && existing_bundle != new_bundle
            {
                return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
            }
        }
        if let Some(existing_id) = &self.process_identity
            && (existing_id.pid != pid
                || existing_id
                    .bundle_id
                    .as_deref()
                    .is_some_and(|eb| bundle_id.as_deref().is_some_and(|nb| nb != eb)))
        {
            return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
        }
        self.app.pid = Some(pid);
        if bundle_id.is_some() {
            self.app.bundle_id = bundle_id;
        }
        self.was_running = Some(was_running);
        self.mode = mode;
        if self.max_windows.is_none() {
            self.max_windows = match mode {
                LaunchMode::ColdStart => None,
                LaunchMode::Pending
                | LaunchMode::RunningApp
                | LaunchMode::Reopen { .. }
                | LaunchMode::AgentsBrowser => Some(1),
            };
        }
        Ok(())
    }

    pub fn bind_process_identity(
        &mut self,
        identity: ProcessIdentity,
    ) -> Result<(), LaunchTransitionError> {
        if let Some(existing_pid) = self.app.pid
            && existing_pid != identity.pid
        {
            return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
        }
        if self.app.pid.is_some()
            && let (Some(existing_bundle), Some(new_bundle)) =
                (self.app.bundle_id.as_deref(), identity.bundle_id.as_deref())
            && existing_bundle != new_bundle
        {
            return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
        }
        if let Some(existing) = &self.process_identity {
            if !existing.same_incarnation(&identity) {
                return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
            }
            return Ok(());
        }
        self.app.pid = Some(identity.pid);
        if identity.bundle_id.is_some() {
            self.app.bundle_id.clone_from(&identity.bundle_id);
        }
        self.process_identity = Some(identity);
        Ok(())
    }

    /// Atomically bind (or verify an existing binding of) process metadata and
    /// live OS process identity. Rejects any rebinding with a different PID,
    /// bundle ID, missing identity, or different kernel incarnation without
    /// overwriting the original bound identity.
    pub fn bind_process_checked(
        &mut self,
        pid: i32,
        bundle_id: Option<String>,
        live_identity: Option<ProcessIdentity>,
        was_running: bool,
        mode: LaunchMode,
    ) -> Result<(), LaunchTransitionError> {
        if let Some(ref identity) = live_identity {
            if identity.pid != pid {
                return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
            }
            if let (Some(b), Some(ib)) = (bundle_id.as_deref(), identity.bundle_id.as_deref())
                && b != ib
            {
                return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
            }
        }
        if let Some(existing_pid) = self.app.pid {
            let effective_bundle = bundle_id
                .as_deref()
                .or_else(|| live_identity.as_ref().and_then(|i| i.bundle_id.as_deref()));
            let bundle_ok = match (self.app.bundle_id.as_deref(), effective_bundle) {
                (Some(eb), Some(nb)) => eb == nb,
                (Some(_), None) => self
                    .process_identity
                    .as_ref()
                    .is_some_and(|existing| existing.bundle_id.is_none()),
                (None, Some(_)) => false,
                (None, None) => true,
            };
            let identity_ok = match (&self.process_identity, &live_identity) {
                (Some(existing), Some(live)) => existing.same_incarnation(live),
                _ => false,
            };
            if existing_pid != pid || !bundle_ok || !identity_ok {
                return Err(LaunchTransitionError::ProcessRebindMismatch { id: self.id });
            }
            self.was_running = Some(was_running);
            self.mode = mode;
            return Ok(());
        }
        self.bind_process(pid, bundle_id, was_running, mode)?;
        if let Some(identity) = live_identity {
            self.bind_process_identity(identity)?;
        }
        Ok(())
    }

    pub fn bind_document(&mut self, document: Option<String>) {
        self.document = document;
    }

    pub fn reset_for_shared_retry(&mut self) -> Result<(), LaunchTransitionError> {
        self.ensure_mutable()?;
        if !self.is_in_flight() || self.is_late_window_revoked() {
            return Err(LaunchTransitionError::Revoked { id: self.id });
        }
        self.app.pid = None;
        self.process_identity = None;
        self.was_running = None;
        self.mode = LaunchMode::Pending;
        self.max_windows = None;
        self.shared_browser = true;
        Ok(())
    }

    pub fn extend_late_window_deadline(&mut self, deadline_ms: u64) {
        self.late_window_deadline_ms = Some(
            self.late_window_deadline_ms
                .map_or(deadline_ms, |prev| prev.max(deadline_ms)),
        );
    }

    pub fn finish_launched(
        &mut self,
        kind: LaunchedKind,
        window_id: Option<WindowId>,
        pid: Option<i32>,
        late_window_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.ensure_mutable()?;
        let late_adopted = matches!(
            self.phase,
            LaunchPhase::Outcome(LaunchOutcome::RequestedPending { .. })
        );
        if let Some(pid) = pid {
            self.app.pid = Some(pid);
        }
        if let Some(wid) = window_id
            && !self.adopted_windows.contains(&wid)
        {
            self.adopted_windows.push(wid);
        }
        if let Some(deadline) = late_window_deadline_ms {
            self.extend_late_window_deadline(deadline);
        }
        self.phase = LaunchPhase::Outcome(LaunchOutcome::Launched {
            kind,
            window_id,
            pid: self.app.pid,
            late_adopted,
        });
        self.settled_at_ms = Some(now_ms);
        Ok(())
    }

    pub fn finish_unsupported(
        &mut self,
        reason: UnsupportedReason,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.ensure_mutable()?;
        self.late_window_deadline_ms = None;
        self.phase = LaunchPhase::Outcome(LaunchOutcome::Unsupported { reason });
        self.settled_at_ms = Some(now_ms);
        Ok(())
    }

    pub fn finish_pending(
        &mut self,
        reason: PendingReason,
        late_window_deadline_ms: Option<u64>,
        max_windows: Option<usize>,
    ) -> Result<(), LaunchTransitionError> {
        self.ensure_mutable()?;
        let awaiting_late_window =
            reason.watches_late_window() && late_window_deadline_ms.is_some();
        self.late_window_deadline_ms = if awaiting_late_window {
            late_window_deadline_ms
        } else {
            None
        };
        if max_windows.is_some() {
            self.max_windows = max_windows;
        }
        self.phase = LaunchPhase::Outcome(LaunchOutcome::RequestedPending {
            reason,
            awaiting_late_window,
        });
        Ok(())
    }

    pub fn finish_timed_out(
        &mut self,
        stage: TimeoutStage,
        late_window_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.ensure_mutable()?;
        self.late_window_deadline_ms = late_window_deadline_ms;
        self.phase = LaunchPhase::Outcome(LaunchOutcome::TimedOut { stage });
        self.settled_at_ms = Some(now_ms);
        Ok(())
    }

    pub fn finish_user_intervened(
        &mut self,
        intervention: UserIntervention,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        self.ensure_mutable()?;
        self.late_window_deadline_ms = None;
        self.late_window_revoked = Some(LateWindowRevocation::UserIntervened(intervention));
        self.phase = LaunchPhase::Outcome(LaunchOutcome::UserIntervened { intervention });
        self.settled_at_ms = Some(now_ms);
        Ok(())
    }

    pub fn finish_failed(
        &mut self,
        kind: FailureKind,
        reason: impl Into<String>,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(LaunchTransitionError::EmptyFailureReason);
        }
        self.ensure_mutable()?;
        self.late_window_deadline_ms = None;
        self.phase = LaunchPhase::Outcome(LaunchOutcome::Failed { kind, reason });
        self.settled_at_ms = Some(now_ms);
        Ok(())
    }

    /// Record user intervention against this request. Active/pending requests
    /// transition to `UserIntervened`; already-terminal requests keep their
    /// immutable outcome while permanently revoking late-window eligibility.
    pub fn apply_user_intervention(&mut self, intervention: UserIntervention, now_ms: u64) -> bool {
        if self.is_settled() {
            if self.late_window_revoked.is_none() {
                self.late_window_revoked = Some(LateWindowRevocation::UserIntervened(intervention));
                return true;
            }
            return false;
        }
        self.finish_user_intervened(intervention, now_ms).is_ok()
    }

    /// Record that the request's display ended. Active/pending requests fail
    /// with `DisplayEnded`; already-terminal requests keep their immutable
    /// outcome while revoking late-window eligibility.
    pub fn apply_display_ended(&mut self, now_ms: u64) -> bool {
        if self.is_settled() {
            if self.late_window_revoked.is_none() {
                self.late_window_revoked = Some(LateWindowRevocation::DisplayEnded);
                return true;
            }
            return false;
        }
        let changed = self
            .finish_failed(FailureKind::DisplayEnded, "display ended", now_ms)
            .is_ok();
        self.late_window_revoked = Some(LateWindowRevocation::DisplayEnded);
        changed
    }

    /// Record that a late window was placed for this request. If still
    /// `RequestedPending`, transitions to `Launched { late_adopted: true }`.
    /// If already settled (`Launched` cold start or `TimedOut` settle window),
    /// tracks the adopted window id without mutating the terminal outcome.
    pub fn record_late_window(
        &mut self,
        window_id: WindowId,
        now_ms: u64,
    ) -> Result<(), LaunchTransitionError> {
        if !self.adopted_windows.contains(&window_id) {
            self.adopted_windows.push(window_id);
        }
        if matches!(
            self.phase,
            LaunchPhase::InFlight | LaunchPhase::Outcome(LaunchOutcome::RequestedPending { .. })
        ) {
            let keep_deadline = matches!(self.mode, LaunchMode::ColdStart)
                .then_some(self.late_window_deadline_ms)
                .flatten();
            self.finish_launched(
                LaunchedKind::NewWindow,
                Some(window_id),
                self.app.pid,
                keep_deadline,
                now_ms,
            )?;
        }
        Ok(())
    }

    /// Evaluate whether a late-arriving window described by `probe` may be
    /// adopted by this request strictly under ADR 0007 rules.
    pub fn evaluate_late_window(&self, probe: &LateWindowProbe) -> LateWindowVerdict {
        if let Some(rejection) = self.reject_late_window(probe) {
            return LateWindowVerdict::Reject(rejection);
        }
        LateWindowVerdict::Accept {
            launch_id: self.id,
            display_id: self.display_id,
            display_lifetime: self.display_lifetime,
            mode: self.mode,
            from_timed_out: matches!(
                self.phase,
                LaunchPhase::Outcome(LaunchOutcome::TimedOut { .. })
            ),
        }
    }

    fn reject_late_window(&self, probe: &LateWindowProbe) -> Option<LateWindowRejection> {
        if probe.display_id != self.display_id || probe.display_lifetime != self.display_lifetime {
            return Some(LateWindowRejection::LifetimeMismatch);
        }
        if self.app.pid != Some(probe.pid) {
            return Some(LateWindowRejection::PidMismatch);
        }
        if probe.is_user_window {
            return Some(LateWindowRejection::UserOwnedWindow);
        }
        if !probe.display_live {
            return Some(LateWindowRejection::DisplayEnded);
        }
        if probe.display_takeover {
            return Some(LateWindowRejection::UserIntervened(
                UserIntervention::DisplayTakeover,
            ));
        }
        if let Some(revoked) = self.late_window_revoked {
            return Some(match revoked {
                LateWindowRevocation::UserIntervened(why) => {
                    LateWindowRejection::UserIntervened(why)
                }
                LateWindowRevocation::DisplayEnded => LateWindowRejection::DisplayEnded,
                LateWindowRevocation::ProcessExited => LateWindowRejection::ProcessExited,
            });
        }
        if let Some(rejection) = self.reject_by_phase(probe.now_ms) {
            return Some(rejection);
        }
        let Some(bound) = &self.process_identity else {
            return Some(LateWindowRejection::ProcessIdentityUnavailable);
        };
        match &probe.live_process {
            None => return Some(LateWindowRejection::ProcessExited),
            Some(live) if !bound.matches_live(live) => {
                return Some(LateWindowRejection::ProcessIdentityMismatch);
            }
            Some(_) => {}
        }
        if let Some(max) = self.max_windows
            && self.adopted_windows.len() >= max
        {
            return Some(LateWindowRejection::WindowLimitReached);
        }
        if probe.was_pre_existing {
            return Some(LateWindowRejection::PreExistingWindow);
        }
        if let LaunchMode::Reopen {
            only_window: Some(only),
        } = self.mode
            && probe.window_id != only
        {
            return Some(LateWindowRejection::WindowMismatch);
        }
        if self.document.is_some() && probe.document_matches != Some(true) {
            return Some(LateWindowRejection::DocumentMismatch);
        }
        let seen = Seen::from(true, probe.other_display_active, probe.user_acted, || {
            probe.only_on_display
        });
        let owner = seen.owner();
        if owner != Owner::Agent {
            return Some(LateWindowRejection::Adr0007OwnerNotAgent(owner));
        }
        None
    }

    fn reject_by_phase(&self, now_ms: u64) -> Option<LateWindowRejection> {
        match &self.phase {
            LaunchPhase::Outcome(LaunchOutcome::UserIntervened { intervention }) => {
                Some(LateWindowRejection::UserIntervened(*intervention))
            }
            LaunchPhase::Outcome(LaunchOutcome::Unsupported { .. }) => {
                Some(LateWindowRejection::Unsupported)
            }
            LaunchPhase::Outcome(LaunchOutcome::Failed { .. }) => Some(LateWindowRejection::Failed),
            LaunchPhase::Outcome(LaunchOutcome::RequestedPending {
                awaiting_late_window: false,
                ..
            }) => Some(LateWindowRejection::NotAwaitingWindow),
            LaunchPhase::InFlight
            | LaunchPhase::Outcome(
                LaunchOutcome::RequestedPending {
                    awaiting_late_window: true,
                    ..
                }
                | LaunchOutcome::TimedOut { .. }
                | LaunchOutcome::Launched { .. },
            ) => match self.late_window_deadline_ms {
                None => Some(LateWindowRejection::NotAwaitingWindow),
                Some(deadline) if now_ms > deadline => Some(LateWindowRejection::Expired),
                Some(_) => None,
            },
        }
    }

    fn ensure_mutable(&self) -> Result<(), LaunchTransitionError> {
        if let LaunchPhase::Outcome(outcome) = &self.phase
            && outcome.is_terminal()
        {
            return Err(LaunchTransitionError::AlreadyTerminal {
                id: self.id,
                current: outcome.kind(),
            });
        }
        Ok(())
    }
}
