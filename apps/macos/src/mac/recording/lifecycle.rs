use super::completion::{
    CallbackHandle, FINISH_WAIT, SoundHandoff, SoundHandoffSlot, claim_sound_handoff,
    cleanup_partial_output, defer_unlink_after_terminal, defer_wait_after_terminal, detach_output,
    stop_stream, wait_for_terminal_with, write_timeline_footer,
};
use super::sound::{Sound, finish_sound, start_sound, stop_sound_stream};
use super::state::Finishing;
use super::{Done, LONGEST, PartialFiles, RECORDINGS, StartTicket, folder};
use agent_screen_model::model::DisplayId;
use agent_screen_model::recording_playback::{self, Size};
use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutput, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use serde_json::{Value, json};
use std::io::{BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

pub(super) struct Recording {
    sound: Option<Sound>,
    stream: SCStream,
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
    if !SCRecordingOutput::is_available() {
        return Err("recording needs macOS 15 or later".into());
    }
    let folder = folder();
    std::fs::create_dir_all(&folder)
        .map_err(|e| format!("can't make {}: {e}", folder.display()))?;
    let (video, sound_file, timeline) = file_names(&folder, label, id)?;

    let bounds = crate::mac::cg::display_bounds(id);
    let pixels = capture_pixels(id, bounds.width, bounds.height);
    let filter = crate::mac::screenshot::filter(id, true, false)?;
    let configuration = SCStreamConfiguration::new()
        .with_width(pixels.0)
        .with_height(pixels.1)
        .with_pixel_format(PixelFormat::BGRA)
        .with_minimum_frame_interval(&CMTime::new(1, 30))
        .with_shows_cursor(false)
        .with_queue_depth(6);
    let stream = SCStream::new(&filter, &configuration).map_err(|e| e.to_string())?;
    let (output_configuration, codec) = output_configuration(&video)?;
    let began = Arc::new(Mutex::new(None));
    let (sink, cb_handle, finished) = CallbackHandle::new();
    let failed_sink = sink.clone();
    let finish_sink = sink;
    let start_mark = began.clone();
    let callbacks = RecordingCallbacks::new()
        .on_start(move || {
            start_mark
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(Instant::now);
        })
        .on_fail(move |error| {
            log::warn!("recording of display {id} failed: {error}");
            failed_sink.complete(Err(error));
        })
        .on_finish(move || {
            finish_sink.complete(Ok(()));
        });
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
    if let Err(error) = stream.start_capture() {
        abandon_timeline(writer, &mut partial, &timeline);
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_handle,
            video,
            Duration::from_secs(5),
        );
        return Err(error.to_string());
    }
    if ticket.0.is_cancelled() {
        // Stop video immediately without starting the blocking sound stream.
        abandon_timeline(writer, &mut partial, &timeline);
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_handle,
            video,
            Duration::from_secs(5),
        );
        return Err(CANCELLED.into());
    }
    let sound = match start_sound(id, &sound_file) {
        Ok(sound) => Some(sound),
        Err(error) => {
            log::warn!("recording of display {id} has no sound: {error}");
            None
        }
    };
    log::info!(
        "recording display {id} to {}, selected codec {codec}; hardware encoder use is unverified",
        video.display()
    );
    let recording = Recording {
        sound,
        stream,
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
    if let Err(recording) = ticket.0.promote(recording) {
        discard(recording);
        partial.keep();
        return Err(CANCELLED.into());
    }
    partial.keep();
    // Stop a forgotten recording, if it is still this one.
    let token = ticket.0.token;
    drop(ticket);
    stop_when_forgotten(id, token);
    Ok((video, timeline, codec))
}

/// Close an unfinished timeline and remove it, keeping `partial` from
/// removing the video before the stream is cleaned up.
fn abandon_timeline(writer: BufWriter<std::fs::File>, partial: &mut PartialFiles, timeline: &Path) {
    drop(writer);
    partial.keep();
    super::discard(timeline);
}

/// The names of a recording's video, sound and timeline files in `folder`.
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

/// The pixel size to record display `id` at, whose bounds in points are
/// `width` by `height`.
fn capture_pixels(id: DisplayId, width: f64, height: f64) -> (u32, u32) {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "display sizes in points are positive and far below u32::MAX; a float cast saturates anyway"
    )]
    let points = (width as u32, height as u32);
    // Test builds may record at one pixel per point, to compare the cost.
    if cfg!(debug_assertions) && std::env::var("AGENTSCREEN_RECORD_SCALE").as_deref() == Ok("1") {
        return points;
    }
    crate::mac::cg::pixel_size(id).unwrap_or(points)
}

/// The recording output's configuration for `video`, and the codec it
/// records with.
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

/// Create the timeline file, arm cleanup immediately after creation, and write
/// its metadata line.
fn open_timeline(
    timeline: &Path,
    video: &Path,
    logical: Size,
    pixels: (u32, u32),
    codec: &str,
) -> Result<(BufWriter<std::fs::File>, PartialFiles), String> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(timeline)
        .map_err(|e| format!("can't write {}: {e}", timeline.display()))?;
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

/// Stop the recording of display `id` that `token` names after `LONGEST`, if
/// it is still going: a forgotten recording must not run forever.
fn stop_when_forgotten(id: DisplayId, token: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(LONGEST);
        if let Some(active) = RECORDINGS.take_token(id, token) {
            log::info!(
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
        output,
        video,
        timeline,
        writer,
        finished,
        cb_handle,
        ..
    } = recording;
    std::thread::scope(|scope| {
        let sound_handle = sound.map(|sound| {
            scope.spawn(move || {
                sound
                    .running
                    .store(false, std::sync::atomic::Ordering::Relaxed);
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
            log::warn!("recording: the sound cleanup thread panicked");
        }
    });
    drop(writer);
    super::discard(&timeline);
}

/// Stop and detach `sound` on its own background thread, and return the slot
/// its outcome is handed over in.
///
/// Start stopping/detaching sound in parallel on its own background thread
/// WITHOUT joining before video/timeline finalization: a slow video stop
/// never delays sound teardown, AND a stalled sound stop can never block
/// video completion or the timeline footer. Uses an explicit `SoundHandoff`
/// state under a mutex so a stop completing right at timeout NEVER leaks
/// `.sound.mov` (either `finish` claims it or the worker hands it to
/// `defer_unlink_after_terminal` before releasing `stop_guard`).
fn begin_sound_stop(sound: Sound) -> SoundHandoffSlot {
    // Stop the sound follower immediately BEFORE spawning so even if
    // thread creation fails, the follower exits and releases its stream
    // clone instead of polling forever.
    sound
        .running
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let slot: SoundHandoffSlot = Arc::new((Mutex::new(SoundHandoff::Pending), Condvar::new()));
    let worker_slot = slot.clone();
    let stop_guard = RECORDINGS.track_in_flight();
    let sound_box = Arc::new(Mutex::new(Some((sound, stop_guard))));
    let worker_sound = sound_box.clone();
    let spawned = std::thread::Builder::new()
        .name("recording-sound-stop".into())
        .spawn(move || {
            let Some((sound, stop_guard)) = worker_sound
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            else {
                return;
            };
            let stopped = stop_sound_stream(sound);
            let (lock, cv) = &*worker_slot;
            let abandoned = {
                let mut state = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        if let Some((sound, stop_guard)) = sound_box
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            // Defer `stop_sound_stream` until AFTER video teardown (inside
            // `claim_sound_handoff`) because `remove_recording_output` can
            // block waiting on the sound writer's terminal callback.
            let (lock, cv) = &*slot;
            *lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = SoundHandoff::Inline(sound);
            cv.notify_all();
            drop(stop_guard);
        }
        log::warn!(
            "recording: failed to spawn background sound stop thread; deferring sound teardown until after video"
        );
    }
    slot
}

/// Wait for the video's terminal callback, dropping `stream` and `output`
/// on the way, and say how it went and how many seconds were recorded.
fn wait_for_video(
    finished: &mpsc::Receiver<Result<(), String>>,
    stream: SCStream,
    output: SCRecordingOutput,
    began: &Mutex<Option<Instant>>,
    last_clock: f64,
) -> (Result<Result<(), String>, mpsc::RecvTimeoutError>, f64) {
    let started = began
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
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

/// Seconds of video recorded so far, once the first frame is in.
fn recorded_seconds(began: &Mutex<Option<Instant>>, output: &SCRecordingOutput) -> Option<f64> {
    (*began
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner))?;
    output
        .recorded_duration()
        .as_seconds()
        .filter(|t| t.is_finite() && *t >= 0.0)
}

/// Join the sound into the video, if its stop produced anything: the apps
/// heard, the apps left out, and why there is no sound, if so.
fn finish_sound_handoff(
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

pub(super) fn finish(mut active: Finishing<'_, Recording>) -> Done {
    let id = active.id;
    let Recording {
        sound,
        stream,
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
    let last_clock = recorded_seconds(&began, &output).unwrap_or(0.0);
    let sound_handoff = sound.map(begin_sound_stop);
    detach_output(&stream, &output);
    stop_stream(&stream);
    let (video_wait, seconds) = wait_for_video(&finished, stream, output, &began, last_clock);
    if let Err(error) = writer.flush() {
        timeline_failed = true;
        log::warn!("timeline flush: {error}");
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
                let video_began = *began
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let sound_problem = if sound_handoff.is_some() {
                    Some("waiting for the video to finish before merging sound".into())
                } else {
                    Some("the sound stream didn't start".into())
                };
                // Hand `writer` and `sound_handoff` to the late-video watcher
                // so it writes the accurate `complete` flag AND muxes audio
                // once the late writer finishes (including when Quit extends
                // the wait past 5 s).
                defer_wait_after_terminal(
                    finished,
                    cb_handle,
                    video.clone(),
                    writer,
                    seconds,
                    timeline_failed,
                    sound_handoff,
                    video_began,
                );
                log::info!(
                    "recorded display {id}: {:.1} s, {} actions (video finalizing in background), {}",
                    seconds,
                    actions,
                    video.display()
                );
                return Done {
                    codec,
                    video,
                    timeline,
                    seconds,
                    actions,
                    problem: Some("the video took more than 5 s to finish writing".into()),
                    heard: Vec::new(),
                    left_out: Vec::new(),
                    sound_problem,
                };
            }
            cb_handle.release_sender();
            Some("the video took more than 5 s to finish writing".into())
        }
    };
    let complete = !timeline_failed && problem.is_none();
    write_timeline_footer(&mut writer, &video, seconds, complete);
    let video_began = *began
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (heard, left_out, sound_problem) =
        finish_sound_handoff(sound_handoff, &video, video_began, problem.is_none());
    log::info!(
        "recorded display {id}: {:.1} s, {} actions, sound of {heard:?}, {}",
        seconds,
        actions,
        video.display()
    );
    Done {
        codec,
        video,
        timeline,
        seconds,
        actions,
        problem,
        heard,
        left_out,
        sound_problem,
    }
}

/// Local time as 2026-10-15 02-30-05, for file names.
fn chrono_like_stamp() -> String {
    // SAFETY: `time` accepts a null out-pointer and returns the current time.
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    // SAFETY: `tm` is a C struct of integers (and a pointer on macOS); all-zero is valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `now` and `tm` are valid locals; `localtime_r` is thread-safe and
    // writes only to `tm`.
    unsafe { libc::localtime_r(&raw const now, &raw mut tm) };
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Add a line to display `id`'s timeline, if it is being recorded:
/// `event` with `t`, the seconds into the video.
fn clock(recording: &Recording) -> Option<f64> {
    (*recording
        .began
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner))?;
    recording
        .output
        .recorded_duration()
        .as_seconds()
        .filter(|t| t.is_finite() && *t >= 0.0)
}

fn append(recording: &mut Recording, event: &Value) {
    if let Err(error) = writeln!(recording.writer, "{event}") {
        recording.timeline_failed = true;
        log::warn!("timeline of {}: {error}", recording.video.display());
    }
}

pub(crate) fn note(id: DisplayId, mut event: Value) {
    RECORDINGS.with_active(id, |recording| {
        let action = event["action"].as_str();
        let time = clock(recording);
        let Some(time) = time else { return };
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
            || clock(recording),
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
