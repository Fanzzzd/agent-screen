use super::completion::{
    CallbackHandle, FINISH_WAIT, SoundHandoff, SoundHandoffSlot, SoundStopStatus, StopConfirmation,
    claim_sound_handoff, cleanup_partial_output, defer_timeout_video, defer_unlink_after_terminal,
    detach_output, discard_for_privacy, evaluate_stop_confirmation, stop_stream,
    wait_for_terminal_with, wait_sound_capture_stopped, write_timeline_footer,
};
use super::privacy_runtime::{
    self, MediaDiscard, PrivacyDetachGuard, PrivacyTargets, discard_compromised_file,
    redacted_filter,
};
use super::setup::{
    abandon_timeline, apply_pre_start_privacy, capture_pixels, file_names, initial_video_stream,
    open_timeline, output_configuration, recording_callbacks,
};
use super::sound::{Sound, finish_sound, start_sound, stop_sound_stream};
use super::state::{Finishing, PromoteError};
use super::{Done, LONGEST, RECORDINGS, StartTicket, folder};
use crate::mac::screenshot::FilterPlan;
use agent_screen_model::model::DisplayId;
use agent_screen_model::recording_playback::{self, Size};
use parking_lot::{Condvar, Mutex};
use screencapturekit::prelude::*;
use screencapturekit::recording_output::SCRecordingOutput;
use serde_json::{Value, json};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct VideoControl {
    pub(super) id: DisplayId,
    pub(super) stream: SCStream,
    pub(super) video: PathBuf,
    pub(super) cb_handle: CallbackHandle,
    pub(super) redacted: SCContentFilter,
    /// What the applied normal filter leaves out, None when incomplete.
    pub(super) plan: Arc<Mutex<Option<FilterPlan>>>,
    pub(super) running: Arc<AtomicBool>,
    pub(super) privacy_failure: Arc<Mutex<Option<String>>>,
}

pub(super) struct Recording {
    sound: Option<Sound>,
    stream: SCStream,
    running: Arc<AtomicBool>,
    privacy_failure: Arc<Mutex<Option<String>>>,
    output: SCRecordingOutput,
    video: PathBuf,
    timeline: PathBuf,
    writer: BufWriter<std::fs::File>,
    logical: Size,
    codec: &'static str,
    timeline_failed: bool,
    /// When the first frame went into the video; offsets count from it.
    began: Arc<Mutex<Option<Instant>>>,
    finished: mpsc::Receiver<Result<(), String>>,
    cb_handle: CallbackHandle,
    actions: usize,
}

const CANCELLED: &str = "the recording was cancelled before it started";

fn register_pre_start_privacy(
    (id, token): (DisplayId, u64),
    (stream, plan): (&SCStream, Option<FilterPlan>),
    (redacted, cb_handle): (&SCContentFilter, &CallbackHandle),
    (video, sound_file): (&std::path::Path, &std::path::Path),
    (started_redacted, capture_epoch): (bool, u64),
    (running, privacy_failure): (&Arc<AtomicBool>, &Arc<Mutex<Option<String>>>),
) -> Result<PrivacyDetachGuard, String> {
    let targets = PrivacyTargets {
        video: VideoControl {
            id,
            stream: stream.clone(),
            video: video.to_path_buf(),
            cb_handle: cb_handle.clone(),
            redacted: redacted.clone(),
            plan: Arc::new(Mutex::new(plan)),
            running: running.clone(),
            privacy_failure: privacy_failure.clone(),
        },
        sound_file: sound_file.to_path_buf(),
        sound: None,
    };
    let pending_drain =
        privacy_runtime::attach_before_start(id, token, targets, started_redacted, capture_epoch)?;
    let guard = PrivacyDetachGuard::new(id, token);
    pending_drain.dispatch();
    Ok(guard)
}

fn pre_capture_abort(
    ticket: &StartTicket,
    running: &AtomicBool,
    privacy_failure: &Mutex<Option<String>>,
) -> Option<String> {
    if ticket.0.is_cancelled() {
        return Some(CANCELLED.into());
    }
    let failure = privacy_failure.lock().clone();
    if let Some(reason) = failure {
        return Some(reason);
    }
    if !running.load(Ordering::Acquire) {
        return Some("Takeover privacy failed closed before recording capture started".into());
    }
    None
}

/// Start recording the display reserved by `ticket`, whose label names the
/// files. Blocking.
pub(crate) fn start_reserved(
    ticket: StartTicket,
    label: &str,
) -> Result<(PathBuf, PathBuf, &'static str), String> {
    let id = ticket.0.id;
    if ticket.0.is_cancelled() {
        return Err(CANCELLED.into());
    }
    let folder = folder();
    fs_err::create_dir_all(&folder).map_err(|e| format!("can't make {}: {e}", folder.display()))?;
    let (video, sound_file, timeline) = file_names(&folder, label, id)?;

    let bounds = crate::mac::cg::display_bounds(id);
    let pixels = capture_pixels(id, bounds.width, bounds.height);
    let redacted = redacted_filter(id)?;
    let mut started_redacted = privacy_runtime::snapshot(id).active;
    let (stream, plan) = initial_video_stream(id, pixels, &redacted, started_redacted)?;
    let (output_configuration, codec) = output_configuration(&video)?;
    let began = Arc::new(Mutex::new(None));
    let (sink, cb_handle, finished) = CallbackHandle::new();
    let callbacks = recording_callbacks(id, &began, sink);
    let output = SCRecordingOutput::new_with_delegate(&output_configuration, callbacks)
        .ok_or("ScreenCaptureKit wouldn't make a recording output")?;
    stream
        .add_recording_output(&output)
        .map_err(|e| e.to_string())?;
    if ticket.0.is_cancelled() {
        detach_output(&stream, &output);
        return Err(CANCELLED.into());
    }
    let logical = Size {
        width: bounds.width,
        height: bounds.height,
    };
    let (writer, mut partial) = open_timeline(&timeline, &video, logical, pixels, codec)?;
    let capture_epoch = match apply_pre_start_privacy(id, &stream, &redacted, &mut started_redacted)
    {
        Ok(epoch) => epoch,
        Err(error) => {
            abandon_timeline(writer, &mut partial, &timeline);
            detach_output(&stream, &output);
            return Err(error);
        }
    };
    let token = ticket.0.token;
    let running = Arc::new(AtomicBool::new(true));
    let privacy_failure = Arc::new(Mutex::new(None));
    // Register with `PRIVACY` BEFORE starting video capture so any Takeover
    // during `start_capture()` or sound startup synchronously blacks out (or
    // fails closed) before Takeover input forwards.
    let mut startup_detach = match register_pre_start_privacy(
        (id, token),
        (&stream, plan),
        (&redacted, &cb_handle),
        (&video, &sound_file),
        (started_redacted, capture_epoch),
        (&running, &privacy_failure),
    ) {
        Ok(guard) => guard,
        Err(reason) => {
            abandon_timeline(writer, &mut partial, &timeline);
            detach_output(&stream, &output);
            return Err(reason);
        }
    };

    let start_abort = if let Some(reason) = pre_capture_abort(&ticket, &running, &privacy_failure) {
        Some(reason)
    } else {
        match stream.start_capture() {
            Err(error) => Some(error.to_string()),
            Ok(()) => pre_capture_abort(&ticket, &running, &privacy_failure),
        }
    };
    if let Some(reason) = start_abort {
        abandon_timeline(writer, &mut partial, &timeline);
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_handle,
            video,
            Duration::from_secs(5),
        );
        super::discard(&sound_file);
        return Err(reason);
    }
    let sound_muted = started_redacted || privacy_runtime::is_active(id);
    let sound = match start_sound(id, token, &sound_file, redacted, sound_muted, &running) {
        Ok(sound) => Some(sound),
        Err(error) => {
            tracing::warn!("recording of display {id} has no sound: {error}");
            None
        }
    };
    tracing::info!(
        "recording display {id} to {}, selected codec {codec}; hardware encoder use is unverified",
        video.display()
    );
    let recording = Recording {
        sound,
        stream,
        running,
        privacy_failure,
        output,
        video: video.clone(),
        timeline: timeline.clone(),
        writer,
        logical,
        codec,
        timeline_failed: false,
        began,
        finished,
        cb_handle,
        actions: 0,
    };
    promote_or_discard(
        ticket,
        recording,
        &sound_file,
        &mut partial,
        &mut startup_detach,
    )?;
    stop_when_forgotten(id, token);
    Ok((video, timeline, codec))
}

fn promote_or_discard(
    ticket: StartTicket,
    recording: Recording,
    sound_file: &std::path::Path,
    partial: &mut super::PartialFiles,
    startup_detach: &mut PrivacyDetachGuard,
) -> Result<(), String> {
    let (id, token) = (ticket.0.id, ticket.0.token);
    if let Err(err) = ticket.0.promote_under_lock(recording, |_| {
        privacy_runtime::confirm_for_promote(id, token)
    }) {
        let (recording, reason) = match err {
            PromoteError::Cancelled(r) => (r, CANCELLED.into()),
            PromoteError::Rejected { recording, reason } => (recording, reason),
        };
        discard(recording);
        super::discard(sound_file);
        partial.keep();
        return Err(reason);
    }
    startup_detach.disarm();
    partial.keep();
    drop(ticket);
    Ok(())
}

fn stop_when_forgotten(id: DisplayId, token: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(LONGEST);
        if let Some(active) = RECORDINGS.take_token(id, token) {
            tracing::info!(
                "recording of display {id} reached {} min; stopping it",
                LONGEST.as_secs() / 60
            );
            finish(active);
        }
    });
}

/// Tear down a recording that was cancelled before it became active: stop
/// video and sound streams in parallel, then delete partial files nobody was
/// told about (including `.sound.mov` even if `start_sound` returned `Err`
/// after a native start timeout). Runs while the `Ticket` still holds
/// `in_flight > 0`.
fn discard(recording: Recording) {
    let Recording {
        sound,
        stream,
        running,
        output,
        video,
        timeline,
        writer,
        finished,
        cb_handle,
        ..
    } = recording;
    running.store(false, Ordering::Release);
    std::thread::scope(|scope| {
        let sound_handle = sound.map(|sound| {
            scope.spawn(move || {
                sound.running.store(false, Ordering::Release);
                cleanup_partial_output(
                    sound.stream,
                    sound.output,
                    sound.finished,
                    sound.cb_handle,
                    sound.file,
                    Duration::from_secs(5),
                );
            })
        });
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_handle,
            video,
            Duration::from_secs(5),
        );
        if let Some(handle) = sound_handle
            && handle.join().is_err()
        {
            tracing::warn!("recording: the sound cleanup thread panicked");
        }
    });
    drop(writer);
    super::discard(&timeline);
}

fn begin_sound_stop(sound: Sound) -> SoundHandoffSlot {
    // Stop the sound follower immediately BEFORE spawning so even if
    // thread creation fails, the follower exits and releases its stream
    // clone instead of polling forever.
    sound.running.store(false, Ordering::Release);
    let slot: SoundHandoffSlot = Arc::new((Mutex::new(SoundHandoff::Pending), Condvar::new()));
    let worker_slot = slot.clone();
    let stop_guard = RECORDINGS.track_in_flight();
    let sound_box = Arc::new(Mutex::new(Some((sound, stop_guard))));
    let worker_sound = sound_box.clone();
    let spawned = std::thread::Builder::new()
        .name("recording-sound-stop".into())
        .spawn(move || {
            let taken = worker_sound.lock().take();
            let Some((sound, stop_guard)) = taken else {
                return;
            };
            let stopped = stop_sound_stream(sound);
            let (lock, cv) = &*worker_slot;
            let abandoned = {
                let mut state = lock.lock();
                if let SoundHandoff::Abandoned(privacy) = &mut *state {
                    Some((stopped, privacy.take()))
                } else {
                    *state = SoundHandoff::Ready(stopped);
                    cv.notify_all();
                    None
                }
            };
            if let Some((orphaned, abandoned_privacy)) = abandoned {
                // `finish()` already timed out waiting for sound stop;
                // immediately arm+unlink and hold any retained privacy guard
                // BEFORE dropping `stop_guard` so `in_flight` never dips to 0.
                discard_compromised_file(&orphaned.file, &orphaned.cb_handle);
                let detach =
                    abandoned_privacy.map(|(id, token)| PrivacyDetachGuard::new(id, token));
                defer_unlink_after_terminal(
                    orphaned.finished,
                    orphaned.file,
                    orphaned.cb_handle,
                    detach,
                );
            }
            drop(stop_guard);
        });
    if spawned.is_err() {
        let pending = sound_box.lock().take();
        if let Some((sound, stop_guard)) = pending {
            // Defer `stop_sound_stream` until AFTER video teardown (inside
            // `claim_sound_handoff`) because `remove_recording_output` can
            // block waiting on the sound writer's terminal callback.
            let (lock, cv) = &*slot;
            *lock.lock() = SoundHandoff::Inline(sound);
            cv.notify_all();
            drop(stop_guard);
        }
        tracing::warn!(
            "recording: failed to spawn background sound stop thread; deferring sound teardown until after video"
        );
    }
    slot
}

fn wait_for_video(
    finished: &mpsc::Receiver<Result<(), String>>,
    stream: SCStream,
    output: SCRecordingOutput,
    began: &Mutex<Option<Instant>>,
    last_clock: f64,
) -> (Result<Result<(), String>, mpsc::RecvTimeoutError>, f64) {
    let started = began.lock().is_some();
    // Video always gets the full shutdown deadline (never cut short at 115 s
    // by the audio mux reserve) so a late-finishing video still produces a
    // complete MP4 + timeline footer (and still muxes with an already-ready
    // sound track in the remaining shutdown budget).
    let (mut video_wait, seconds) = if !started {
        // Capture never reported a first frame: drop `output` and `stream`
        // before waiting so an unstarted output immediately deallocates its
        // delegate (`Err(Disconnected)`) instead of waiting out the budget.
        drop(output);
        drop(stream);
        let wait = wait_for_terminal_with(finished, FINISH_WAIT, || RECORDINGS.shutdown_deadline());
        (wait, last_clock)
    } else {
        let wait = wait_for_terminal_with(finished, FINISH_WAIT, || RECORDINGS.shutdown_deadline());
        let seconds = recorded_seconds(began, &output)
            .unwrap_or(last_clock)
            .max(last_clock);
        drop(output);
        drop(stream);
        (wait, seconds)
    };
    // If Quit set a shutdown deadline right as the interactive 5 s wait
    // expired, extend the wait directly rather than dropping the writer.
    if matches!(video_wait, Err(mpsc::RecvTimeoutError::Timeout))
        && RECORDINGS
            .shutdown_deadline()
            .is_some_and(|dl| Instant::now() < dl)
    {
        video_wait =
            wait_for_terminal_with(finished, FINISH_WAIT, || RECORDINGS.shutdown_deadline());
    }
    (video_wait, seconds)
}

fn recorded_seconds(began: &Mutex<Option<Instant>>, output: &SCRecordingOutput) -> Option<f64> {
    (*began.lock())?;
    output
        .recorded_duration()
        .as_seconds()
        .filter(|t| t.is_finite() && *t >= 0.0)
}

fn finalize_sound_and_timeline(
    (id, token): (DisplayId, u64),
    done: &mut Done,
    (sound_handoff, sound_discard): (Option<SoundHandoffSlot>, Option<MediaDiscard>),
    detach: &mut PrivacyDetachGuard,
    privacy_failure: &Mutex<Option<String>>,
    writer: &mut BufWriter<std::fs::File>,
    (video_began, timeline_failed, problem): (Option<Instant>, bool, Option<String>),
) {
    let Some(slot) = sound_handoff else {
        if let Some(sound) = &sound_discard {
            sound.discard_now();
        }
        write_timeline_footer(
            writer,
            &done.video,
            done.seconds,
            !timeline_failed && problem.is_none(),
        );
        done.problem = problem;
        done.sound_problem = Some("the sound stream didn't start".into());
        return;
    };
    if problem.is_some()
        && let Some(sound) = &sound_discard
    {
        sound.discard_now();
    }
    let abandoned_privacy = (!detach.is_detached()).then_some((id, token));
    let claimed = claim_sound_handoff(&slot, problem.is_none(), abandoned_privacy);
    let sound_unconfirmed = claimed.as_ref().is_none_or(|s| !s.capture_stop_confirmed);
    let mut sound_detach = None;
    let unconfirmed_reason = if sound_unconfirmed {
        if let Some(sound) = &sound_discard {
            sound.discard_now();
        }
        let reason =
            "recording sound capture did not confirm stop; recording discarded to protect privacy";
        privacy_runtime::fail_closed_on_stop_failure(id, token, reason);
        if claimed.is_some() {
            sound_detach = detach.take();
        } else {
            detach.disarm();
        }
        Some(reason.to_string())
    } else {
        None
    };
    let late_tracker = if sound_unconfirmed {
        None
    } else {
        detach.detach_now()
    };
    let existing_privacy_failure = privacy_failure.lock().clone();
    if let Some(reason) = existing_privacy_failure
        .or(late_tracker)
        .or(unconfirmed_reason)
    {
        super::discard(&done.video);
        if let Some(sound) = &sound_discard {
            sound.discard_now();
        }
        write_timeline_footer(writer, &done.video, done.seconds, false);
        done.sound_problem = claimed.map_or_else(
            || Some("the sound stream took too long to stop".into()),
            |sound| finish_sound(sound, &done.video, video_began, false, sound_detach).2,
        );
        done.problem = Some(reason);
        return;
    }
    write_timeline_footer(
        writer,
        &done.video,
        done.seconds,
        !timeline_failed && problem.is_none(),
    );
    let (heard, left_out, sound_problem) = match claimed {
        Some(sound) => finish_sound(sound, &done.video, video_began, problem.is_none(), None),
        None => (
            Vec::new(),
            Vec::new(),
            Some("the sound stream took too long to stop".into()),
        ),
    };
    done.problem = problem;
    done.heard = heard;
    done.left_out = left_out;
    done.sound_problem = sound_problem;
}

fn stop_capture_and_detach_if_confirmed(
    id: DisplayId,
    token: u64,
    stream: &SCStream,
    output: &SCRecordingOutput,
    sound_handoff: Option<&SoundHandoffSlot>,
    detach: &mut PrivacyDetachGuard,
) -> Option<String> {
    let video_detached = detach_output(stream, output);
    let video_stopped = stop_stream(stream);
    let sound_status = match sound_handoff {
        None => SoundStopStatus::Confirmed,
        Some(slot) => wait_sound_capture_stopped(slot, Duration::from_millis(100)),
    };
    match evaluate_stop_confirmation(video_detached, video_stopped, sound_status) {
        StopConfirmation::DetachNow => detach.detach_now(),
        StopConfirmation::KeepAttachedPendingSound => None,
        StopConfirmation::FailClosedKeepAttached => {
            let reason =
                "recording capture did not confirm stop; recording discarded to protect privacy";
            privacy_runtime::fail_closed_on_stop_failure(id, token, reason);
            None
        }
    }
}

pub(super) struct PostVideoStop {
    pub(super) id: DisplayId,
    pub(super) token: u64,
    pub(super) done: Done,
    pub(super) video_wait: Result<Result<(), String>, mpsc::RecvTimeoutError>,
    pub(super) finished: mpsc::Receiver<Result<(), String>>,
    pub(super) cb_handle: CallbackHandle,
    pub(super) writer: BufWriter<std::fs::File>,
    pub(super) video_began: Option<Instant>,
    pub(super) timeline_failed: bool,
    pub(super) sound_handoff: Option<SoundHandoffSlot>,
    pub(super) sound_discard: Option<MediaDiscard>,
    pub(super) detach: PrivacyDetachGuard,
    pub(super) privacy_failure: Arc<Mutex<Option<String>>>,
    pub(super) tracker_failure: Option<String>,
}

pub(super) fn finish_post_video(ctx: PostVideoStop) -> Done {
    let PostVideoStop {
        id,
        token,
        mut done,
        video_wait,
        finished,
        cb_handle,
        mut writer,
        video_began,
        timeline_failed,
        sound_handoff,
        sound_discard,
        mut detach,
        privacy_failure,
        tracker_failure,
    } = ctx;
    // Clone before branching so the `MutexGuard` drops before entering
    // `discard_for_privacy` (which can reenter `fail_closed_privacy`).
    let existing_privacy_failure = privacy_failure.lock().clone();
    if let Some(reason) = existing_privacy_failure.or(tracker_failure) {
        let keep_detach = (!detach.is_detached()).then_some(detach);
        return discard_for_privacy(
            done,
            reason,
            matches!(video_wait, Err(mpsc::RecvTimeoutError::Timeout)),
            (finished, cb_handle, writer),
            (sound_handoff, sound_discard, video_began),
            keep_detach,
        );
    }
    let problem = match video_wait {
        Ok(Ok(())) => {
            cb_handle.release_sender();
            None
        }
        Ok(Err(error)) => {
            cb_handle.release_sender();
            Some(error)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            cb_handle.release_sender();
            Some("the video stream never started".into())
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let shutdown_expired = RECORDINGS
                .shutdown_deadline()
                .is_some_and(|dl| Instant::now() >= dl);
            if !shutdown_expired {
                return defer_timeout_video(
                    id,
                    done,
                    (finished, cb_handle, writer),
                    (sound_handoff, sound_discard),
                    detach,
                );
            }
            discard_compromised_file(&done.video, &cb_handle);
            if let Some(sound) = &sound_discard {
                sound.discard_now();
            }
            cb_handle.release_sender();
            Some("the video took more than 5 s to finish writing".into())
        }
    };
    finalize_sound_and_timeline(
        (id, token),
        &mut done,
        (sound_handoff, sound_discard),
        &mut detach,
        &privacy_failure,
        &mut writer,
        (video_began, timeline_failed, problem),
    );
    done
}

pub(super) fn finish(mut active: Finishing<'_, Recording>) -> Done {
    let id = active.id;
    let token = active.token;
    let mut detach = PrivacyDetachGuard::new(id, token);
    let Recording {
        sound,
        stream,
        running,
        privacy_failure,
        output,
        video,
        timeline,
        mut writer,
        codec,
        mut timeline_failed,
        began,
        finished,
        cb_handle,
        actions,
        ..
    } = active.take_recording();
    running.store(false, Ordering::Release);
    let last_clock = recorded_seconds(&began, &output).unwrap_or(0.0);
    let sound_discard = sound
        .as_ref()
        .map(|s| MediaDiscard::new(s.file.clone(), s.cb_handle.clone()));
    let sound_handoff = sound.map(begin_sound_stop);
    let tracker_failure = stop_capture_and_detach_if_confirmed(
        id,
        token,
        &stream,
        &output,
        sound_handoff.as_ref(),
        &mut detach,
    );
    let (video_wait, seconds) = wait_for_video(&finished, stream, output, &began, last_clock);
    if let Err(error) = writer.flush() {
        timeline_failed = true;
        tracing::warn!("timeline flush: {error}");
    }
    let video_began = *began.lock();
    let done = Done {
        codec,
        video,
        timeline,
        seconds,
        actions,
        problem: None,
        heard: Vec::new(),
        left_out: Vec::new(),
        sound_problem: None,
    };
    let done = finish_post_video(PostVideoStop {
        id,
        token,
        done,
        video_wait,
        finished,
        cb_handle,
        writer,
        video_began,
        timeline_failed,
        sound_handoff,
        sound_discard,
        detach,
        privacy_failure,
        tracker_failure,
    });
    if done.problem.as_deref() != Some("the video took more than 5 s to finish writing") {
        tracing::info!(
            "recorded display {id}: {:.1} s, {} actions, sound of {:?}, {}",
            done.seconds,
            done.actions,
            done.heard,
            done.video.display()
        );
    }
    done
}

fn append(recording: &mut Recording, event: &Value) {
    if let Err(error) = writeln!(recording.writer, "{event}") {
        recording.timeline_failed = true;
        tracing::warn!("timeline of {}: {error}", recording.video.display());
    }
}

pub(crate) fn note(id: DisplayId, mut event: Value) {
    RECORDINGS.with_active(id, |recording| {
        let action = event["action"].as_str();
        let Some(time) = recorded_seconds(&recording.began, &recording.output) else {
            return;
        };
        if action == Some("takeoverStart")
            && let Some(hidden) = recording_playback::pointer_event(
                Some(time),
                None,
                recording.logical,
                recording.logical,
                false,
            )
        {
            append(recording, &hidden);
        }
        if let Value::Object(map) = &mut event {
            map.insert("t".into(), json!(time));
        }
        append(recording, &event);
        recording.actions += 1;
    });
}

/// Resolved agent points from this display's existing control path only.
/// User input during Takeover is unknown, so it is hidden, not synthesized.
pub(crate) fn pointer(
    id: DisplayId,
    point: (f64, f64),
    current: (f64, f64),
    click: bool,
    active_agent: bool,
) {
    RECORDINGS.with_active(id, |recording| {
        let logical = recording.logical;
        if let Some(event) = recording_playback::agent_pointer_event(
            active_agent,
            || recorded_seconds(&recording.began, &recording.output),
            point,
            Size {
                width: current.0,
                height: current.1,
            },
            logical,
            click,
        ) {
            append(recording, &event);
        }
    });
}
