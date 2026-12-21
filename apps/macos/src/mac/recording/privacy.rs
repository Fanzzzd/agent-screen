use super::RECORDINGS;
use super::completion::stop_stream;
use super::lifecycle::VideoControl;
use agent_screen_model::model::DisplayId;
use parking_lot::Mutex;
use screencapturekit::prelude::*;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrivacyMode {
    Blackout,
    Restore,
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

#[must_use]
pub(super) struct PendingPrivacyDrain(Option<DisplayId>);

impl PendingPrivacyDrain {
    pub(super) fn dispatch(self) {
        if let Some(id) = self.0 {
            spawn_worker(id);
        }
    }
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
    RestoreSkippedUnchanged,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordingAttachment {
    Detached,
    Live {
        token: u64,
        filter: FilterState,
    },
    Compromised {
        token: u64,
        reason: String,
        handled: bool,
    },
}

impl RecordingAttachment {
    const fn is_detached(&self) -> bool {
        matches!(self, Self::Detached)
    }

    const fn token(&self) -> Option<u64> {
        match *self {
            Self::Detached => None,
            Self::Live { token, .. } | Self::Compromised { token, .. } => Some(token),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    active: bool,
    recording: RecordingAttachment,
    desired_gen: u64,
    applied_gen: u64,
    worker_running: bool,
}

impl Entry {
    const fn new(active: bool) -> Self {
        Self {
            active,
            recording: RecordingAttachment::Detached,
            desired_gen: 0,
            applied_gen: 0,
            worker_running: false,
        }
    }

    const fn can_prune(&self) -> bool {
        !self.active
            && self.recording.is_detached()
            && !self.worker_running
            && self.applied_gen == self.desired_gen
    }

    fn compromise(&mut self, token: u64, reason: String) -> String {
        self.recording = RecordingAttachment::Compromised {
            token,
            reason: reason.clone(),
            handled: true,
        };
        reason
    }
}

enum DrainStep {
    Apply {
        token: u64,
        target_gen: u64,
        mode: PrivacyMode,
    },
    FailClosed {
        token: u64,
        target_gen: u64,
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
        }
    }

    pub(super) fn is_active(&self, id: DisplayId) -> bool {
        self.state.lock().entries.get(&id).is_some_and(|e| e.active)
    }

    pub(super) fn allows_sound_polling(&self, id: DisplayId) -> bool {
        let state = self.state.lock();
        state.entries.get(&id).is_some_and(|e| {
            !e.active
                && matches!(
                    e.recording,
                    RecordingAttachment::Live {
                        filter: FilterState::Normal,
                        ..
                    }
                )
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
            match (&mut entry.recording, active) {
                (
                    RecordingAttachment::Live {
                        token,
                        filter: FilterState::Normal | FilterState::Restoring,
                    },
                    true,
                ) => {
                    let token = *token;
                    entry.recording = RecordingAttachment::Live {
                        token,
                        filter: FilterState::BlackoutPending,
                    };
                }
                (
                    RecordingAttachment::Live {
                        token,
                        filter: FilterState::BlackoutPending,
                    },
                    false,
                ) => {
                    let token = *token;
                    entry.recording = RecordingAttachment::Compromised {
                        token,
                        reason: "Takeover ended before recording privacy blackout could be applied; recording discarded".into(),
                        handled: false,
                    };
                }
                _ => {}
            }
            entry.desired_gen = entry.desired_gen.wrapping_add(1);
            if entry.worker_running {
                return WorkerDispatch::None;
            }
            entry.worker_running = true;
            return WorkerDispatch::Spawn;
        }
        if !active {
            return WorkerDispatch::None;
        }
        state.bump_epoch(id);
        let mut entry = Entry::new(true);
        entry.desired_gen = 1;
        entry.worker_running = true;
        state.entries.insert(id, entry);
        WorkerDispatch::Spawn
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
        entry.recording = RecordingAttachment::Live {
            token,
            filter: initial,
        };

        let dispatch = if entry.active == started_redacted {
            entry.applied_gen = entry.desired_gen;
            WorkerDispatch::None
        } else {
            entry.desired_gen = entry.desired_gen.wrapping_add(1);
            if entry.worker_running {
                WorkerDispatch::None
            } else {
                entry.worker_running = true;
                WorkerDispatch::Spawn
            }
        };
        Ok(dispatch)
    }

    pub(super) fn detach_recording(&self, id: DisplayId, token: u64) -> Option<String> {
        let mut state = self.state.lock();
        let entry = state.entries.get_mut(&id)?;
        if entry.recording.token() != Some(token) {
            return None;
        }
        let prev = std::mem::replace(&mut entry.recording, RecordingAttachment::Detached);
        entry.applied_gen = entry.desired_gen;
        let reason = match prev {
            RecordingAttachment::Compromised { reason, .. } => Some(reason),
            RecordingAttachment::Live {
                filter: FilterState::BlackoutPending,
                ..
            } => Some(
                "recording stopped while Takeover privacy blackout was still pending; recording discarded"
                    .into(),
            ),
            RecordingAttachment::Live {
                filter: FilterState::Restoring,
                ..
            } if entry.active => Some(
                "recording stopped during Takeover while privacy restore was in flight; recording discarded"
                    .into(),
            ),
            RecordingAttachment::Detached | RecordingAttachment::Live { .. } => None,
        };
        if entry.can_prune() {
            state.entries.remove(&id);
        }
        reason
    }

    pub(super) fn clear_display(&self, id: DisplayId) {
        let mut state = self.state.lock();
        if let Some(entry) = state.entries.get_mut(&id) {
            entry.active = false;
            entry.desired_gen = entry.applied_gen;
            if entry.can_prune() {
                state.entries.remove(&id);
            }
        }
    }

    pub(super) fn abort_worker(&self, id: DisplayId) -> Option<(u64, String)> {
        let mut state = self.state.lock();
        let entry = state.entries.get_mut(&id)?;
        entry.worker_running = false;
        let fail_closed = match &mut entry.recording {
            RecordingAttachment::Compromised {
                token,
                reason,
                handled,
            } => {
                *handled = true;
                Some((*token, reason.clone()))
            }
            RecordingAttachment::Live { token, filter }
                if entry.active
                    || matches!(
                        *filter,
                        FilterState::BlackoutPending | FilterState::Restoring
                    ) =>
            {
                let token = *token;
                let reason = entry.compromise(
                    token,
                    "recording privacy worker failed to start during Takeover; recording discarded"
                        .into(),
                );
                Some((token, reason))
            }
            RecordingAttachment::Detached | RecordingAttachment::Live { .. } => None,
        };
        if entry.can_prune() {
            state.entries.remove(&id);
        }
        fail_closed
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
            let next = self.next_step(id);
            let Some(step) = next else {
                guard.armed = false;
                return;
            };
            match step {
                DrainStep::FailClosed {
                    token,
                    target_gen,
                    reason,
                } => {
                    fail_closed(id, token, &reason);
                    let mut state = self.state.lock();
                    if let Some(entry) = state.entries.get_mut(&id)
                        && let RecordingAttachment::Compromised {
                            token: current,
                            handled,
                            ..
                        } = &mut entry.recording
                        && *current == token
                    {
                        entry.applied_gen = target_gen;
                        *handled = true;
                    }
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
                    }
                }
            }
        }
    }

    fn next_step(&self, id: DisplayId) -> Option<DrainStep> {
        let mut state = self.state.lock();
        let entry = state.entries.get_mut(&id)?;
        if let RecordingAttachment::Compromised {
            token,
            reason,
            handled: false,
        } = &entry.recording
        {
            return Some(DrainStep::FailClosed {
                token: *token,
                target_gen: entry.desired_gen,
                reason: reason.clone(),
            });
        }
        if entry.applied_gen != entry.desired_gen {
            if let RecordingAttachment::Live { token, filter } = &mut entry.recording {
                let token = *token;
                let mode = if entry.active {
                    PrivacyMode::Blackout
                } else {
                    if *filter == FilterState::Redacted {
                        *filter = FilterState::Restoring;
                    }
                    PrivacyMode::Restore
                };
                return Some(DrainStep::Apply {
                    token,
                    target_gen: entry.desired_gen,
                    mode,
                });
            }
            entry.applied_gen = entry.desired_gen;
        }
        entry.worker_running = false;
        if entry.can_prune() {
            state.entries.remove(&id);
        }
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
        let mut state = self.state.lock();
        let entry = state.entries.get_mut(&id)?;
        let RecordingAttachment::Live {
            token: current,
            filter,
        } = entry.recording
        else {
            return None;
        };
        if current != token {
            return None;
        }
        entry.applied_gen = target_gen;
        match (mode, outcome) {
            (PrivacyMode::Blackout, ApplyOutcome::Applied) => {
                entry.recording = RecordingAttachment::Live {
                    token,
                    filter: FilterState::Redacted,
                };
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
                    entry.recording = RecordingAttachment::Live {
                        token,
                        filter: FilterState::Redacted,
                    };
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
                entry.recording = RecordingAttachment::Live {
                    token,
                    filter: FilterState::Normal,
                };
                None
            }
            (PrivacyMode::Restore, ApplyOutcome::Failed(error)) => Some(entry.compromise(
                token,
                format!("recording privacy restore failed ({error}); recording discarded"),
            )),
        }
    }

    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.state.lock().entries.len()
    }
}

static PRIVACY: PrivacyTracker = PrivacyTracker::new();

pub(super) fn redacted_filter_for(display: &SCDisplay) -> Result<SCContentFilter, String> {
    SCContentFilter::create()
        .with_display(display)
        .with_including_applications(&[], &[])
        .build()
        .map_err(|e| e.to_string())
}

pub(super) fn redacted_filter(id: DisplayId) -> Result<SCContentFilter, String> {
    let content = SCShareableContent::create()
        .with_on_screen_windows_only(true)
        .get()
        .map_err(|e| format!("could not list displays: {e}"))?;
    let display = content
        .displays()
        .into_iter()
        .find(|d| d.display_id() == id)
        .ok_or("the display isn't listed for capture")?;
    redacted_filter_for(&display)
}

pub(super) fn is_active(id: DisplayId) -> bool {
    PRIVACY.is_active(id)
}

pub(super) fn allows_sound_polling(id: DisplayId) -> bool {
    PRIVACY.allows_sound_polling(id)
}

pub(super) fn snapshot(id: DisplayId) -> PrivacySnapshot {
    PRIVACY.snapshot(id)
}

pub(crate) fn set_takeover(id: DisplayId, active: bool) {
    if PRIVACY.set_takeover(id, active) == WorkerDispatch::Spawn {
        spawn_worker(id);
    }
}

pub(crate) fn clear_takeover(id: DisplayId) {
    PRIVACY.clear_display(id);
}

pub(super) fn try_attach_for_promote(
    id: DisplayId,
    token: u64,
    started_redacted: bool,
    capture_epoch: u64,
) -> Result<PendingPrivacyDrain, String> {
    let dispatch = PRIVACY.try_attach_recording(id, token, started_redacted, capture_epoch)?;
    Ok(PendingPrivacyDrain(
        (dispatch == WorkerDispatch::Spawn).then_some(id),
    ))
}

pub(super) fn detach_recording(id: DisplayId, token: u64) -> Option<String> {
    PRIVACY.detach_recording(id, token)
}

fn spawn_worker(id: DisplayId) {
    let spawned = std::thread::Builder::new()
        .name(format!("recording-privacy-{id}"))
        .spawn(move || PRIVACY.drain(id, apply_privacy, fail_closed_privacy));
    if let Err(error) = spawned {
        tracing::warn!("recording of display {id}: failed to spawn privacy worker: {error}");
        if let Some((token, reason)) = PRIVACY.abort_worker(id) {
            fail_closed_privacy(id, token, &reason);
        }
    }
}

fn fail_closed_privacy(id: DisplayId, token: u64, reason: &str) {
    let Some((video, sound)) = RECORDINGS.with_active_token(id, token, |r| r.privacy_targets())
    else {
        return;
    };
    tracing::warn!("recording of display {id}: failing closed: {reason}");
    video
        .privacy_failure
        .lock()
        .get_or_insert_with(|| reason.to_string());
    video.running.store(false, Ordering::Release);
    stop_stream(&video.stream);
    if let Some(sound) = sound {
        sound.halt();
    }
}

fn apply_privacy(id: DisplayId, token: u64, mode: PrivacyMode) -> ApplyOutcome {
    let Some((video, sound)) = RECORDINGS.with_active_token(id, token, |r| r.privacy_targets())
    else {
        return ApplyOutcome::Failed("no active recording target for privacy update".into());
    };
    match apply_video(&video, mode) {
        ApplyOutcome::Applied => {}
        other => return other,
    }
    match sound {
        None => ApplyOutcome::Applied,
        Some(sound) => {
            let res = match mode {
                PrivacyMode::Blackout => sound.mute(),
                PrivacyMode::Restore => sound.restore(),
            };
            match res {
                Ok(()) => ApplyOutcome::Applied,
                Err(error) => ApplyOutcome::Failed(error),
            }
        }
    }
}

pub(super) fn apply_redacted_filter(
    id: DisplayId,
    stream: &SCStream,
    cached: &SCContentFilter,
    label: &str,
) -> Result<(), String> {
    if let Err(first) = stream.update_content_filter(cached) {
        redacted_filter(id)
            .and_then(|fresh| {
                stream
                    .update_content_filter(&fresh)
                    .map_err(|e| e.to_string())
            })
            .map_err(|retry| {
                let msg = format!("{label} failed ({first}; retry: {retry})");
                tracing::warn!("recording of display {id}: {msg}");
                msg
            })?;
    }
    Ok(())
}

fn apply_video(video: &VideoControl, mode: PrivacyMode) -> ApplyOutcome {
    if !video.running.load(Ordering::Acquire) {
        return ApplyOutcome::Failed("recording stream is no longer running".into());
    }
    if mode == PrivacyMode::Blackout {
        return match apply_redacted_filter(
            video.id,
            &video.stream,
            &video.redacted,
            "video blackout",
        ) {
            Ok(()) => ApplyOutcome::Applied,
            Err(msg) => ApplyOutcome::Failed(msg),
        };
    }
    let filter = match crate::mac::screenshot::filter(video.id) {
        Ok((filter, _)) => filter,
        Err(error) => {
            tracing::warn!(
                "recording of display {}: restoring video filter after Takeover failed: {error}",
                video.id
            );
            return ApplyOutcome::RestoreSkippedUnchanged;
        }
    };
    if !video.running.load(Ordering::Acquire) {
        return ApplyOutcome::Failed(
            "recording stream stopped before restoring video filter".into(),
        );
    }
    if PRIVACY.is_active(video.id) {
        return ApplyOutcome::RestoreSkippedUnchanged;
    }
    match video.stream.update_content_filter(&filter) {
        Ok(()) => ApplyOutcome::Applied,
        Err(error) => {
            let msg = error.to_string();
            tracing::warn!(
                "recording of display {}: applying restored video filter failed: {msg}",
                video.id
            );
            ApplyOutcome::Failed(msg)
        }
    }
}
