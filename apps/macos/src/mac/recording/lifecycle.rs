use super::completion::{
    CallbackHandle, FINISH_WAIT, SoundHandoff, SoundHandoffSlot, claim_sound_handoff,
    cleanup_partial_output, defer_unlink_after_terminal, defer_wait_after_terminal, detach_output,
    discard_for_privacy, stop_stream, wait_for_terminal_with, wait_sound_capture_stopped,
    write_timeline_footer,
};
use super::privacy_runtime::{self, PrivacyDetachGuard, redacted_filter};
use super::sound::{Sound, SoundControl, finish_sound, start_sound, stop_sound_stream};
use super::state::{Finishing, PromoteError};
use super::{Done, LONGEST, PartialFiles, RECORDINGS, StartTicket, folder};
use agent_screen_model::model::DisplayId;
use agent_screen_model::recording_playback::{self, Size};
use fs_err::os::unix::fs::OpenOptionsExt as _;
use parking_lot::{Condvar, Mutex};
use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutput, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use serde_json::{Value, json};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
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
    pub(super) running: Arc<AtomicBool>,
    pub(super) privacy_failure: Arc<Mutex<Option<String>>>,
}

pub(super) struct Recording {
    id: DisplayId,
    sound: Option<Sound>,
    stream: SCStream,
    redacted: SCContentFilter,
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

impl Recording {
    pub(super) fn privacy_targets(&self) -> (VideoControl, Option<SoundControl>) {
        (
            VideoControl {
                id: self.id,
                stream: self.stream.clone(),
                video: self.video.clone(),
                cb_handle: self.cb_handle.clone(),
                redacted: self.redacted.clone(),
                running: self.running.clone(),
                privacy_failure: self.privacy_failure.clone(),
            },
            self.sound.as_ref().map(Sound::control),
        )
    }
}

const CANCELLED: &str = "the recording was cancelled before it started";

fn initial_video_stream(
    id: DisplayId,
    pixels: (u32, u32),
    redacted: &SCContentFilter,
    started_redacted: bool,
) -> Result<SCStream, String> {
    let filter = if started_redacted {
        redacted.clone()
    } else {
        crate::mac::screenshot::filter(id)?.0
    };
    let configuration = SCStreamConfiguration::new()
        .with_width(pixels.0)
        .with_height(pixels.1)
        .with_pixel_format(PixelFormat::BGRA)
        .with_minimum_frame_interval(&CMTime::new(1, 30))
        .with_shows_cursor(false)
        .with_queue_depth(6);
    SCStream::new(&filter, &configuration).map_err(|e| e.to_string())
}

fn apply_pre_start_privacy(
    id: DisplayId,
    stream: &SCStream,
    redacted: &SCContentFilter,
    started_redacted: &mut bool,
) -> Result<u64, String> {
    let snap = privacy_runtime::snapshot(id);
    if !*started_redacted && snap.active {
        stream
            .update_content_filter(redacted)
            .map_err(|e| format!("Takeover privacy blackout before recording start failed: {e}"))?;
        *started_redacted = true;
    }
    Ok(snap.epoch)
}

fn recording_startup_compromised(
    id: DisplayId,
    started_redacted: bool,
    capture_epoch: u64,
) -> bool {
    !started_redacted && privacy_runtime::snapshot(id).epoch != capture_epoch
}

fn recording_callbacks(
    id: DisplayId,
    began: &Arc<Mutex<Option<Instant>>>,
    sink: super::completion::CallbackSink,
) -> RecordingCallbacks {
    let failed_sink = sink.clone();
    let start_mark = began.clone();
    RecordingCallbacks::new()
        .on_start(move || {
            start_mark.lock().get_or_insert_with(Instant::now);
        })
        .on_fail(move |error| {
            tracing::warn!("recording of display {id} failed: {error}");
            failed_sink.complete(Err(error));
        })
        .on_finish(move || {
            sink.complete(Ok(()));
        })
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
    let stream = initial_video_stream(id, pixels, &redacted, started_redacted)?;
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
    let start_abort = match stream.start_capture() {
        Err(error) => Some(error.to_string()),
        Ok(()) if ticket.0.is_cancelled() => Some(CANCELLED.into()),
        Ok(()) if recording_startup_compromised(id, started_redacted, capture_epoch) => Some(
            "Takeover started while recording was initializing; recording aborted to protect privacy"
                .into(),
        ),
        Ok(()) => None,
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
        return Err(reason);
    }
    let sound = match start_sound(id, &sound_file, redacted.clone(), started_redacted) {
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
        id,
        sound,
        stream,
        redacted,
        running: Arc::new(AtomicBool::new(true)),
        privacy_failure: Arc::new(Mutex::new(None)),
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
    let token = ticket.0.token;
    let pending_drain = match ticket.0.promote_under_lock(recording, |rec| {
        privacy_runtime::try_attach_for_promote(
            id,
            token,
            rec.privacy_targets(),
            started_redacted,
            capture_epoch,
        )
    }) {
        Ok(drain) => drain,
        Err(err) => {
            let (recording, reason) = match err {
                PromoteError::Cancelled(r) => (r, CANCELLED.into()),
                PromoteError::Rejected { recording, reason } => (recording, reason),
            };
            discard(recording);
            partial.keep();
            return Err(reason);
        }
    };
    pending_drain.dispatch();
    partial.keep();
    // Stop a forgotten recording, if it is still this one.
    drop(ticket);
    stop_when_forgotten(id, token);
    Ok((video, timeline, codec))
}

fn abandon_timeline(writer: BufWriter<std::fs::File>, partial: &mut PartialFiles, timeline: &Path) {
    drop(writer);
    partial.keep();
    super::discard(timeline);
}

fn file_names(
    folder: &Path,
    label: &str,
    id: DisplayId,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let stamp = chrono_like_stamp();
    let name: String = label
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(60)
        .collect();
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let base = format!("{name} {stamp}-{id}-{unique}");
    Ok((
        folder.join(format!("{base}.mp4")),
        folder.join(format!(".{base}.sound.mov")),
        folder.join(format!("{base}.timeline.jsonl")),
    ))
}

fn capture_pixels(id: DisplayId, width: f64, height: f64) -> (u32, u32) {
    let points = (crate::num::trunc_u32(width), crate::num::trunc_u32(height));
    // Test builds may record at one pixel per point, to compare the cost.
    if cfg!(debug_assertions) && std::env::var("AGENTSCREEN_RECORD_SCALE").as_deref() == Ok("1") {
        return points;
    }
    crate::mac::cg::pixel_size(id).unwrap_or(points)
}

fn output_configuration(
    video: &Path,
) -> Result<(SCRecordingOutputConfiguration, &'static str), String> {
    let output_configuration = SCRecordingOutputConfiguration::new().map_err(|e| e.to_string())?;
    let codecs = output_configuration.available_video_codecs();
    let identifiers = codecs
        .iter()
        .map(SCRecordingOutputCodec::identifier)
        .collect::<Vec<_>>();
    let codec = recording_playback::preferred_codec(&identifiers)
        .ok_or("ScreenCaptureKit lists neither HEVC nor H.264 for recording")?;
    if !output_configuration
        .available_output_file_types()
        .contains(&SCRecordingOutputFileType::MP4)
    {
        return Err("ScreenCaptureKit does not list MP4 recording support".into());
    }
    let selected = if codec == "hvc1" {
        SCRecordingOutputCodec::HEVC
    } else {
        SCRecordingOutputCodec::H264
    };
    let configured = output_configuration
        .with_output_url(video)
        .map_err(|e| e.to_string())?
        .with_video_codec(selected)
        .with_output_file_type(SCRecordingOutputFileType::MP4);
    Ok((configured, codec))
}

fn open_timeline(
    timeline: &Path,
    video: &Path,
    logical: Size,
    pixels: (u32, u32),
    codec: &str,
) -> Result<(BufWriter<std::fs::File>, PartialFiles), String> {
    let file = fs_err::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(timeline)
        .map_err(|e| format!("can't write {}: {e}", timeline.display()))?
        .into_file();
    // Armed right after `create_new` (and before `writer` so drop closes the fd
    // before removing the file) so a write or flush failure never leaves an
    // incomplete timeline behind.
    let partial = PartialFiles(vec![timeline.to_path_buf(), video.to_path_buf()]);
    let mut writer = BufWriter::new(file);
    writeln!(
        writer,
        "{}",
        recording_playback::metadata(
            logical,
            Size {
                width: f64::from(pixels.0),
                height: f64::from(pixels.1)
            },
            agent_screen_model::model::shot_scale((logical.width, logical.height)),
            codec
        )
    )
    .map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())?;
    Ok((writer, partial))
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
            let Some((sound, stop_guard)) = worker_sound.lock().take() else {
                return;
            };
            let stopped = stop_sound_stream(sound);
            let (lock, cv) = &*worker_slot;
            let abandoned = {
                let mut state = lock.lock();
                if let SoundHandoff::Abandoned = *state {
                    Some(stopped)
                } else {
                    *state = SoundHandoff::Ready(stopped);
                    cv.notify_all();
                    None
                }
            };
            if let Some(orphaned) = abandoned {
                // `finish()` already timed out waiting for sound stop; arm
                // delegate-confirmed unlink BEFORE dropping `stop_guard`
                // so `in_flight` never dips to 0 during handoff.
                defer_unlink_after_terminal(orphaned.finished, orphaned.file, orphaned.cb_handle);
            }
            drop(stop_guard);
        });
    if spawned.is_err() {
        if let Some((sound, stop_guard)) = sound_box.lock().take() {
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
    done: &mut Done,
    sound_handoff: Option<SoundHandoffSlot>,
    detach: &mut PrivacyDetachGuard,
    privacy_failure: &Mutex<Option<String>>,
    writer: &mut BufWriter<std::fs::File>,
    (video_began, timeline_failed, problem): (Option<Instant>, bool, Option<String>),
) {
    let Some(slot) = sound_handoff else {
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
    let claimed = claim_sound_handoff(&slot, problem.is_none());
    let late_tracker = detach.detach_now();
    if let Some(reason) = privacy_failure.lock().clone().or(late_tracker) {
        super::discard(&done.video);
        write_timeline_footer(writer, &done.video, done.seconds, false);
        done.sound_problem = claimed.map_or_else(
            || Some("the sound stream took too long to stop".into()),
            |sound| finish_sound(sound, &done.video, video_began, false).2,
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
        Some(sound) => finish_sound(sound, &done.video, video_began, problem.is_none()),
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

pub(super) fn finish(mut active: Finishing<'_, Recording>) -> Done {
    let id = active.id;
    let mut detach = PrivacyDetachGuard::new(id, active.token);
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
    let sound_handoff = sound.map(begin_sound_stop);
    detach_output(&stream, &output);
    stop_stream(&stream);
    let tracker_failure = if sound_handoff
        .as_ref()
        .is_none_or(|slot| wait_sound_capture_stopped(slot, Duration::from_millis(100)))
    {
        detach.detach_now()
    } else {
        None
    };
    let (video_wait, seconds) = wait_for_video(&finished, stream, output, &began, last_clock);
    if let Err(error) = writer.flush() {
        timeline_failed = true;
        tracing::warn!("timeline flush: {error}");
    }
    let video_began = *began.lock();
    let mut done = Done {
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
    if let Some(reason) = privacy_failure.lock().clone().or(tracker_failure) {
        return discard_for_privacy(
            done,
            reason,
            matches!(video_wait, Err(mpsc::RecvTimeoutError::Timeout)),
            (finished, cb_handle, writer),
            (sound_handoff, video_began),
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
                done.sound_problem = Some(if sound_handoff.is_some() {
                    "waiting for the video to finish before merging sound".into()
                } else {
                    "the sound stream didn't start".into()
                });
                defer_wait_after_terminal(
                    finished,
                    cb_handle,
                    done.video.clone(),
                    writer,
                    seconds,
                    timeline_failed,
                    sound_handoff,
                    video_began,
                );
                tracing::info!(
                    "recorded display {id}: {:.1} s, {} actions (video finalizing in background), {}",
                    seconds,
                    actions,
                    done.video.display()
                );
                done.problem = Some("the video took more than 5 s to finish writing".into());
                return done;
            }
            cb_handle.release_sender();
            Some("the video took more than 5 s to finish writing".into())
        }
    };
    finalize_sound_and_timeline(
        &mut done,
        sound_handoff,
        &mut detach,
        &privacy_failure,
        &mut writer,
        (video_began, timeline_failed, problem),
    );
    tracing::info!(
        "recorded display {id}: {:.1} s, {} actions, sound of {:?}, {}",
        seconds,
        actions,
        done.heard,
        done.video.display()
    );
    done
}

/// Local time as 2026-10-15 02-30-05, for file names.
fn chrono_like_stamp() -> String {
    let dt = jiff::ZonedDateTime::now();
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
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
