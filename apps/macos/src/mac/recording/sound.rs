use super::RECORDINGS;
use super::completion::{
    CallbackHandle, FINISH_WAIT, MUX_TIMEOUT, cleanup_partial_output, defer_unlink_after_terminal,
    wait_for_terminal_with, writer_shutdown_deadline,
};
use agent_screen_model::model::DisplayId;
use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutput, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// The sound side of a recording.
pub(super) struct Sound {
    pub(super) stream: SCStream,
    pub(super) output: SCRecordingOutput,
    pub(super) file: PathBuf,
    began: Arc<Mutex<Option<Instant>>>,
    pub(super) finished: mpsc::Receiver<Result<(), String>>,
    pub(super) cb_handle: CallbackHandle,
    /// Names of the apps heard at any point, and of those left out.
    heard: Arc<Mutex<std::collections::BTreeSet<String>>>,
    left_out: Arc<Mutex<std::collections::BTreeSet<String>>>,
    pub(super) running: Arc<std::sync::atomic::AtomicBool>,
}

/// A sound stream whose capture has already been stopped and detached (handles
/// dropped) in parallel with video stop, ready to wait and mux.
pub(super) struct StoppedSound {
    pub(super) file: PathBuf,
    began: Arc<Mutex<Option<Instant>>>,
    pub(super) finished: mpsc::Receiver<Result<(), String>>,
    pub(super) cb_handle: CallbackHandle,
    heard: Vec<String>,
    left_out: Vec<String>,
}

/// The apps display `id` lets a recording hear, as ScreenCaptureKit
/// knows them, with the names of those heard and left out.
fn heard_apps(
    id: DisplayId,
    content: &SCShareableContent,
) -> (Vec<SCRunningApplication>, Vec<String>, Vec<String>) {
    let shown = crate::mac::cg::on_screen_ids();
    let windows: Vec<(i32, agent_screen_model::model::Rect, bool)> = crate::mac::cg::all_windows()
        .into_iter()
        .map(|w| (w.target.pid, w.bounds, shown.contains(&w.target.window_id)))
        .collect();
    let area = crate::mac::cg::display_bounds(id);
    let (heard, left_out) = agent_screen_model::model::heard_apps(&windows, &area);
    log::debug!("display {id} at {area:?}: hears pids {heard:?}, leaves out {left_out:?}");
    let apps = content.applications();
    let name = |pid: &i32| {
        apps.iter()
            .find(|a| a.process_id() == *pid)
            .map(SCRunningApplication::application_name)
            .unwrap_or_else(|| format!("pid {pid}"))
    };
    let names = heard.iter().map(name).collect();
    let left = left_out.iter().map(name).collect();
    let chosen = apps
        .into_iter()
        .filter(|a| heard.contains(&a.process_id()))
        .collect();
    (chosen, names, left)
}

fn sound_filter(
    display: &SCDisplay,
    apps: &[SCRunningApplication],
) -> Result<SCContentFilter, String> {
    let refs: Vec<&SCRunningApplication> = apps.iter().collect();
    SCContentFilter::create()
        .with_display(display)
        .with_including_windows(&[])
        .with_including_applications(&refs, &[])
        .build()
        .map_err(|e| e.to_string())
}

/// Start the sound stream for display `id`, writing to `file`.
pub(super) fn start_sound(id: DisplayId, file: &Path) -> Result<Sound, String> {
    let content = SCShareableContent::get().map_err(|e| e.to_string())?;
    let display = content
        .displays()
        .into_iter()
        .find(|d| d.display_id() == id)
        .ok_or("the display isn't listed for capture")?;
    let (apps, names, left) = heard_apps(id, &content);
    let filter = sound_filter(&display, &apps)?;
    // The picture is a token: SCRecordingOutput needs one.
    let configuration = SCStreamConfiguration::new()
        .with_width(64)
        .with_height(64)
        .with_pixel_format(PixelFormat::BGRA)
        .with_minimum_frame_interval(&CMTime::new(1, 2))
        .with_shows_cursor(false)
        .with_captures_audio(true)
        .with_excludes_current_process_audio(true)
        .with_sample_rate(48_000)
        .with_channel_count(2);
    let stream = SCStream::new(&filter, &configuration).map_err(|e| e.to_string())?;
    let output_configuration = SCRecordingOutputConfiguration::new()
        .map_err(|e| e.to_string())?
        .with_output_url(file)
        .map_err(|e| e.to_string())?
        .with_video_codec(SCRecordingOutputCodec::H264)
        .with_output_file_type(SCRecordingOutputFileType::MOV);
    let began = Arc::new(Mutex::new(None));
    let (sink, cb_handle, finished) = CallbackHandle::new();
    let failed_sink = sink.clone();
    let finish_sink = sink;
    let mark = began.clone();
    let callbacks = RecordingCallbacks::new()
        .on_start(move || {
            mark.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(Instant::now);
        })
        .on_fail(move |error| {
            failed_sink.complete(Err(error));
        })
        .on_finish(move || {
            finish_sink.complete(Ok(()));
        });
    let output = SCRecordingOutput::new_with_delegate(&output_configuration, callbacks)
        .ok_or("ScreenCaptureKit wouldn't make a recording output for the sound")?;
    stream
        .add_recording_output(&output)
        .map_err(|e| e.to_string())?;
    if let Err(error) = stream.start_capture() {
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_handle,
            file.to_path_buf(),
            Duration::from_secs(2),
        );
        return Err(error.to_string());
    }
    let heard = Arc::new(Mutex::new(
        names.into_iter().collect::<std::collections::BTreeSet<_>>(),
    ));
    let left_out = Arc::new(Mutex::new(
        left.into_iter().collect::<std::collections::BTreeSet<_>>(),
    ));
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    // Follow apps as the agent opens and closes them, and as the user
    // opens windows of them elsewhere.
    {
        let stream = stream.clone();
        let (heard, left_out, running) = (heard.clone(), left_out.clone(), running.clone());
        let mut pids: Vec<i32> = apps.iter().map(SCRunningApplication::process_id).collect();
        std::thread::spawn(move || {
            while running.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                let Ok(content) = SCShareableContent::get() else {
                    continue;
                };
                let (apps, names, left) = heard_apps(id, &content);
                let now: Vec<i32> = apps.iter().map(SCRunningApplication::process_id).collect();
                if now == pids {
                    continue;
                }
                let Some(display) = content
                    .displays()
                    .into_iter()
                    .find(|d| d.display_id() == id)
                else {
                    continue;
                };
                match sound_filter(&display, &apps)
                    .and_then(|f| stream.update_content_filter(&f).map_err(|e| e.to_string()))
                {
                    Ok(()) => {
                        log::info!(
                            "recording of display {id} hears {names:?}, leaves out {left:?}"
                        );
                        pids = now;
                        heard
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .extend(names);
                        left_out
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .extend(left);
                    }
                    Err(error) => log::warn!("recording of display {id}: sound filter: {error}"),
                }
            }
        });
    }
    Ok(Sound {
        stream,
        output,
        file: file.to_path_buf(),
        began,
        finished,
        cb_handle,
        heard,
        left_out,
        running,
    })
}

/// Stop and detach a sound stream immediately (dropping its native handles so
/// an unstarted sound output disconnects its channel at once) without waiting
/// on video finalization.
pub(super) fn stop_sound_stream(sound: Sound) -> StoppedSound {
    sound
        .running
        .store(false, std::sync::atomic::Ordering::Relaxed);
    if let Err(error) = sound.stream.remove_recording_output(&sound.output) {
        log::debug!("recording sound: detaching the output failed: {error:?}");
    }
    if let Err(error) = sound.stream.stop_capture() {
        log::debug!("recording sound: stopping the stream failed: {error:?}");
    }
    let Sound {
        stream,
        output,
        file,
        began,
        finished,
        cb_handle,
        heard,
        left_out,
        ..
    } = sound;
    drop(output);
    drop(stream);
    let heard: Vec<String> = heard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect();
    let left_out: Vec<String> = left_out
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect();
    StoppedSound {
        file,
        began,
        finished,
        cb_handle,
        heard,
        left_out,
    }
}

/// Wait for an already-stopped sound stream and merge its sound into `video`.
pub(super) fn finish_sound(
    sound: StoppedSound,
    video: &Path,
    video_began: Option<Instant>,
    video_ok: bool,
) -> (Vec<String>, Vec<String>, Option<String>) {
    let StoppedSound {
        file,
        began,
        finished,
        cb_handle,
        heard,
        left_out,
    } = sound;
    let written = wait_for_terminal_with(&finished, FINISH_WAIT, || {
        writer_shutdown_deadline(video_ok)
    });
    let sound_began = *began
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let timed_out = matches!(written, Err(mpsc::RecvTimeoutError::Timeout));
    let problem = match (written, video_began, sound_began) {
        _ if !video_ok => Some("the video itself failed".to_string()),
        (Ok(Ok(())), Some(v), Some(a)) => {
            let offset = if a >= v {
                (a - v).as_secs_f64()
            } else {
                -(v - a).as_secs_f64()
            };
            let stem = video.file_stem().unwrap_or_default().to_string_lossy();
            let joined = video.with_file_name(format!(".{stem}.joined.mp4"));
            let mux_deadline = RECORDINGS.shutdown_deadline().map_or_else(
                || Instant::now() + MUX_TIMEOUT,
                |dl| dl.min(Instant::now() + MUX_TIMEOUT),
            );
            match crate::mac::mux::merge(video, &file, offset, &joined, mux_deadline) {
                Ok(true) => {
                    // AVFoundation writes the file for its owner alone.
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(video)
                        .map(|m| m.permissions().mode())
                        .unwrap_or(0o644);
                    if let Err(error) =
                        std::fs::set_permissions(&joined, std::fs::Permissions::from_mode(mode))
                    {
                        log::warn!("recording sound: setting permissions failed: {error}");
                    }
                    match std::fs::rename(&joined, video) {
                        Ok(()) => None,
                        Err(e) => {
                            super::discard(&joined);
                            Some(e.to_string())
                        }
                    }
                }
                Ok(false) => Some("no app on the display made a sound".into()),
                Err(error) => Some(error),
            }
        }
        (Ok(Err(error)), _, _) => Some(error),
        (Err(mpsc::RecvTimeoutError::Timeout), _, _) => {
            Some("the sound took more than 5 s to finish writing".into())
        }
        _ => Some("the sound stream never started".into()),
    };
    if timed_out {
        defer_unlink_after_terminal(finished, file, cb_handle);
    } else {
        cb_handle.release_sender();
        super::discard(&file);
    }
    if let Some(problem) = &problem {
        log::info!("recording sound: {problem}");
    }
    (heard, left_out, problem)
}
