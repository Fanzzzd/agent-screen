use super::completion::{CallbackHandle, stop_stream};
use super::lifecycle::VideoControl;
use super::privacy::{ApplyOutcome, PrivacyMode, PrivacySnapshot, PrivacyTracker, WorkerDispatch};
use super::sound::SoundControl;
use crate::mac::screenshot::FilterPlan;
use agent_screen_model::model::DisplayId;
use parking_lot::Mutex;
use screencapturekit::prelude::*;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Bounded wait for synchronous Takeover blackout before Takeover input
/// forwards to the display. Exceeding this budget fails the recording closed
/// immediately rather than allowing unredacted Takeover frames or audio.
const BLACKOUT_SYNC_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(super) struct PrivacyTargets {
    pub(super) video: VideoControl,
    pub(super) sound_file: PathBuf,
    pub(super) sound: Option<SoundControl>,
}

/// Independent handle that arms delegate-side deletion and synchronously
/// unlinks a recording media file without waiting for stream teardown.
#[derive(Clone)]
pub(super) struct MediaDiscard {
    path: PathBuf,
    cb_handle: CallbackHandle,
}

impl MediaDiscard {
    pub(super) const fn new(path: PathBuf, cb_handle: CallbackHandle) -> Self {
        Self { path, cb_handle }
    }

    pub(super) fn discard_now(&self) {
        discard_compromised_file(&self.path, &self.cb_handle);
    }
}

static PRIVACY: PrivacyTracker = PrivacyTracker::new();
static PRIVACY_TARGETS: Mutex<BTreeMap<u64, PrivacyTargets>> = Mutex::new(BTreeMap::new());

#[cfg(test)]
#[derive(Clone)]
struct TestPrivacyTarget {
    privacy_failure: std::sync::Arc<Mutex<Option<String>>>,
    video: MediaDiscard,
    sound: Option<MediaDiscard>,
}

#[cfg(test)]
static TEST_PRIVACY_TARGETS: Mutex<BTreeMap<u64, TestPrivacyTarget>> = Mutex::new(BTreeMap::new());

const MAX_PENDING_FAIL_CLOSED_STOPS: usize = 64;

struct FailClosedStopJob {
    video_stream: SCStream,
    sound: Option<SoundControl>,
}

struct FailClosedStopWorker {
    tx: Option<mpsc::Sender<FailClosedStopJob>>,
    pending: Vec<FailClosedStopJob>,
}

static FAIL_CLOSED_STOP_WORKER: Mutex<FailClosedStopWorker> = Mutex::new(FailClosedStopWorker {
    tx: None,
    pending: Vec::new(),
});

fn enqueue_fail_closed_stop(id: DisplayId, video_stream: SCStream, sound: Option<SoundControl>) {
    let mut job = Some(FailClosedStopJob {
        video_stream,
        sound,
    });
    let mut evicted = None;
    {
        let mut worker = FAIL_CLOSED_STOP_WORKER.lock();
        if worker.tx.is_none() {
            let (tx, rx) = mpsc::channel::<FailClosedStopJob>();
            match std::thread::Builder::new()
                .name("recording-fail-closed-stop".into())
                .spawn(move || {
                    while let Ok(next) = rx.recv() {
                        let _ = stop_stream(&next.video_stream);
                        if let Some(sound) = next.sound {
                            sound.stop_capture_stream();
                        }
                    }
                }) {
                Ok(_) => worker.tx = Some(tx),
                Err(error) => {
                    tracing::warn!(
                        "recording of display {id}: failed to spawn fail-closed stop worker ({error}); retaining already-unlinked targets without blocking caller"
                    );
                }
            }
        }
        if let Some(tx) = worker.tx.clone() {
            let pending = std::mem::take(&mut worker.pending);
            let mut failed = Vec::new();
            let mut disconnected = false;
            for old in pending {
                if disconnected {
                    failed.push(old);
                } else if let Err(mpsc::SendError(old)) = tx.send(old) {
                    disconnected = true;
                    failed.push(old);
                }
            }
            if !disconnected
                && let Some(current) = job.take()
                && let Err(mpsc::SendError(current)) = tx.send(current)
            {
                disconnected = true;
                job = Some(current);
            }
            if disconnected {
                worker.tx = None;
                worker.pending = failed;
            }
        }
        if let Some(retained) = job {
            if worker.pending.len() >= MAX_PENDING_FAIL_CLOSED_STOPS {
                evicted = Some(worker.pending.remove(0));
            }
            worker.pending.push(retained);
        }
    }
    drop(evicted);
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
    if active {
        PRIVACY.wait_for_blackout(id, BLACKOUT_SYNC_TIMEOUT, fail_closed_privacy);
    }
}

pub(crate) fn clear_takeover(id: DisplayId) {
    PRIVACY.clear_display(id);
}

/// Register `targets` with `PRIVACY` BEFORE video capture starts. If Takeover
/// began after `capture_epoch`, immediately arm deletion and unlink both video
/// and sound files before returning `Err`.
pub(super) fn attach_before_start(
    id: DisplayId,
    token: u64,
    targets: PrivacyTargets,
    started_redacted: bool,
    capture_epoch: u64,
) -> Result<PendingPrivacyDrain, String> {
    PRIVACY_TARGETS.lock().insert(token, targets);
    match PRIVACY.try_attach_recording(id, token, started_redacted, capture_epoch) {
        Ok(dispatch) => Ok(PendingPrivacyDrain(
            (dispatch == WorkerDispatch::Spawn).then_some(id),
        )),
        Err(reason) => {
            let removed = PRIVACY_TARGETS.lock().remove(&token);
            if let Some(targets) = removed {
                discard_compromised_file(&targets.video.video, &targets.video.cb_handle);
                super::discard(&targets.sound_file);
            }
            Err(reason)
        }
    }
}

pub(super) fn attach_sound_control(token: u64, sound: SoundControl) -> bool {
    let mut targets = PRIVACY_TARGETS.lock();
    let Some(entry) = targets.get_mut(&token) else {
        return false;
    };
    entry.sound = Some(sound);
    true
}

pub(super) fn clear_sound_control(token: u64) {
    let _old = PRIVACY_TARGETS
        .lock()
        .get_mut(&token)
        .and_then(|entry| entry.sound.take());
}

pub(super) fn confirm_for_promote(id: DisplayId, token: u64) -> Result<(), String> {
    if let Some(reason) = PRIVACY.compromise_reason(id, token) {
        return Err(reason);
    }
    let video = PRIVACY_TARGETS
        .lock()
        .get(&token)
        .map(|entry| entry.video.clone());
    let Some(video) = video else {
        return Err("recording privacy registration was lost before promotion".into());
    };
    let failure = video.privacy_failure.lock().clone();
    if let Some(reason) = failure {
        return Err(reason);
    }
    if !video.running.load(Ordering::Acquire) {
        return Err("recording stream stopped before promotion".into());
    }
    Ok(())
}

pub(super) fn fail_closed_on_stop_failure(id: DisplayId, token: u64, reason: &str) {
    let _ = PRIVACY.mark_compromised(id, token, reason.to_string());
    fail_closed_privacy(id, token, reason);
    PRIVACY.mark_fail_closed_handled(id, token);
}

#[cfg(test)]
pub(super) fn is_attached(id: DisplayId, token: u64) -> bool {
    PRIVACY.is_attached(id, token)
}

#[cfg(test)]
pub(super) fn compromise_reason(id: DisplayId, token: u64) -> Option<String> {
    PRIVACY.compromise_reason(id, token)
}

#[cfg(test)]
pub(super) fn test_attach_token(id: DisplayId, token: u64) {
    let epoch = PRIVACY.snapshot(id).epoch;
    PRIVACY
        .try_attach_recording(id, token, false, epoch)
        .unwrap();
}

#[cfg(test)]
pub(super) fn test_attach_target(
    id: DisplayId,
    token: u64,
    privacy_failure: std::sync::Arc<Mutex<Option<String>>>,
    video: MediaDiscard,
    sound: Option<MediaDiscard>,
) {
    TEST_PRIVACY_TARGETS.lock().insert(
        token,
        TestPrivacyTarget {
            privacy_failure,
            video,
            sound,
        },
    );
    let epoch = PRIVACY.snapshot(id).epoch;
    PRIVACY
        .try_attach_recording(id, token, false, epoch)
        .unwrap();
}

#[cfg(test)]
pub(super) fn test_clear_display(id: DisplayId, token: u64) {
    let _ = detach_recording(id, token);
    PRIVACY.clear_display(id);
}

pub(super) fn detach_recording(id: DisplayId, token: u64) -> Option<String> {
    let reason = PRIVACY.detach_recording(id, token);
    let _removed = PRIVACY_TARGETS.lock().remove(&token);
    #[cfg(test)]
    let _test_removed = TEST_PRIVACY_TARGETS.lock().remove(&token);
    reason
}

/// Keeps a starting or stopping recording attached to `PRIVACY` until its
/// capture streams have actually stopped, while guaranteeing detachment on any
/// early return or panic unless handed off via `disarm`.
pub(super) struct PrivacyDetachGuard {
    id: DisplayId,
    token: u64,
    detached: bool,
}

impl PrivacyDetachGuard {
    pub(super) const fn new(id: DisplayId, token: u64) -> Self {
        Self {
            id,
            token,
            detached: false,
        }
    }

    pub(super) const fn id(&self) -> DisplayId {
        self.id
    }

    pub(super) const fn token(&self) -> u64 {
        self.token
    }

    pub(super) const fn is_detached(&self) -> bool {
        self.detached
    }

    pub(super) fn disarm(&mut self) {
        self.detached = true;
    }

    pub(super) fn take(&mut self) -> Option<Self> {
        if self.detached {
            return None;
        }
        self.detached = true;
        Some(Self::new(self.id, self.token))
    }

    pub(super) fn detach_now(&mut self) -> Option<String> {
        if self.detached {
            return None;
        }
        self.detached = true;
        detach_recording(self.id, self.token)
    }
}

impl Drop for PrivacyDetachGuard {
    fn drop(&mut self) {
        let _ = self.detach_now();
    }
}

fn spawn_worker(id: DisplayId) {
    let spawned = std::thread::Builder::new()
        .name(format!("recording-privacy-{id}"))
        .spawn(move || PRIVACY.drain(id, apply_privacy, fail_closed_privacy));
    if let Err(error) = spawned {
        tracing::warn!("recording of display {id}: failed to spawn privacy worker: {error}");
        for (token, reason) in PRIVACY.abort_worker(id) {
            fail_closed_privacy(id, token, &reason);
            PRIVACY.mark_fail_closed_handled(id, token);
        }
    }
}

pub(super) fn discard_compromised_file(path: &std::path::Path, cb_handle: &CallbackHandle) {
    cb_handle.arm_delete(path);
    super::discard(path);
}

#[cfg(test)]
fn fail_closed_test_target(token: u64, reason: &str) {
    let target = TEST_PRIVACY_TARGETS.lock().get(&token).cloned();
    if let Some(target) = target {
        target
            .privacy_failure
            .lock()
            .get_or_insert_with(|| reason.to_string());
        target.video.discard_now();
        if let Some(sound) = &target.sound {
            sound.discard_now();
        }
    }
}

pub(super) fn fail_closed_privacy(id: DisplayId, token: u64, reason: &str) {
    let targets = PRIVACY_TARGETS.lock().get(&token).cloned();
    let Some(targets) = targets else {
        #[cfg(test)]
        fail_closed_test_target(token, reason);
        return;
    };
    let PrivacyTargets {
        video,
        sound_file,
        sound,
    } = targets;
    tracing::warn!("recording of display {id}: failing closed: {reason}");
    video
        .privacy_failure
        .lock()
        .get_or_insert_with(|| reason.to_string());
    video.running.store(false, Ordering::Release);
    if let Some(sound) = &sound {
        sound.stop_polling();
    }
    // Unlink before stopping, so a blocked `stop_stream` or a crash never leaves
    // sensitive media paths on disk.
    discard_compromised_file(&video.video, &video.cb_handle);
    if let Some(sound) = &sound {
        sound.discard_file();
    } else {
        super::discard(&sound_file);
    }
    // Offload potentially blocking native `SCStream::stop_capture`
    // teardown to the shared background worker so synchronous
    // fail-closed paths (including `wait_for_blackout`) never block
    // Takeover past the 2 s budget, even if spawning fails.
    enqueue_fail_closed_stop(id, video.stream, sound);
}

fn apply_privacy(id: DisplayId, token: u64, mode: PrivacyMode) -> ApplyOutcome {
    let targets = PRIVACY_TARGETS.lock().get(&token).cloned();
    let Some(targets) = targets else {
        return ApplyOutcome::Failed(format!(
            "no attached recording target for display {id} privacy update"
        ));
    };
    match apply_video(&targets.video, mode) {
        ApplyOutcome::Applied => {}
        other => return other,
    }
    match targets.sound {
        None => ApplyOutcome::Applied,
        Some(sound) => {
            let res = match mode {
                PrivacyMode::Blackout => sound.mute(),
                PrivacyMode::Restore => sound.restore(),
                PrivacyMode::Refresh => Ok(()),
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
        return match mode {
            PrivacyMode::Refresh => ApplyOutcome::RestoreSkippedUnchanged,
            PrivacyMode::Blackout | PrivacyMode::Restore => {
                ApplyOutcome::Failed("recording stream is no longer running".into())
            }
        };
    }
    match mode {
        PrivacyMode::Blackout => {
            match apply_redacted_filter(video.id, &video.stream, &video.redacted, "video blackout")
            {
                Ok(()) => ApplyOutcome::Applied,
                Err(msg) => ApplyOutcome::Failed(msg),
            }
        }
        PrivacyMode::Restore => apply_normal(video, |why| {
            tracing::warn!(
                "recording of display {}: restoring video filter after Takeover failed: {why}",
                video.id
            );
        }),
        PrivacyMode::Refresh => {
            let started = Instant::now();
            match apply_normal(video, |why| {
                tracing::debug!("recording filter of display {} stays: {why}", video.id);
            }) {
                // ScreenCaptureKit answered: the filter stays as it was.
                ApplyOutcome::Failed(_) if answered(started.elapsed()) => {
                    ApplyOutcome::RestoreSkippedUnchanged
                }
                outcome => outcome,
            }
        }
    }
}

/// Whether an update that failed after `took` failed for good.
/// `update_content_filter` also fails when it stops waiting for macOS, which
/// may then still apply the filter.
fn answered(took: Duration) -> bool {
    screencapturekit::utils::completion::default_timeout().is_none_or(|limit| took < limit)
}

/// Apply the filter for `video`'s display as it is now.
fn apply_normal(video: &VideoControl, note: impl FnOnce(&str)) -> ApplyOutcome {
    let id = video.id;
    let (filter, plan) = match crate::mac::screenshot::filter(id) {
        Ok(made) => made,
        Err(error) => {
            note(&error);
            return ApplyOutcome::RestoreSkippedUnchanged;
        }
    };
    if !video.running.load(Ordering::Acquire) {
        return ApplyOutcome::Failed("recording stream stopped before its filter changed".into());
    }
    if PRIVACY.is_active(id) {
        return ApplyOutcome::RestoreSkippedUnchanged;
    }
    match video.stream.update_content_filter(&filter) {
        Ok(()) => {
            *video.plan.lock() = plan;
            ApplyOutcome::Applied
        }
        Err(error) => {
            let msg = error.to_string();
            note(&msg);
            ApplyOutcome::Failed(msg)
        }
    }
}

/// Whether any recording runs or starts.
pub(crate) fn recording_any() -> bool {
    !PRIVACY_TARGETS.lock().is_empty()
}

/// Leave out of every recording the status items and Red Glow windows that
/// appeared since its filter was made. Only asks: each display's privacy
/// worker makes the filters.
pub(crate) fn refresh_filters() {
    let videos: Vec<(u64, VideoControl)> = PRIVACY_TARGETS
        .lock()
        .iter()
        .map(|(&token, targets)| (token, targets.video.clone()))
        .collect();
    if videos.is_empty() {
        return;
    }
    let frames = crate::mac::cg::on_screen_frames_with_desktop();
    for (token, video) in videos {
        let plan = FilterPlan::read(video.id, &frames);
        if video.plan.lock().as_ref() != Some(&plan)
            && PRIVACY.refresh(video.id, token) == WorkerDispatch::Spawn
        {
            spawn_worker(video.id);
        }
    }
}

#[cfg(test)]
mod sync_and_cleanup_tests {
    use super::super::completion::CallbackHandle;
    use super::super::privacy::{ApplyOutcome, PrivacyMode, PrivacyTracker, WorkerDispatch};
    use super::super::state::Shared;
    use super::discard_compromised_file;
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn wait_for_blackout_blocks_until_blackout_applies_before_returning() {
        let tracker = PrivacyTracker::new();
        assert_eq!(
            tracker.try_attach_recording(51, 1, false, 0),
            Ok(WorkerDispatch::None)
        );
        assert_eq!(tracker.set_takeover(51, true), WorkerDispatch::Spawn);
        let applied = AtomicBool::new(false);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (returned_tx, returned_rx) = mpsc::channel();

        let tracker_ref = &tracker;
        let applied_ref = &applied;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                tracker_ref.drain(
                    51,
                    |_, tok, mode| {
                        assert_eq!((tok, mode), (1, PrivacyMode::Blackout));
                        started_tx.send(()).ok();
                        release_rx.recv().ok();
                        applied_ref.store(true, Ordering::Release);
                        ApplyOutcome::Applied
                    },
                    |_, _, _| panic!("blackout should succeed"),
                );
            });
            scope.spawn(move || {
                tracker_ref.wait_for_blackout(51, Duration::from_secs(2), |_, _, _| {
                    panic!("must not fail closed when blackout completes in time");
                });
                returned_tx.send(applied_ref.load(Ordering::Acquire)).ok();
            });
            started_rx.recv().unwrap();
            assert!(
                returned_rx.recv_timeout(Duration::from_millis(40)).is_err(),
                "wait_for_blackout must not return before blackout filter applies"
            );
            release_tx.send(()).ok();
            assert!(returned_rx.recv_timeout(Duration::from_secs(1)).unwrap());
        });
        assert!(tracker.detach_recording(51, 1).is_none());
    }

    #[test]
    fn wait_for_blackout_fails_closed_synchronously_on_timeout() {
        let tracker = PrivacyTracker::new();
        assert_eq!(
            tracker.try_attach_recording(52, 1, false, 0),
            Ok(WorkerDispatch::None)
        );
        assert_eq!(tracker.set_takeover(52, true), WorkerDispatch::Spawn);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let failed = Mutex::new(Vec::new());

        let tracker_ref = &tracker;
        let failed_ref = &failed;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                tracker_ref.drain(
                    52,
                    |_, _, _| {
                        entered_tx.send(()).ok();
                        release_rx.recv().ok();
                        ApplyOutcome::Applied
                    },
                    |_, tok, reason| failed_ref.lock().push((tok, reason.to_string())),
                );
            });
            entered_rx.recv().unwrap();
            tracker_ref.wait_for_blackout(52, Duration::from_millis(30), |_, tok, reason| {
                failed_ref.lock().push((tok, reason.to_string()));
            });
            assert!(
                !failed_ref.lock().is_empty(),
                "timeout must trigger synchronous fail-closed before Takeover proceeds"
            );
            release_tx.send(()).ok();
        });
        assert!(tracker.detach_recording(52, 1).is_some());
    }

    #[test]
    fn takeover_during_stop_before_capture_stops_still_enforces_privacy() {
        let shared: Shared<u32> = Shared::new();
        let tracker = PrivacyTracker::new();
        let ticket1 = shared.reserve(53).unwrap();
        let tok1 = ticket1.token;
        let epoch1 = tracker.snapshot(53).epoch;
        ticket1
            .promote_under_lock(1, |_| tracker.try_attach_recording(53, tok1, false, epoch1))
            .unwrap();
        drop(ticket1);

        // Main thread removes recording from registry without detaching privacy yet.
        let stopping = shared.take(53).expect("recording taken for stop");
        assert_eq!(stopping.token, tok1);

        // Concurrent successor recording starts while stopping recording's capture is still running.
        let ticket2 = shared.reserve(53).unwrap();
        let tok2 = ticket2.token;
        let epoch2 = tracker.snapshot(53).epoch;
        ticket2
            .promote_under_lock(2, |_| tracker.try_attach_recording(53, tok2, false, epoch2))
            .unwrap();
        drop(ticket2);

        // Takeover starts before stopping recording finishes stop_stream(): both tokens must be handled.
        assert_eq!(tracker.set_takeover(53, true), WorkerDispatch::Spawn);
        let seen = Mutex::new(Vec::new());
        let failed = Mutex::new(Vec::new());
        tracker.drain(
            53,
            |_, tok, mode| {
                seen.lock().push((tok, mode));
                if tok == tok1 {
                    ApplyOutcome::Failed("stopping stream already shutting down".into())
                } else {
                    ApplyOutcome::Applied
                }
            },
            |_, tok, reason| failed.lock().push((tok, reason.to_string())),
        );
        assert_eq!(
            *seen.lock(),
            vec![(tok1, PrivacyMode::Blackout), (tok2, PrivacyMode::Blackout)]
        );
        assert_eq!(failed.lock().len(), 1);
        assert_eq!(failed.lock()[0].0, tok1);

        // Stopping recording detaches only after capture stops, observing its compromise.
        assert!(tracker.detach_recording(53, tok1).is_some());
        drop(stopping);
        // Successor remains cleanly redacted and unaffected.
        assert!(tracker.detach_recording(53, tok2).is_none());
        let _ = shared.take(53);
        tracker.clear_display(53);
        assert_eq!(tracker.entry_count(), 0);
    }

    #[test]
    fn compromised_media_files_are_unlinked_immediately_and_finalization_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("sensitive.mp4");
        let sound = dir.path().join(".sensitive.sound.mov");
        fs_err::write(&video, b"video-bytes").unwrap();
        fs_err::write(&sound, b"sound-bytes").unwrap();

        let (video_sink, video_cb, _video_rx) = CallbackHandle::new();
        let (sound_sink, sound_cb, _sound_rx) = CallbackHandle::new();

        discard_compromised_file(&video, &video_cb);
        discard_compromised_file(&sound, &sound_cb);
        assert!(
            !video.exists(),
            "compromised video must be unlinked immediately"
        );
        assert!(
            !sound.exists(),
            "compromised sound must be unlinked immediately"
        );

        // Even if a late writer recreates the file before terminal callback, armed delete cleans it up.
        fs_err::write(&video, b"late-bytes").unwrap();
        video_sink.complete(Ok(()));
        sound_sink.complete(Ok(()));
        assert!(
            !video.exists(),
            "armed delegate callback must clean recreated file"
        );

        // Subsequent finalization discard calls remain idempotent when files are already gone.
        super::super::discard(&video);
        super::super::discard(&sound);
    }
}
