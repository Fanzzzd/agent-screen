//! One phone's stream state: its subscribers, latest frame, and what its
//! supervisor last reported.

use super::PhoneStreamNotice;
use super::slot::LatestPhoneFrame;
use super::tiers::SurfaceMode;
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use futures::channel::mpsc;
use std::collections::HashMap;
use std::sync::Arc;

/// What a supervisor publishes back onto its [`PhoneEntry`] after each round.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SupervisorStatus {
    pub(super) active_tier: Option<&'static str>,
    pub(super) active_live: bool,
    pub(super) unavailable: bool,
    pub(super) notice: Option<PhoneStreamNotice>,
}

/// What a supervisor reads from its entry at the start of each round.
pub(super) struct Snapshot {
    pub(super) info: PhoneInfo,
    pub(super) latest: Arc<LatestPhoneFrame>,
    pub(super) expected_epoch: u64,
    pub(super) recovery_seq: u64,
    pub(super) mode: SurfaceMode,
}

/// Whether a transport a supervisor just opened still matches its entry.
pub(super) enum ValidCheck {
    Valid,
    /// Availability, epoch or route changed: start the round over.
    Changed,
    /// The entry is gone or another supervisor owns it: stop.
    Gone,
}

pub(super) struct PhoneEntry {
    pub(super) info: Option<PhoneInfo>,
    /// Subscribers (`"peek"`, `"viewer"`, `"card"`) mapped to desired interval ms.
    pub(super) wants: HashMap<&'static str, u64>,
    pub(super) latest: Arc<LatestPhoneFrame>,
    /// Name of the currently active `StreamTier`, if any.
    pub(super) active_tier: Option<&'static str>,
    /// True while a real-time push tier is actively delivering frames.
    pub(super) active_live: bool,
    /// True while every tier has failed and the supervisor is in 15 s backoff.
    pub(super) unavailable: bool,
    /// User-visible reason when capture is degraded or unavailable.
    pub(super) notice: Option<PhoneStreamNotice>,
    pub(super) running: bool,
    pub(super) generation: u64,
    /// Bumped on `available: false -> true` or explicit `retry()`.
    pub(super) recovery_seq: u64,
    /// Wake channel into the active supervisor task; dropping wakes it to exit.
    pub(super) signal_tx: Option<mpsc::UnboundedSender<()>>,
}

/// Hand out the next supervisor generation, skipping 0.
pub(super) fn alloc_generation(counter: &mut u64) -> u64 {
    let g = *counter;
    *counter = counter.wrapping_add(1).max(1);
    g
}

impl PhoneEntry {
    pub(super) fn new(info: Option<PhoneInfo>) -> Self {
        Self {
            info,
            wants: HashMap::new(),
            latest: Arc::new(LatestPhoneFrame::new()),
            active_tier: None,
            active_live: false,
            unavailable: false,
            notice: None,
            running: false,
            generation: 0,
            recovery_seq: 0,
            signal_tx: None,
        }
    }

    pub(super) fn surface_mode(&self) -> SurfaceMode {
        if self.wants.contains_key("viewer") {
            SurfaceMode::Viewer
        } else {
            SurfaceMode::Peek
        }
    }

    pub(super) fn wake_supervisor(&self) {
        if let Some(tx) = &self.signal_tx
            && tx.unbounded_send(()).is_err()
        {
            tracing::debug!("phone stream: supervisor already exited before wake");
        }
    }

    /// Forget what the supervisor reported (tier, liveness, notice).
    pub(super) fn clear_status(&mut self) {
        self.active_tier = None;
        self.active_live = false;
        self.unavailable = false;
        self.notice = None;
    }

    pub(super) fn stop_state(&mut self, next_gen: &mut u64) {
        self.latest.bump_epoch();
        self.generation = alloc_generation(next_gen);
        self.running = false;
        self.clear_status();
        self.signal_tx = None;
    }

    fn owned_by(&self, generation: u64) -> bool {
        self.generation == generation && !self.wants.is_empty()
    }

    /// The round input for supervisor `generation`, or `None` once it no
    /// longer owns this entry.
    pub(super) fn snapshot(&self, generation: u64) -> Option<Snapshot> {
        if !self.owned_by(generation) {
            return None;
        }
        Some(Snapshot {
            info: self.info.clone()?,
            expected_epoch: self.latest.epoch(),
            latest: self.latest.clone(),
            recovery_seq: self.recovery_seq,
            mode: self.surface_mode(),
        })
    }

    pub(super) fn validity(
        &self,
        generation: u64,
        expected_epoch: u64,
        route: PhoneRoute,
    ) -> ValidCheck {
        if !self.owned_by(generation) {
            return ValidCheck::Gone;
        }
        if !self.info.as_ref().is_some_and(|i| i.available)
            || self.latest.epoch() != expected_epoch
            || self.info.as_ref().map(|i| i.route) != Some(route)
        {
            return ValidCheck::Changed;
        }
        ValidCheck::Valid
    }

    /// Store `status` from supervisor `generation`. `None` when that
    /// supervisor no longer owns this entry, else whether the notice changed.
    pub(super) fn apply_status(
        &mut self,
        generation: u64,
        status: SupervisorStatus,
    ) -> Option<bool> {
        if !self.owned_by(generation) {
            return None;
        }
        self.active_tier = status.active_tier;
        self.active_live = status.active_live;
        self.unavailable = status.unavailable;
        let notice_changed = self.notice != status.notice;
        if notice_changed {
            self.notice = status.notice;
        }
        Some(notice_changed)
    }
}
