use super::RECORDINGS;
use super::lifecycle::Recording;
use super::privacy_runtime::{PrivacyDetachGuard, discard_compromised_file};
use super::sound::{Sound, StoppedSound, finish_sound, stop_sound_stream};
use super::state::InFlightGuard;
use agent_screen_model::recording_playback;
use parking_lot::{Condvar, Mutex};
use screencapturekit::prelude::SCStream;
use screencapturekit::recording_output::SCRecordingOutput;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

/// Deferred unlink state shared between teardown and the ScreenCaptureKit
/// delegate closures. Holds NO `mpsc::Sender`, so keeping a strong reference
/// here never prevents `finished` from disconnecting when an unstarted
/// `SCRecordingOutput` deallocates its delegate.
struct DeleteState {
    delete_on_terminal: Option<PathBuf>,
    terminal: bool,
}

type CallbackTxSlot = Mutex<Option<mpsc::Sender<Result<(), String>>>>;
type CallbackTx = Arc<CallbackTxSlot>;
type WeakCallbackTx = Weak<CallbackTxSlot>;

/// Shared inner state owned solely by delegate `CallbackSink` clones. When the
/// last `CallbackSink` drops (delegate deallocation without a terminal callback),
/// `Drop` unlinks any armed partial file BEFORE dropping `tx` (which signals
/// `Disconnected`), so even a delegate that deallocates after the 30 s cleanup
/// watcher exited can never strand a partial file.
struct CallbackSinkInner {
    tx: CallbackTx,
    delete: Arc<Mutex<DeleteState>>,
}

impl Drop for CallbackSinkInner {
    fn drop(&mut self) {
        let delete_path = {
            let mut guard = self.delete.lock();
            guard.terminal = true;
            guard.delete_on_terminal.take()
        };
        if let Some(path) = delete_path {
            super::discard(&path);
        }
    }
}

/// Delegate-owned completion sink passed into `RecordingCallbacks`. Dropping
/// the last `CallbackSink` (when an unstarted `SCRecordingOutput` deallocates)
/// unlinks any armed file and immediately drops the `mpsc::Sender` so
/// `finished` returns `Disconnected`.
#[derive(Clone)]
pub(super) struct CallbackSink(Arc<CallbackSinkInner>);

impl CallbackSink {
    pub(super) fn complete(&self, result: Result<(), String>) {
        let delete_path = {
            let mut guard = self.0.delete.lock();
            guard.terminal = true;
            guard.delete_on_terminal.take()
        };
        // Unlink any armed partial file BEFORE signaling `tx` so a watcher
        // awaiting `finished` never releases `InFlightGuard` before the unlink
        // finishes.
        if let Some(path) = delete_path {
            super::discard(&path);
        }
        let tx = self.0.tx.lock().take();
        if let Some(tx) = tx {
            // The receiver is gone when teardown gave up waiting.
            tx.send(result).ok();
        }
    }
}

/// Teardown-side handle to one `SCRecordingOutput`'s delegate state. Holds
/// only a `Weak` reference to `tx` so teardown never keeps the channel open
/// after an unstarted delegate deallocates, yet can still drop `tx` on timeout
/// even if ScreenCaptureKit 11's `ActiveRecordingDelegates` retains the
/// delegate.
#[derive(Clone)]
pub(super) struct CallbackHandle {
    tx: WeakCallbackTx,
    delete: Arc<Mutex<DeleteState>>,
}

impl CallbackHandle {
    pub(super) fn new() -> (CallbackSink, Self, mpsc::Receiver<Result<(), String>>) {
        let (tx, rx) = mpsc::channel();
        let tx_arc = Arc::new(Mutex::new(Some(tx)));
        let delete = Arc::new(Mutex::new(DeleteState {
            delete_on_terminal: None,
            terminal: false,
        }));
        let sink = CallbackSink(Arc::new(CallbackSinkInner {
            tx: tx_arc.clone(),
            delete: delete.clone(),
        }));
        let handle = Self {
            tx: Arc::downgrade(&tx_arc),
            delete,
        };
        (sink, handle, rx)
    }

    /// Arm unlink-on-terminal for `file`. Returns `true` if the delegate has
    /// already fired (in which case `file` was unlinked and the sender dropped).
    pub(super) fn arm_delete(&self, file: &Path) -> bool {
        let already_terminal = {
            let mut guard = self.delete.lock();
            if guard.terminal {
                guard.delete_on_terminal = None;
                true
            } else {
                guard.delete_on_terminal = Some(file.to_path_buf());
                false
            }
        };
        if already_terminal {
            self.release_sender();
            super::discard(file);
        }
        already_terminal
    }

    /// Drop the delegate's `mpsc::Sender` (if the delegate is still alive)
    /// without disarming `delete_on_terminal`.
    pub(super) fn release_sender(&self) {
        if let Some(tx) = self.tx.upgrade() {
            *tx.lock() = None;
        }
    }

    /// Release the sender and take any still-armed `delete_on_terminal` path
    /// (for the `Disconnected` branch, where no callback will ever fire).
    fn take_armed_delete(&self) -> Option<PathBuf> {
        self.release_sender();
        self.delete.lock().delete_on_terminal.take()
    }
}

/// Maximum time a deferred partial-cleanup watcher waits for a late
/// ScreenCaptureKit terminal delegate callback before dropping our `in_flight`
/// guard and channel sender so Quit/SIGTERM never waits indefinitely or
/// consumes the full 180 s budget when ScreenCaptureKit omits a callback.
const DEFERRED_CLEANUP_WAIT: Duration = Duration::from_secs(30);

/// Interactive wait for a normal `stop` / `end_display` call; if shutdown
/// (`stop_all`) is active or starts mid-wait, extends to the remaining writer
/// shutdown deadline so Quit never exits while an active writer is finalizing.
pub(super) const FINISH_WAIT: Duration = Duration::from_secs(5);

/// Maximum wait for `AVFoundation` audio/video passthrough muxing.
pub(super) const MUX_TIMEOUT: Duration = Duration::from_secs(60);

/// Minimum portion of `SHUTDOWN_WAIT` (180 s) reserved for audio/video
/// passthrough muxing (`CANCEL_MARGIN` = 2 s plus export + atomic rename) so
/// late sound callbacks are NOT discarded while plenty of mux time remains,
/// yet a stalled sound writer still yields before Quit expires.
pub(super) const MUX_SHUTDOWN_RESERVE: Duration = Duration::from_secs(5);

pub(super) fn writer_deadline_from(shutdown_deadline: Instant, reserve_mux: bool) -> Instant {
    if reserve_mux {
        shutdown_deadline
            .checked_sub(MUX_SHUTDOWN_RESERVE)
            .unwrap_or(shutdown_deadline)
    } else {
        shutdown_deadline
    }
}

pub(super) fn writer_shutdown_deadline(reserve_mux: bool) -> Option<Instant> {
    RECORDINGS
        .shutdown_deadline()
        .map(|dl| writer_deadline_from(dl, reserve_mux))
}

/// Wait on a channel `rx` for `interactive_wait`, automatically extending to
/// `shutdown_deadline()` whenever Quit is active or starts mid-wait. Checks
/// `try_recv()` first so an already-delivered item is never missed at deadline.
fn wait_for_channel_with<T>(
    rx: &mpsc::Receiver<T>,
    interactive_wait: Duration,
    shutdown_deadline: impl Fn() -> Option<Instant>,
) -> Result<T, mpsc::RecvTimeoutError> {
    let mut deadline = shutdown_deadline().unwrap_or_else(|| Instant::now() + interactive_wait);
    loop {
        match rx.try_recv() {
            Ok(v) => return Ok(v),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let now = Instant::now();
        if let Some(sd) = shutdown_deadline() {
            deadline = sd;
        }
        let Some(left) = deadline.checked_duration_since(now) else {
            return Err(mpsc::RecvTimeoutError::Timeout);
        };
        let received = rx.recv_timeout(left.min(Duration::from_millis(250)));
        if !matches!(received, Err(mpsc::RecvTimeoutError::Timeout)) {
            return received;
        }
    }
}

/// Wait for a recording delegate callback (`Ok`) or delegate deallocation
/// (`Err(Disconnected)`). Uses `interactive_wait` normally, and automatically
/// extends to `shutdown_deadline()` whenever Quit is active or starts mid-wait.
pub(super) fn wait_for_terminal_with(
    finished: &mpsc::Receiver<Result<(), String>>,
    interactive_wait: Duration,
    shutdown_deadline: impl Fn() -> Option<Instant>,
) -> Result<Result<(), String>, mpsc::RecvTimeoutError> {
    wait_for_channel_with(finished, interactive_wait, shutdown_deadline)
}

/// Wait for a deferred partial-cleanup watcher: bounded strictly by `max_wait`,
/// and also clamped by `shutdown_deadline()` if Quit is active with less time
/// remaining. Checks `try_recv()` first so an already-delivered callback or
/// already-disconnected delegate is never missed at the 30 s cutoff.
fn wait_for_deferred_with(
    finished: &mpsc::Receiver<Result<(), String>>,
    max_wait: Duration,
    shutdown_deadline: impl Fn() -> Option<Instant>,
) -> Result<Result<(), String>, mpsc::RecvTimeoutError> {
    let cap = Instant::now() + max_wait;
    loop {
        match finished.try_recv() {
            Ok(v) => return Ok(v),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let now = Instant::now();
        let deadline = shutdown_deadline().map_or(cap, |sd| sd.min(cap));
        let Some(left) = deadline.checked_duration_since(now) else {
            return Err(mpsc::RecvTimeoutError::Timeout);
        };
        let received = finished.recv_timeout(left.min(Duration::from_millis(250)));
        if !matches!(received, Err(mpsc::RecvTimeoutError::Timeout)) {
            return received;
        }
    }
}

/// Stop `stream`; returns `true` only when macOS confirmed `stop_capture`.
pub(super) fn stop_stream(stream: &SCStream) -> bool {
    if let Err(error) = stream.stop_capture() {
        tracing::debug!("recording: stopping the stream failed: {error:?}");
        return false;
    }
    true
}

/// Detach `output` from `stream`; false when macOS refused.
pub(super) fn detach_output(stream: &SCStream, output: &SCRecordingOutput) -> bool {
    if let Err(error) = stream.remove_recording_output(output) {
        tracing::debug!("recording: detaching the output failed: {error:?}");
        return false;
    }
    true
}

/// Stop a recording stream, detach its recording output (retrying once if the
/// first removal errored), drop our Rust `output` and `stream` handles so an
/// unstarted output immediately deallocates its delegate and closes `finished`,
/// and wait up to `drain` for either a terminal delegate callback (`Ok`) or
/// delegate deallocation (`Err(Disconnected)`). Returns `false` only on
/// `RecvTimeoutError::Timeout`, when a started writer is still finalizing.
fn stop_and_detach(
    stream: SCStream,
    output: SCRecordingOutput,
    finished: &mpsc::Receiver<Result<(), String>>,
    drain: Duration,
) -> bool {
    let _ = stop_stream(&stream);
    if !detach_output(&stream, &output) {
        let _ = stop_stream(&stream);
        detach_output(&stream, &output);
    }
    drop(output);
    drop(stream);
    !matches!(
        finished.recv_timeout(drain),
        Err(mpsc::RecvTimeoutError::Timeout)
    )
}

fn run_deferred_unlink(
    finished: &mpsc::Receiver<Result<(), String>>,
    file: &Path,
    cb_handle: &CallbackHandle,
    mut guard: InFlightGuard<'static, Recording>,
) {
    let cap = Instant::now() + DEFERRED_CLEANUP_WAIT;
    let outcome = loop {
        let outcome = match wait_for_deferred_with(finished, DEFERRED_CLEANUP_WAIT, || {
            RECORDINGS.shutdown_deadline()
        }) {
            Err(mpsc::RecvTimeoutError::Timeout) => match finished.try_recv() {
                Ok(v) => Ok(v),
                Err(mpsc::TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
                Err(mpsc::TryRecvError::Empty) => Err(mpsc::RecvTimeoutError::Timeout),
            },
            other => other,
        };
        if matches!(outcome, Err(mpsc::RecvTimeoutError::Timeout)) {
            match guard.finish_unless_shutting_down() {
                Ok(()) => {
                    cb_handle.release_sender();
                    tracing::warn!(
                        "recording deferred cleanup timed out after {} s without delegate callback for {}; releasing wait guard (any late callback or delegate drop will still unlink it)",
                        DEFERRED_CLEANUP_WAIT.as_secs(),
                        file.display()
                    );
                    return;
                }
                Err((kept, _)) => {
                    guard = kept;
                    continue;
                }
            }
        }
        break outcome;
    };
    match outcome {
        Ok(_) => {
            // `CallbackSink::complete` unlinked `file` before sending.
            cb_handle.release_sender();
            drop(guard);
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            if let Some(path) = cb_handle.take_armed_delete() {
                // Run `remove_file` on a detached helper so a stalled
                // filesystem can never hold `guard` past `cap` (or
                // `shutdown_deadline`), while still waiting for the
                // unlink to finish within the active shutdown budget.
                let (done_tx, done_rx) = mpsc::channel();
                let fallback_path = path.clone();
                let spawned = std::thread::Builder::new()
                    .name("recording-unlink".into())
                    .spawn(move || {
                        super::discard(&path);
                        // The watcher stops listening at its deadline.
                        done_tx.send(()).ok();
                    });
                if spawned.is_ok() {
                    loop {
                        if done_rx.try_recv().is_ok() {
                            break;
                        }
                        let deadline = RECORDINGS.shutdown_deadline().unwrap_or(cap);
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            match guard.finish_unless_shutting_down() {
                                Ok(()) => return,
                                Err((kept, _)) => {
                                    guard = kept;
                                    continue;
                                }
                            }
                        };
                        if !matches!(
                            done_rx.recv_timeout(left.min(Duration::from_millis(50))),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ) {
                            break;
                        }
                    }
                } else {
                    super::discard(&fallback_path);
                }
            }
            drop(guard);
        }
        Err(mpsc::RecvTimeoutError::Timeout) => unreachable!("handled in loop"),
    }
}

/// Hand an unconfirmed partial file to a strictly bounded background watcher
/// tracked in `in_flight` (holding NO `SCStream` / `SCRecordingOutput` and
/// making NO blocking native calls). On terminal callback, `CallbackSink::complete`
/// has already unlinked `file` BEFORE signaling `finished`, so the watcher
/// drops `InFlightGuard` immediately with zero post-wait unlink blocking.
/// On delegate deallocation (`Disconnected`), any remaining armed path unlinks
/// within the deadline (or after releasing `InFlightGuard` if at the deadline).
pub(super) fn defer_unlink_after_terminal(
    finished: mpsc::Receiver<Result<(), String>>,
    file: PathBuf,
    cb_handle: CallbackHandle,
    detach: Option<PrivacyDetachGuard>,
) {
    if cb_handle.arm_delete(&file) {
        drop(detach);
        return;
    }
    tracing::warn!(
        "recording teardown did not confirm delegate completion for {}; deferring partial cleanup for up to {} s",
        file.display(),
        DEFERRED_CLEANUP_WAIT.as_secs()
    );
    let in_flight = RECORDINGS.track_in_flight();
    let payload = Arc::new(Mutex::new(Some((
        finished, file, cb_handle, in_flight, detach,
    ))));
    let worker_payload = payload.clone();
    let spawned = std::thread::Builder::new()
        .name("recording-deferred-cleanup".into())
        .spawn(move || {
            if let Some((finished, file, cb_handle, guard, detach)) = worker_payload.lock().take() {
                run_deferred_unlink(&finished, &file, &cb_handle, guard);
                drop(detach);
            }
        });
    if spawned.is_err() {
        tracing::warn!("recording: failed to spawn deferred cleanup watcher; waiting inline");
        if let Some((finished, file, cb_handle, guard, detach)) = payload.lock().take() {
            run_deferred_unlink(&finished, &file, &cb_handle, guard);
            drop(detach);
        }
    }
}

/// Shared handoff between `finish()` / `defer_wait_after_terminal` and the
/// background sound-stop worker so a slow sound stop never blocks video/timeline
/// finalization and never leaks `.sound.mov` on timeout or spawn failure.
pub(super) enum SoundHandoff {
    Pending,
    /// Thread spawn failed: stop/detach the sound stream AFTER video teardown
    /// finishes (inside `claim_sound_handoff`) so a slow sound writer can
    /// never delay video teardown or timeline finalization.
    Inline(Sound),
    Ready(StoppedSound),
    Abandoned,
}

pub(super) type SoundHandoffSlot = Arc<(Mutex<SoundHandoff>, Condvar)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SoundStopStatus {
    Confirmed,
    Unconfirmed,
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StopConfirmation {
    DetachNow,
    KeepAttachedPendingSound,
    FailClosedKeepAttached,
}

pub(super) const fn evaluate_stop_confirmation(
    video_detached: bool,
    video_stopped: bool,
    sound_status: SoundStopStatus,
) -> StopConfirmation {
    if !(video_detached || video_stopped) || matches!(sound_status, SoundStopStatus::Unconfirmed) {
        StopConfirmation::FailClosedKeepAttached
    } else if matches!(sound_status, SoundStopStatus::Confirmed) {
        StopConfirmation::DetachNow
    } else {
        StopConfirmation::KeepAttachedPendingSound
    }
}

/// Wait up to `limit` for the background sound-stop worker to finish stopping
/// sound capture. Returns `Unconfirmed` if sound stop ran but neither output
/// removal nor `stop_capture` succeeded, and `Pending` if sound is still
/// capturing (`Pending` or `Inline`).
pub(super) fn wait_sound_capture_stopped(
    slot: &SoundHandoffSlot,
    limit: Duration,
) -> SoundStopStatus {
    let (lock, cv) = &**slot;
    let deadline = Instant::now() + limit;
    let mut state = lock.lock();
    loop {
        match &*state {
            SoundHandoff::Ready(stopped) => {
                return if stopped.capture_stop_confirmed {
                    SoundStopStatus::Confirmed
                } else {
                    SoundStopStatus::Unconfirmed
                };
            }
            SoundHandoff::Abandoned => return SoundStopStatus::Unconfirmed,
            SoundHandoff::Inline(_) => return SoundStopStatus::Pending,
            SoundHandoff::Pending => {
                if cv.wait_until(&mut state, deadline).timed_out() {
                    return match &*state {
                        SoundHandoff::Ready(stopped) if stopped.capture_stop_confirmed => {
                            SoundStopStatus::Confirmed
                        }
                        SoundHandoff::Ready(_) | SoundHandoff::Abandoned => {
                            SoundStopStatus::Unconfirmed
                        }
                        SoundHandoff::Pending | SoundHandoff::Inline(_) => SoundStopStatus::Pending,
                    };
                }
            }
        }
    }
}

pub(super) fn write_timeline_footer(
    writer: &mut BufWriter<std::fs::File>,
    video: &Path,
    seconds: f64,
    complete: bool,
) {
    if let Err(error) = writeln!(
        writer,
        "{}",
        recording_playback::timeline_end(seconds, complete)
    ) {
        tracing::warn!("timeline of {}: {error}", video.display());
    }
    if let Err(error) = writer.flush() {
        tracing::warn!("timeline footer flush: {error}");
    }
}

/// Claim and discard any sound track on a failed/timed-out video path,
/// waiting inline (bounded by `FINISH_WAIT` / `shutdown_deadline`) so
/// `.sound.mov` is unlinked before the caller's `InFlightGuard` drops.
/// Returns `true` when sound capture was confirmed stopped cleanly.
fn discard_sound_handoff(slot: &SoundHandoffSlot, video: &Path) -> bool {
    match claim_sound_handoff(slot, false) {
        Some(sound) => {
            let confirmed = sound.capture_stop_confirmed;
            let _ = finish_sound(sound, video, None, false);
            confirmed
        }
        None => false,
    }
}

/// Claim a stopped sound from `slot`, waiting up to `FINISH_WAIT` (or the
/// active shutdown deadline) and marking `Abandoned` on timeout so the worker
/// cleans up `.sound.mov` without leaking.
pub(super) fn claim_sound_handoff(slot: &SoundHandoffSlot, video_ok: bool) -> Option<StoppedSound> {
    let (lock, cv) = &**slot;
    let mut deadline =
        writer_shutdown_deadline(video_ok).unwrap_or_else(|| Instant::now() + FINISH_WAIT);
    let mut state = lock.lock();
    loop {
        if matches!(*state, SoundHandoff::Ready(_))
            && let SoundHandoff::Ready(sound) =
                std::mem::replace(&mut *state, SoundHandoff::Abandoned)
        {
            return Some(sound);
        }
        if matches!(*state, SoundHandoff::Inline(_))
            && let SoundHandoff::Inline(sound) =
                std::mem::replace(&mut *state, SoundHandoff::Abandoned)
        {
            drop(state);
            return Some(stop_sound_stream(sound));
        }
        if matches!(*state, SoundHandoff::Abandoned) {
            return None;
        }
        let now = Instant::now();
        if let Some(sd) = writer_shutdown_deadline(video_ok) {
            deadline = sd;
        }
        let Some(left) = deadline.checked_duration_since(now) else {
            *state = SoundHandoff::Abandoned;
            return None;
        };
        cv.wait_for(&mut state, left.min(Duration::from_millis(250)));
    }
}

pub(super) struct LateVideoState {
    pub(super) guard: InFlightGuard<'static, Recording>,
    pub(super) detach: PrivacyDetachGuard,
    pub(super) privacy_failure: Arc<Mutex<Option<String>>>,
    pub(super) finished: mpsc::Receiver<Result<(), String>>,
    pub(super) cb_handle: CallbackHandle,
    pub(super) video: PathBuf,
    pub(super) writer: BufWriter<std::fs::File>,
    pub(super) seconds: f64,
    pub(super) timeline_failed: bool,
    pub(super) sound_handoff: Option<SoundHandoffSlot>,
}

pub(super) fn finalize_late_video(mut state: LateVideoState, wait_limit: Duration) {
    let video_ok = loop {
        let outcome = wait_for_terminal_with(&state.finished, wait_limit, || {
            RECORDINGS.shutdown_deadline()
        });
        match outcome {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if RECORDINGS
                    .shutdown_deadline()
                    .is_some_and(|dl| Instant::now() < dl)
                {
                    continue;
                }
                if matches!(state.finished.try_recv(), Ok(Ok(()))) {
                    state.cb_handle.release_sender();
                    break true;
                }
                state.cb_handle.release_sender();
                tracing::warn!(
                    "late video writer for {} did not report completion before wait limit; discarding incomplete video",
                    state.video.display()
                );
                break false;
            }
            Ok(Ok(())) => {
                state.cb_handle.release_sender();
                break true;
            }
            _ => {
                state.cb_handle.release_sender();
                break false;
            }
        }
    };
    // Never merge audio after a video stop timeout; keep privacy attached until
    // sound capture has also stopped and its temporary file is unlinked.
    let sound_confirmed = state
        .sound_handoff
        .as_ref()
        .is_none_or(|slot| discard_sound_handoff(slot, &state.video));
    let late_tracker = state.detach.detach_now();
    let compromised =
        state.privacy_failure.lock().is_some() || late_tracker.is_some() || !sound_confirmed;
    if compromised || !video_ok {
        discard_compromised_file(&state.video, &state.cb_handle);
    }
    let complete = !state.timeline_failed && video_ok && !compromised;
    write_timeline_footer(&mut state.writer, &state.video, state.seconds, complete);
    drop(state.guard);
}

/// Hold `in_flight`, the privacy detach guard, the timeline `writer`, and any
/// `sound_handoff` for a video recording whose interactive 5 s wait timed out.
/// Audio is never merged on this path, privacy stays attached until sound
/// capture stops, and compromised or timed-out video files are unlinked.
#[expect(
    clippy::too_many_arguments,
    reason = "deferred recording cleanup threads channels, privacy guard, file path, and callbacks"
)]
pub(super) fn defer_wait_after_terminal(
    finished: mpsc::Receiver<Result<(), String>>,
    cb_handle: CallbackHandle,
    video: PathBuf,
    writer: BufWriter<std::fs::File>,
    seconds: f64,
    timeline_failed: bool,
    sound_handoff: Option<SoundHandoffSlot>,
    detach: PrivacyDetachGuard,
    privacy_failure: Arc<Mutex<Option<String>>>,
) {
    let guard = RECORDINGS.track_in_flight();
    let state_box = Arc::new(Mutex::new(Some(LateVideoState {
        guard,
        detach,
        privacy_failure,
        finished,
        cb_handle,
        video,
        writer,
        seconds,
        timeline_failed,
        sound_handoff,
    })));
    let worker_box = state_box.clone();
    let spawned = std::thread::Builder::new()
        .name("recording-late-video-wait".into())
        .spawn(move || {
            if let Some(state) = worker_box.lock().take() {
                finalize_late_video(state, DEFERRED_CLEANUP_WAIT);
            }
        });
    if spawned.is_err() {
        tracing::warn!("recording: failed to spawn late video watcher; finalizing inline");
        if let Some(mut state) = state_box.lock().take() {
            if let Some(slot) = &state.sound_handoff {
                let _ = discard_sound_handoff(slot, &state.video);
            }
            let _ = state.detach.detach_now();
            discard_compromised_file(&state.video, &state.cb_handle);
            state.cb_handle.release_sender();
            write_timeline_footer(&mut state.writer, &state.video, state.seconds, false);
            drop(state.guard);
        }
    }
}

/// Arm deletion and immediately unlink `file` before stopping an unpromoted
/// stream/output, then confirm delegate completion or defer finalization wait.
pub(super) fn cleanup_partial_output(
    stream: SCStream,
    output: SCRecordingOutput,
    finished: mpsc::Receiver<Result<(), String>>,
    cb_handle: CallbackHandle,
    file: PathBuf,
    drain: Duration,
) {
    discard_compromised_file(&file, &cb_handle);
    if stop_and_detach(stream, output, &finished, drain) {
        cb_handle.release_sender();
        super::discard(&file);
        return;
    }
    defer_unlink_after_terminal(finished, file, cb_handle, None);
}

pub(super) fn finish_sound_handoff(
    handoff: Option<SoundHandoffSlot>,
    video: &Path,
    video_began: Option<Instant>,
    video_ok: bool,
) -> (Vec<String>, Vec<String>, Option<String>) {
    match handoff {
        Some(slot) => match claim_sound_handoff(&slot, video_ok) {
            Some(sound) => finish_sound(sound, video, video_began, video_ok),
            None => (
                Vec::new(),
                Vec::new(),
                Some("the sound stream took too long to stop".into()),
            ),
        },
        None => (
            Vec::new(),
            Vec::new(),
            Some("the sound stream didn't start".into()),
        ),
    }
}

pub(super) fn discard_for_privacy(
    mut done: super::Done,
    reason: String,
    timed_out: bool,
    (finished, cb_handle, mut writer): (
        mpsc::Receiver<Result<(), String>>,
        CallbackHandle,
        BufWriter<std::fs::File>,
    ),
    (sound_handoff, video_began): (Option<SoundHandoffSlot>, Option<Instant>),
    detach: Option<PrivacyDetachGuard>,
) -> super::Done {
    discard_compromised_file(&done.video, &cb_handle);
    write_timeline_footer(&mut writer, &done.video, done.seconds, false);
    let (_, _, sound_problem) =
        finish_sound_handoff(sound_handoff, &done.video, video_began, false);
    if timed_out {
        defer_unlink_after_terminal(finished, done.video.clone(), cb_handle, detach);
    } else {
        cb_handle.release_sender();
        super::discard(&done.video);
        drop(detach);
    }
    done.problem = Some(reason);
    done.sound_problem = sound_problem;
    done
}
