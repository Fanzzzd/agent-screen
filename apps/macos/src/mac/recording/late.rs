use super::RECORDINGS;
use super::completion::{
    CallbackHandle, DEFERRED_CLEANUP_WAIT, FINISH_WAIT, SoundHandoffSlot, claim_sound_handoff,
    defer_unlink_after_terminal, wait_for_terminal_with, write_timeline_footer,
};
use super::lifecycle::Recording;
use super::privacy_runtime::{
    PrivacyDetachGuard, discard_compromised_file, fail_closed_on_stop_failure,
};
use super::sound::finish_sound_with_wait;
use super::state::InFlightGuard;
use parking_lot::Mutex;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const SOUND_UNCONFIRMED_LATE_REASON: &str =
    "recording sound capture did not confirm stop during deferred cleanup; recording discarded";
const VIDEO_UNCONFIRMED_LATE_REASON: &str =
    "late video writer did not confirm completion; recording discarded";

pub(super) struct LateVideoState {
    pub(super) guard: InFlightGuard<'static, Recording>,
    pub(super) detach: PrivacyDetachGuard,
    pub(super) finished: mpsc::Receiver<Result<(), String>>,
    pub(super) cb_handle: CallbackHandle,
    pub(super) video: PathBuf,
    pub(super) writer: BufWriter<std::fs::File>,
    pub(super) seconds: f64,
    pub(super) sound_handoff: Option<SoundHandoffSlot>,
}

fn settle_late_sound_and_privacy(
    state: &mut LateVideoState,
    video_terminated: bool,
    sound_wait: Duration,
) {
    let abandoned_privacy = (video_terminated && !state.detach.is_detached())
        .then_some((state.detach.id(), state.detach.token()));
    let Some(slot) = state.sound_handoff.as_ref() else {
        if video_terminated {
            let _ = state.detach.detach_now();
        } else if !state.detach.is_detached() {
            fail_closed_on_stop_failure(
                state.detach.id(),
                state.detach.token(),
                VIDEO_UNCONFIRMED_LATE_REASON,
            );
            state.detach.disarm();
        }
        return;
    };
    match claim_sound_handoff(slot, false, abandoned_privacy) {
        Some(sound) if sound.capture_stop_confirmed => {
            let _ = finish_sound_with_wait(sound, &state.video, None, false, None, sound_wait);
            if video_terminated {
                let _ = state.detach.detach_now();
            } else if !state.detach.is_detached() {
                fail_closed_on_stop_failure(
                    state.detach.id(),
                    state.detach.token(),
                    VIDEO_UNCONFIRMED_LATE_REASON,
                );
                state.detach.disarm();
            }
        }
        Some(sound) => {
            if !state.detach.is_detached() {
                fail_closed_on_stop_failure(
                    state.detach.id(),
                    state.detach.token(),
                    SOUND_UNCONFIRMED_LATE_REASON,
                );
            }
            let sound_detach = if video_terminated {
                state.detach.take()
            } else {
                state.detach.disarm();
                None
            };
            let _ =
                finish_sound_with_wait(sound, &state.video, None, false, sound_detach, sound_wait);
        }
        None => {
            if !state.detach.is_detached() {
                fail_closed_on_stop_failure(
                    state.detach.id(),
                    state.detach.token(),
                    SOUND_UNCONFIRMED_LATE_REASON,
                );
                state.detach.disarm();
            }
        }
    }
}

pub(super) fn finalize_late_video(state: LateVideoState, wait_limit: Duration) {
    finalize_late_video_with_sound_wait(state, wait_limit, FINISH_WAIT);
}

pub(super) fn finalize_late_video_with_sound_wait(
    mut state: LateVideoState,
    wait_limit: Duration,
    sound_wait: Duration,
) {
    // Immediately arm delegate deletion and synchronously unlink the timed-out
    // video BEFORE entering the up-to-30 s wait loop.
    discard_compromised_file(&state.video, &state.cb_handle);
    let video_terminated = loop {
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
                let terminated =
                    !matches!(state.finished.try_recv(), Err(mpsc::TryRecvError::Empty));
                state.cb_handle.release_sender();
                if !terminated {
                    tracing::warn!(
                        "late video writer for {} did not report completion before wait limit; discarding incomplete video",
                        state.video.display()
                    );
                }
                break terminated;
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                state.cb_handle.release_sender();
                break true;
            }
        }
    };
    // Never merge audio after a video stop timeout; retain privacy fail-closed
    // whenever sound capture stop remains unconfirmed.
    settle_late_sound_and_privacy(&mut state, video_terminated, sound_wait);
    discard_compromised_file(&state.video, &state.cb_handle);
    write_timeline_footer(&mut state.writer, &state.video, state.seconds, false);
    drop(state.guard);
}

/// Immediately arm deletion and unlink a timed-out video, then hold `in_flight`,
/// the privacy detach guard, the timeline `writer`, and any `sound_handoff`
/// until delegate termination. Audio is never merged on this path, and privacy
/// stays retained fail-closed whenever capture termination is unconfirmed.
pub(super) fn defer_wait_after_terminal(
    finished: mpsc::Receiver<Result<(), String>>,
    cb_handle: CallbackHandle,
    video: PathBuf,
    writer: BufWriter<std::fs::File>,
    seconds: f64,
    sound_handoff: Option<SoundHandoffSlot>,
    detach: PrivacyDetachGuard,
) {
    discard_compromised_file(&video, &cb_handle);
    let guard = RECORDINGS.track_in_flight();
    let state_box = Arc::new(Mutex::new(Some(LateVideoState {
        guard,
        detach,
        finished,
        cb_handle,
        video,
        writer,
        seconds,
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
            let video_terminated =
                !matches!(state.finished.try_recv(), Err(mpsc::TryRecvError::Empty));
            settle_late_sound_and_privacy(&mut state, video_terminated, FINISH_WAIT);
            discard_compromised_file(&state.video, &state.cb_handle);
            state.cb_handle.release_sender();
            write_timeline_footer(&mut state.writer, &state.video, state.seconds, false);
            drop(state.guard);
        }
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
    mut detach: Option<PrivacyDetachGuard>,
) -> super::Done {
    discard_compromised_file(&done.video, &cb_handle);
    write_timeline_footer(&mut writer, &done.video, done.seconds, false);
    let abandoned_privacy = if timed_out {
        None
    } else {
        detach
            .as_ref()
            .filter(|g| !g.is_detached())
            .map(|g| (g.id(), g.token()))
    };
    let (sound_problem, sound_unconfirmed) = match sound_handoff {
        Some(slot) => match claim_sound_handoff(&slot, false, abandoned_privacy) {
            Some(sound) => {
                let confirmed = sound.capture_stop_confirmed;
                let sound_detach = if !confirmed && !timed_out {
                    detach.as_mut().and_then(PrivacyDetachGuard::take)
                } else {
                    None
                };
                let (_, _, problem) = finish_sound_with_wait(
                    sound,
                    &done.video,
                    video_began,
                    false,
                    sound_detach,
                    FINISH_WAIT,
                );
                (problem, !confirmed)
            }
            None => (Some("the sound stream took too long to stop".into()), true),
        },
        None => (Some("the sound stream didn't start".into()), false),
    };
    if sound_unconfirmed
        && let Some(guard) = detach.as_mut()
        && !guard.is_detached()
    {
        fail_closed_on_stop_failure(guard.id(), guard.token(), SOUND_UNCONFIRMED_LATE_REASON);
        guard.disarm();
    }
    if timed_out {
        let video_detach = if sound_unconfirmed { None } else { detach };
        defer_unlink_after_terminal(finished, done.video.clone(), cb_handle, video_detach);
    } else {
        cb_handle.release_sender();
        super::discard(&done.video);
        drop(detach);
    }
    done.problem = Some(reason);
    done.sound_problem = sound_problem;
    done
}
