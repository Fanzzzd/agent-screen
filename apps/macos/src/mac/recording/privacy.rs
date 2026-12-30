use agent_screen_model::model::DisplayId;
use parking_lot::{Condvar, Mutex};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrivacyMode {
    Blackout,
    Restore,
    /// The normal filter again, made anew: windows it leaves out, as the
    /// Red Glow's, came since.
    Refresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkerDispatch {
    Spawn,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PrivacySnapshot {
    pub(super) active: bool,
    pub(super) epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterState {
    Normal,
    BlackoutPending,
    Redacted,
    Restoring,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ApplyOutcome {
    Applied,
    /// A restore or refresh left the filter as it was.
    RestoreSkippedUnchanged,
    /// The filter may be either one, or change yet.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AttachedRecording {
    Live {
        filter: FilterState,
        applied_gen: u64,
    },
    Compromised {
        reason: String,
        handled: bool,
    },
}

impl AttachedRecording {
    const fn is_blackout_settled(&self) -> bool {
        matches!(
            self,
            Self::Live {
                filter: FilterState::Redacted,
                ..
            } | Self::Compromised { handled: true, .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    active: bool,
    recordings: BTreeMap<u64, AttachedRecording>,
    desired_gen: u64,
    applied_gen: u64,
    worker_running: bool,
    /// Recordings whose normal filter is to be made anew.
    refresh: BTreeSet<u64>,
    /// Recordings a refreshed filter may still reach late, even after a
    /// blackout: Takeover discards them.
    unsettled: BTreeSet<u64>,
}

impl Entry {
    const fn new(active: bool) -> Self {
        Self {
            active,
            recordings: BTreeMap::new(),
            desired_gen: 0,
            applied_gen: 0,
            worker_running: false,
            refresh: BTreeSet::new(),
            unsettled: BTreeSet::new(),
        }
    }

    fn can_prune(&self) -> bool {
        !self.active
            && self.recordings.is_empty()
            && !self.worker_running
            && self.applied_gen == self.desired_gen
    }

    fn all_blackout_settled(&self) -> bool {
        self.recordings
            .values()
            .all(AttachedRecording::is_blackout_settled)
    }

    fn is_normal(&self, token: u64) -> bool {
        matches!(
            self.recordings.get(&token),
            Some(AttachedRecording::Live {
                filter: FilterState::Normal,
                ..
            })
        )
    }

    fn compromise(&mut self, token: u64, reason: String) -> String {
        self.recordings.insert(
            token,
            AttachedRecording::Compromised {
                reason: reason.clone(),
                handled: false,
            },
        );
        reason
    }
}

const UNSETTLED: &str =
    "Takeover began while a filter update of the recording was unconfirmed; recording discarded";

enum DrainStep {
    Apply {
        token: u64,
        target_gen: u64,
        mode: PrivacyMode,
    },
    FailClosed {
        token: u64,
        reason: String,
    },
}

struct TrackerState {
    next_epoch: u64,
    persistent_epochs: BTreeMap<DisplayId, u64>,
    entries: BTreeMap<DisplayId, Entry>,
}

impl TrackerState {
    fn bump_epoch(&mut self, id: DisplayId) -> u64 {
        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
        self.persistent_epochs.insert(id, self.next_epoch);
        self.next_epoch
    }
}

pub(super) struct PrivacyTracker {
    state: Mutex<TrackerState>,
    changed: Condvar,
}

struct WorkerGuard<'a> {
    tracker: &'a PrivacyTracker,
    id: DisplayId,
    armed: bool,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.tracker.abort_worker(self.id);
        }
    }
}

impl PrivacyTracker {
    pub(super) const fn new() -> Self {
        Self {
            state: Mutex::new(TrackerState {
                next_epoch: 0,
                persistent_epochs: BTreeMap::new(),
                entries: BTreeMap::new(),
            }),
            changed: Condvar::new(),
        }
    }

    pub(super) fn is_active(&self, id: DisplayId) -> bool {
        self.state.lock().entries.get(&id).is_some_and(|e| e.active)
    }

    pub(super) fn allows_sound_polling(&self, id: DisplayId) -> bool {
        let state = self.state.lock();
        state.entries.get(&id).is_some_and(|e| {
            !e.active
                && !e.recordings.is_empty()
                && e.recordings.values().all(|rec| {
                    matches!(
                        rec,
                        AttachedRecording::Live {
                            filter: FilterState::Normal,
                            ..
                        }
                    )
                })
        })
    }

    pub(super) fn snapshot(&self, id: DisplayId) -> PrivacySnapshot {
        let state = self.state.lock();
        PrivacySnapshot {
            active: state.entries.get(&id).is_some_and(|e| e.active),
            epoch: state.persistent_epochs.get(&id).copied().unwrap_or(0),
        }
    }

    pub(super) fn set_takeover(&self, id: DisplayId, active: bool) -> WorkerDispatch {
        let dispatch = {
            let mut state = self.state.lock();
            if state.entries.contains_key(&id) {
                if active && state.entries.get(&id).is_some_and(|e| !e.active) {
                    state.bump_epoch(id);
                }
                let Some(entry) = state.entries.get_mut(&id) else {
                    return WorkerDispatch::None;
                };
                if entry.active == active && entry.desired_gen == entry.applied_gen {
                    if entry.can_prune() {
                        state.entries.remove(&id);
                    }
                    return WorkerDispatch::None;
                }
                entry.active = active;
                for (token, rec) in &mut entry.recordings {
                    if active
                        && entry.unsettled.contains(token)
                        && matches!(rec, AttachedRecording::Live { .. })
                    {
                        *rec = AttachedRecording::Compromised {
                            reason: UNSETTLED.into(),
                            handled: false,
                        };
                    }
                    match (rec, active) {
                        (
                            AttachedRecording::Live {
                                filter: filter @ (FilterState::Normal | FilterState::Restoring),
                                ..
                            },
                            true,
                        ) => *filter = FilterState::BlackoutPending,
                        (
                            rec @ AttachedRecording::Live {
                                filter: FilterState::BlackoutPending,
                                ..
                            },
                            false,
                        ) => {
                            *rec = AttachedRecording::Compromised {
                                reason: "Takeover ended before recording privacy blackout could be applied; recording discarded".into(),
                                handled: false,
                            };
                        }
                        _ => {}
                    }
                }
                entry.desired_gen = entry.desired_gen.wrapping_add(1);
                if entry.worker_running {
                    WorkerDispatch::None
                } else {
                    entry.worker_running = true;
                    WorkerDispatch::Spawn
                }
            } else if !active {
                return WorkerDispatch::None;
            } else {
                state.bump_epoch(id);
                let mut entry = Entry::new(true);
                entry.desired_gen = 1;
                entry.worker_running = true;
                state.entries.insert(id, entry);
                WorkerDispatch::Spawn
            }
        };
        self.changed.notify_all();
        dispatch
    }

    /// Make the normal filter of recording `token` anew. Blackout and restore
    /// come first and make their own; the one worker of a display applies all
    /// three in turn, so a refresh never lands on a blackout.
    pub(super) fn refresh(&self, id: DisplayId, token: u64) -> WorkerDispatch {
        let mut state = self.state.lock();
        let Some(entry) = state.entries.get_mut(&id).filter(|e| !e.active) else {
            return WorkerDispatch::None;
        };
        if !entry.is_normal(token) || entry.unsettled.contains(&token) {
            return WorkerDispatch::None;
        }
        entry.refresh.insert(token);
        if entry.worker_running {
            return WorkerDispatch::None;
        }
        entry.worker_running = true;
        WorkerDispatch::Spawn
    }

    /// Block until every recording currently attached to `id` has either
    /// applied its blackout filter or finished failing closed. If `timeout`
    /// elapses (or the worker stops while blackout is still pending), fail
    /// closed synchronously before returning so Takeover never proceeds with
    /// an unredacted recording.
    pub(super) fn wait_for_blackout(
        &self,
        id: DisplayId,
        timeout: Duration,
        mut fail_closed: impl FnMut(DisplayId, u64, &str),
    ) {
        let deadline = Instant::now() + timeout;
        let to_fail = {
            let mut state = self.state.lock();
            loop {
                let Some(entry) = state.entries.get_mut(&id) else {
                    return;
                };
                if !entry.active || entry.all_blackout_settled() {
                    return;
                }
                if !entry.worker_running {
                    break collect_unsettled(
                        entry,
                        "Takeover privacy worker stopped before blackout completed; recording discarded",
                    );
                }
                if self.changed.wait_until(&mut state, deadline).timed_out() {
                    let Some(entry) = state.entries.get_mut(&id) else {
                        return;
                    };
                    if !entry.active || entry.all_blackout_settled() {
                        return;
                    }
                    break collect_unsettled(
                        entry,
                        "Takeover privacy blackout timed out; recording discarded",
                    );
                }
            }
        };
        for (token, reason) in to_fail {
            fail_closed(id, token, &reason);
            self.mark_fail_closed_handled(id, token);
        }
    }

    pub(super) fn try_attach_recording(
        &self,
        id: DisplayId,
        token: u64,
        started_redacted: bool,
        capture_epoch: u64,
    ) -> Result<WorkerDispatch, String> {
        let mut state = self.state.lock();
        let current_epoch = state.persistent_epochs.get(&id).copied().unwrap_or(0);
        let active = state.entries.get(&id).is_some_and(|e| e.active);

        if !started_redacted && current_epoch != capture_epoch {
            let reason = if active {
                "Takeover began while recording was initializing; recording discarded to protect privacy"
            } else {
                "Takeover occurred while recording was initializing; recording discarded to protect privacy"
            };
            return Err(reason.to_string());
        }

        let entry = state.entries.entry(id).or_insert_with(|| Entry::new(false));
        let initial = if started_redacted {
            FilterState::Redacted
        } else if entry.active {
            FilterState::BlackoutPending
        } else {
            FilterState::Normal
        };

        let dispatch = if entry.active == started_redacted {
            entry.recordings.insert(
                token,
                AttachedRecording::Live {
                    filter: initial,
                    applied_gen: entry.desired_gen,
                },
            );
            if entry.recordings.len() == 1 {
                entry.applied_gen = entry.desired_gen;
            }
            WorkerDispatch::None
        } else {
            let prev_gen = entry.desired_gen;
            entry.desired_gen = entry.desired_gen.wrapping_add(1);
            entry.recordings.insert(
                token,
                AttachedRecording::Live {
                    filter: initial,
                    applied_gen: prev_gen,
                },
            );
            if entry.worker_running {
                WorkerDispatch::None
            } else {
                entry.worker_running = true;
                WorkerDispatch::Spawn
            }
        };
        self.changed.notify_all();
        Ok(dispatch)
    }

    pub(super) fn detach_recording(&self, id: DisplayId, token: u64) -> Option<String> {
        let reason = {
            let mut state = self.state.lock();
            let entry = state.entries.get_mut(&id)?;
            let prev = entry.recordings.remove(&token)?;
            entry.refresh.remove(&token);
            entry.unsettled.remove(&token);
            let reason = match prev {
                AttachedRecording::Compromised { reason, .. } => Some(reason),
                AttachedRecording::Live {
                    filter: FilterState::BlackoutPending,
                    ..
                } => Some(
                    "recording stopped while Takeover privacy blackout was still pending; recording discarded"
                        .into(),
                ),
                AttachedRecording::Live {
                    filter: FilterState::Restoring,
                    ..
                } if entry.active => Some(
                    "recording stopped during Takeover while privacy restore was in flight; recording discarded"
                        .into(),
                ),
                AttachedRecording::Live { .. } => None,
            };
            if entry.recordings.is_empty() {
                entry.applied_gen = entry.desired_gen;
            }
            if entry.can_prune() {
                state.entries.remove(&id);
            }
            reason
        };
        self.changed.notify_all();
        reason
    }

    pub(super) fn clear_display(&self, id: DisplayId) {
        {
            let mut state = self.state.lock();
            if let Some(entry) = state.entries.get_mut(&id) {
                entry.active = false;
                entry.desired_gen = entry.applied_gen;
                for rec in entry.recordings.values_mut() {
                    if let AttachedRecording::Live { applied_gen, .. } = rec {
                        *applied_gen = entry.desired_gen;
                    }
                }
                if entry.can_prune() {
                    state.entries.remove(&id);
                }
            }
        }
        self.changed.notify_all();
    }

    pub(super) fn abort_worker(&self, id: DisplayId) -> Vec<(u64, String)> {
        let failures = {
            let mut state = self.state.lock();
            let Some(entry) = state.entries.get_mut(&id) else {
                return Vec::new();
            };
            entry.worker_running = false;
            let mut out = Vec::new();
            let active = entry.active;
            for (&token, rec) in &mut entry.recordings {
                match rec {
                    AttachedRecording::Compromised {
                        reason,
                        handled: false,
                    } => out.push((token, reason.clone())),
                    AttachedRecording::Live { filter, .. }
                        if active
                            || matches!(
                                *filter,
                                FilterState::BlackoutPending | FilterState::Restoring
                            ) =>
                    {
                        let reason = "recording privacy worker failed to start during Takeover; recording discarded".to_string();
                        *rec = AttachedRecording::Compromised {
                            reason: reason.clone(),
                            handled: false,
                        };
                        out.push((token, reason));
                    }
                    AttachedRecording::Compromised { handled: true, .. }
                    | AttachedRecording::Live { .. } => {}
                }
            }
            if entry.can_prune() {
                state.entries.remove(&id);
            }
            out
        };
        self.changed.notify_all();
        failures
    }

    pub(super) fn mark_fail_closed_handled(&self, id: DisplayId, token: u64) {
        {
            let mut state = self.state.lock();
            if let Some(entry) = state.entries.get_mut(&id)
                && let Some(AttachedRecording::Compromised { handled, .. }) =
                    entry.recordings.get_mut(&token)
            {
                *handled = true;
            }
        }
        self.changed.notify_all();
    }

    pub(super) fn mark_compromised(&self, id: DisplayId, token: u64, reason: String) -> bool {
        let mut state = self.state.lock();
        if let Some(entry) = state.entries.get_mut(&id)
            && entry.recordings.contains_key(&token)
        {
            entry.recordings.insert(
                token,
                AttachedRecording::Compromised {
                    reason,
                    handled: false,
                },
            );
            true
        } else {
            false
        }
    }

    pub(super) fn compromise_reason(&self, id: DisplayId, token: u64) -> Option<String> {
        let state = self.state.lock();
        let entry = state.entries.get(&id)?;
        match entry.recordings.get(&token) {
            Some(AttachedRecording::Compromised { reason, .. }) => Some(reason.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn is_attached(&self, id: DisplayId, token: u64) -> bool {
        self.state
            .lock()
            .entries
            .get(&id)
            .is_some_and(|e| e.recordings.contains_key(&token))
    }

    pub(super) fn drain(
        &self,
        id: DisplayId,
        mut apply: impl FnMut(DisplayId, u64, PrivacyMode) -> ApplyOutcome,
        mut fail_closed: impl FnMut(DisplayId, u64, &str),
    ) {
        let mut guard = WorkerGuard {
            tracker: self,
            id,
            armed: true,
        };
        loop {
            let Some(step) = self.next_step(id) else {
                guard.armed = false;
                return;
            };
            match step {
                DrainStep::FailClosed { token, reason } => {
                    fail_closed(id, token, &reason);
                    self.mark_fail_closed_handled(id, token);
                }
                DrainStep::Apply {
                    token,
                    target_gen,
                    mode,
                } => {
                    let result = apply(id, token, mode);
                    let trigger_fail = self.record_apply(id, token, target_gen, mode, result);
                    if let Some(reason) = trigger_fail {
                        fail_closed(id, token, &reason);
                        self.mark_fail_closed_handled(id, token);
                    }
                }
            }
        }
    }

    fn next_step(&self, id: DisplayId) -> Option<DrainStep> {
        let mut state = self.state.lock();
        let entry = state.entries.get_mut(&id)?;
        for (&token, rec) in &entry.recordings {
            if let AttachedRecording::Compromised {
                reason,
                handled: false,
            } = rec
            {
                return Some(DrainStep::FailClosed {
                    token,
                    reason: reason.clone(),
                });
            }
        }
        let target_gen = entry.desired_gen;
        let active = entry.active;
        for (&token, rec) in &mut entry.recordings {
            let AttachedRecording::Live {
                filter,
                applied_gen,
            } = rec
            else {
                continue;
            };
            if active {
                if *filter == FilterState::Redacted {
                    *applied_gen = target_gen;
                    continue;
                }
                *filter = FilterState::BlackoutPending;
                return Some(DrainStep::Apply {
                    token,
                    target_gen,
                    mode: PrivacyMode::Blackout,
                });
            }
            if *applied_gen == target_gen {
                continue;
            }
            if *filter == FilterState::Normal {
                *applied_gen = target_gen;
                continue;
            }
            if *filter == FilterState::Redacted {
                *filter = FilterState::Restoring;
            }
            return Some(DrainStep::Apply {
                token,
                target_gen,
                mode: PrivacyMode::Restore,
            });
        }
        while let Some(token) = entry.refresh.pop_first() {
            if !active && entry.is_normal(token) {
                return Some(DrainStep::Apply {
                    token,
                    target_gen,
                    mode: PrivacyMode::Refresh,
                });
            }
        }
        entry.applied_gen = entry.desired_gen;
        entry.worker_running = false;
        if entry.can_prune() {
            state.entries.remove(&id);
        }
        drop(state);
        self.changed.notify_all();
        None
    }

    fn record_apply(
        &self,
        id: DisplayId,
        token: u64,
        target_gen: u64,
        mode: PrivacyMode,
        outcome: ApplyOutcome,
    ) -> Option<String> {
        let mut notify = false;
        let fail_reason = {
            let mut state = self.state.lock();
            let entry = state.entries.get_mut(&id)?;
            let Some(AttachedRecording::Live { filter, .. }) = entry.recordings.get(&token) else {
                return None;
            };
            let filter = *filter;
            match (mode, outcome) {
                (PrivacyMode::Refresh, ApplyOutcome::Failed(_)) => {
                    if entry.active || filter != FilterState::Normal {
                        return Some(entry.compromise(token, UNSETTLED.into()));
                    }
                    entry.unsettled.insert(token);
                    None
                }
                (PrivacyMode::Refresh, _) => None,
                (PrivacyMode::Blackout, ApplyOutcome::Applied) => {
                    entry.recordings.insert(
                        token,
                        AttachedRecording::Live {
                            filter: FilterState::Redacted,
                            applied_gen: target_gen,
                        },
                    );
                    notify = true;
                    None
                }
                (PrivacyMode::Blackout, ApplyOutcome::Failed(error)) => Some(entry.compromise(
                    token,
                    format!("Takeover privacy blackout failed ({error}); recording discarded"),
                )),
                (PrivacyMode::Blackout, ApplyOutcome::RestoreSkippedUnchanged) => {
                    Some(entry.compromise(
                        token,
                        "Takeover privacy blackout did not apply; recording discarded".into(),
                    ))
                }
                (PrivacyMode::Restore, ApplyOutcome::RestoreSkippedUnchanged) => {
                    if !entry.active
                        && entry.desired_gen == target_gen
                        && filter == FilterState::Restoring
                    {
                        entry.recordings.insert(
                            token,
                            AttachedRecording::Live {
                                filter: FilterState::Redacted,
                                applied_gen: target_gen,
                            },
                        );
                    }
                    None
                }
                (PrivacyMode::Restore, ApplyOutcome::Applied) => {
                    if entry.active
                        || entry.desired_gen != target_gen
                        || filter != FilterState::Restoring
                    {
                        return Some(entry.compromise(
                            token,
                            "Takeover resumed while recording privacy filters were restoring; recording discarded"
                                .into(),
                        ));
                    }
                    entry.recordings.insert(
                        token,
                        AttachedRecording::Live {
                            filter: FilterState::Normal,
                            applied_gen: target_gen,
                        },
                    );
                    None
                }
                (PrivacyMode::Restore, ApplyOutcome::Failed(error)) => Some(entry.compromise(
                    token,
                    format!("recording privacy restore failed ({error}); recording discarded"),
                )),
            }
        };
        if notify {
            self.changed.notify_all();
        }
        fail_reason
    }

    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.state.lock().entries.len()
    }
}

fn collect_unsettled(entry: &mut Entry, default_reason: &str) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    for (&token, rec) in &mut entry.recordings {
        match rec {
            AttachedRecording::Live {
                filter: FilterState::Redacted,
                ..
            }
            | AttachedRecording::Compromised { handled: true, .. } => {}
            AttachedRecording::Compromised {
                reason,
                handled: false,
            } => out.push((token, reason.clone())),
            AttachedRecording::Live { .. } => {
                let reason = default_reason.to_string();
                *rec = AttachedRecording::Compromised {
                    reason: reason.clone(),
                    handled: false,
                };
                out.push((token, reason));
            }
        }
    }
    out
}
