use super::RECORDINGS;
use super::completion::{
    CallbackHandle, FINISH_WAIT, MUX_TIMEOUT, cleanup_partial_output, defer_unlink_after_terminal,
    detach_output, stop_stream, wait_for_terminal_with, writer_shutdown_deadline,
};
use super::privacy_runtime::{self, PrivacyDetachGuard, apply_redacted_filter};
use agent_screen_model::model::DisplayId;
use parking_lot::Mutex;
use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutput, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
enum AppliedSoundFilter {
    Muted,
    Apps(Vec<i32>),
}

/// The sound side of a recording.
pub(super) struct Sound {
    id: DisplayId,
    pub(super) stream: SCStream,
    pub(super) output: SCRecordingOutput,
    pub(super) file: PathBuf,
    redacted: SCContentFilter,
    began: Arc<Mutex<Option<Instant>>>,
    pub(super) finished: mpsc::Receiver<Result<(), String>>,
    pub(super) cb_handle: CallbackHandle,
    /// Names of the apps heard at any point, and of those left out.
    heard: Arc<Mutex<BTreeSet<String>>>,
    left_out: Arc<Mutex<BTreeSet<String>>>,
    pub(super) running: Arc<AtomicBool>,
    filter_gate: Arc<Mutex<AppliedSoundFilter>>,
}

#[derive(Clone)]
pub(super) struct SoundControl {
    id: DisplayId,
    stream: SCStream,
    file: PathBuf,
    cb_handle: CallbackHandle,
    redacted: SCContentFilter,
    heard: Arc<Mutex<BTreeSet<String>>>,
    left_out: Arc<Mutex<BTreeSet<String>>>,
    running: Arc<AtomicBool>,
    filter_gate: Arc<Mutex<AppliedSoundFilter>>,
}

impl Sound {
    pub(super) fn control(&self) -> SoundControl {
        SoundControl {
            id: self.id,
            stream: self.stream.clone(),
            file: self.file.clone(),
            cb_handle: self.cb_handle.clone(),
            redacted: self.redacted.clone(),
            heard: self.heard.clone(),
            left_out: self.left_out.clone(),
            running: self.running.clone(),
            filter_gate: self.filter_gate.clone(),
        }
    }
}

impl SoundControl {
    pub(super) fn stop_polling(&self) {
        self.running.store(false, Ordering::Release);
    }

    pub(super) fn discard_file(&self) {
        privacy_runtime::discard_compromised_file(&self.file, &self.cb_handle);
    }

    pub(super) fn stop_capture_stream(&self) {
        let _ = stop_stream(&self.stream);
    }

    pub(super) fn mute(&self) -> Result<(), String> {
        if !self.running.load(Ordering::Acquire) {
            return Err("sound stream is no longer running".into());
        }
        let mut applied = self.filter_gate.lock();
        if !self.running.load(Ordering::Acquire) {
            return Err("sound stream stopped before mute applied".into());
        }
        if !privacy_runtime::is_active(self.id) {
            return Err("Takeover ended before sound mute applied".into());
        }
        if matches!(*applied, AppliedSoundFilter::Muted) {
            return Ok(());
        }
        apply_redacted_filter(self.id, &self.stream, &self.redacted, "sound mute")?;
        *applied = AppliedSoundFilter::Muted;
        Ok(())
    }

    pub(super) fn restore(&self) -> Result<(), String> {
        if !self.running.load(Ordering::Acquire) {
            return Err("sound stream is no longer running".into());
        }
        let content = SCShareableContent::get().map_err(|e| e.to_string())?;
        let (apps, names, left) = heard_apps(self.id, &content);
        let now: Vec<i32> = apps.iter().map(SCRunningApplication::process_id).collect();
        let display = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == self.id)
            .ok_or_else(|| "the display isn't listed for capture".to_string())?;
        let filter = sound_filter(&display, &apps).map_err(|error| {
            tracing::warn!(
                "recording of display {}: sound restore filter: {error}",
                self.id
            );
            error
        })?;
        let mut applied = self.filter_gate.lock();
        if !self.running.load(Ordering::Acquire) {
            return Err("sound stream stopped before restore applied".into());
        }
        if privacy_runtime::is_active(self.id) {
            return Err("sound restore superseded by active Takeover".into());
        }
        if matches!(&*applied, AppliedSoundFilter::Apps(pids) if *pids == now) {
            return Ok(());
        }
        self.stream
            .update_content_filter(&filter)
            .map_err(|error| {
                let msg = error.to_string();
                tracing::warn!(
                    "recording of display {}: sound restore failed: {msg}",
                    self.id
                );
                msg
            })?;
        *applied = AppliedSoundFilter::Apps(now);
        self.heard.lock().extend(names);
        self.left_out.lock().extend(left);
        Ok(())
    }
}

/// A sound stream whose capture has already been stopped and detached (handles
/// dropped) in parallel with video stop, ready to wait and mux.
pub(super) struct StoppedSound {
    pub(super) file: PathBuf,
    began: Arc<Mutex<Option<Instant>>>,
    pub(super) finished: mpsc::Receiver<Result<(), String>>,
    pub(super) cb_handle: CallbackHandle,
    pub(super) capture_stop_confirmed: bool,
    heard: Vec<String>,
    left_out: Vec<String>,
}

#[cfg(test)]
impl StoppedSound {
    pub(super) fn for_test(
        file: PathBuf,
        finished: mpsc::Receiver<Result<(), String>>,
        cb_handle: CallbackHandle,
        capture_stop_confirmed: bool,
    ) -> Self {
        Self {
            file,
            began: Arc::new(Mutex::new(Some(Instant::now()))),
            finished,
            cb_handle,
            capture_stop_confirmed,
            heard: Vec::new(),
            left_out: Vec::new(),
        }
    }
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
    tracing::debug!("display {id} at {area:?}: hears pids {heard:?}, leaves out {left_out:?}");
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

fn abort_unstarted_sound(token: u64, clear_target: bool, sound: &Sound) {
    if clear_target {
        privacy_runtime::clear_sound_control(token);
    }
    detach_output(&sound.stream, &sound.output);
    privacy_runtime::discard_compromised_file(&sound.file, &sound.cb_handle);
}

fn prepare_sound_privacy(
    id: DisplayId,
    token: u64,
    initially_muted: bool,
    video_running: &AtomicBool,
    sound: &Sound,
) -> Result<(), String> {
    if !video_running.load(Ordering::Acquire)
        || !privacy_runtime::attach_sound_control(token, sound.control())
    {
        abort_unstarted_sound(token, false, sound);
        return Err("recording stopped before sound capture started".into());
    }
    if !initially_muted && privacy_runtime::is_active(id) {
        let mut applied = sound.filter_gate.lock();
        if !matches!(*applied, AppliedSoundFilter::Muted) {
            if let Err(error) = sound.stream.update_content_filter(&sound.redacted) {
                drop(applied);
                abort_unstarted_sound(token, true, sound);
                return Err(format!("Takeover sound mute before start failed: {error}"));
            }
            *applied = AppliedSoundFilter::Muted;
        }
    }
    if !video_running.load(Ordering::Acquire) || !sound.running.load(Ordering::Acquire) {
        abort_unstarted_sound(token, true, sound);
        return Err("recording failed closed before sound capture started".into());
    }
    Ok(())
}
/// Start the sound stream for display `id`, registering its `SoundControl`
/// with `privacy_runtime` BEFORE starting capture so Takeover always mutes or
/// fails closed on audio as well as video.
pub(super) fn start_sound(
    id: DisplayId,
    token: u64,
    file: &Path,
    redacted: SCContentFilter,
    initially_muted: bool,
    video_running: &AtomicBool,
) -> Result<Sound, String> {
    let (filter, initial_filter, names, left) = if initially_muted {
        (
            redacted.clone(),
            AppliedSoundFilter::Muted,
            Vec::new(),
            Vec::new(),
        )
    } else {
        let content = SCShareableContent::get().map_err(|e| e.to_string())?;
        let display = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == id)
            .ok_or("the display isn't listed for capture")?;
        let (apps, names, left) = heard_apps(id, &content);
        let pids: Vec<i32> = apps.iter().map(SCRunningApplication::process_id).collect();
        (
            sound_filter(&display, &apps)?,
            AppliedSoundFilter::Apps(pids),
            names,
            left,
        )
    };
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
            mark.lock().get_or_insert_with(Instant::now);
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
    let heard = Arc::new(Mutex::new(names.into_iter().collect::<BTreeSet<_>>()));
    let left_out = Arc::new(Mutex::new(left.into_iter().collect::<BTreeSet<_>>()));
    let running = Arc::new(AtomicBool::new(true));
    let filter_gate = Arc::new(Mutex::new(initial_filter));
    let sound = Sound {
        id,
        stream,
        output,
        file: file.to_path_buf(),
        redacted,
        began,
        finished,
        cb_handle,
        heard,
        left_out,
        running,
        filter_gate,
    };
    prepare_sound_privacy(id, token, initially_muted, video_running, &sound)?;
    if let Err(error) = sound.stream.start_capture() {
        privacy_runtime::clear_sound_control(token);
        cleanup_partial_output(
            sound.stream,
            sound.output,
            sound.finished,
            sound.cb_handle,
            sound.file,
            Duration::from_secs(2),
        );
        return Err(error.to_string());
    }
    spawn_sound_follower(
        id,
        sound.stream.clone(),
        sound.heard.clone(),
        sound.left_out.clone(),
        sound.running.clone(),
        sound.filter_gate.clone(),
    );
    Ok(sound)
}

fn spawn_sound_follower(
    id: DisplayId,
    stream: SCStream,
    heard: Arc<Mutex<BTreeSet<String>>>,
    left_out: Arc<Mutex<BTreeSet<String>>>,
    running: Arc<AtomicBool>,
    filter_gate: Arc<Mutex<AppliedSoundFilter>>,
) {
    std::thread::spawn(move || {
        while running.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(500));
            if !running.load(Ordering::Acquire) || !privacy_runtime::allows_sound_polling(id) {
                continue;
            }
            let Ok(content) = SCShareableContent::get() else {
                continue;
            };
            let (apps, names, left) = heard_apps(id, &content);
            let now: Vec<i32> = apps.iter().map(SCRunningApplication::process_id).collect();
            let Some(display) = content
                .displays()
                .into_iter()
                .find(|d| d.display_id() == id)
            else {
                continue;
            };
            let Ok(filter) = sound_filter(&display, &apps) else {
                continue;
            };
            let mut applied = filter_gate.lock();
            if !running.load(Ordering::Acquire) || !privacy_runtime::allows_sound_polling(id) {
                continue;
            }
            if matches!(&*applied, AppliedSoundFilter::Apps(pids) if *pids == now) {
                continue;
            }
            match stream.update_content_filter(&filter) {
                Ok(()) => {
                    tracing::info!(
                        "recording of display {id} hears {names:?}, leaves out {left:?}"
                    );
                    *applied = AppliedSoundFilter::Apps(now);
                    heard.lock().extend(names);
                    left_out.lock().extend(left);
                }
                Err(error) => {
                    tracing::warn!("recording of display {id}: sound filter: {error}");
                }
            }
        }
    });
}

/// Stop and detach a sound stream immediately (dropping its native handles so
/// an unstarted sound output disconnects its channel at once) without waiting
/// on video finalization.
pub(super) fn stop_sound_stream(sound: Sound) -> StoppedSound {
    sound.running.store(false, Ordering::Release);
    let detached = match sound.stream.remove_recording_output(&sound.output) {
        Ok(()) => true,
        Err(error) => {
            tracing::debug!("recording sound: detaching the output failed: {error:?}");
            false
        }
    };
    let stopped = match sound.stream.stop_capture() {
        Ok(()) => true,
        Err(error) => {
            tracing::debug!("recording sound: stopping the stream failed: {error:?}");
            false
        }
    };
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
    let heard: Vec<String> = heard.lock().iter().cloned().collect();
    let left_out: Vec<String> = left_out.lock().iter().cloned().collect();
    StoppedSound {
        file,
        began,
        finished,
        cb_handle,
        capture_stop_confirmed: detached || stopped,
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
    detach: Option<PrivacyDetachGuard>,
) -> (Vec<String>, Vec<String>, Option<String>) {
    finish_sound_with_wait(sound, video, video_began, video_ok, detach, FINISH_WAIT)
}

pub(super) fn finish_sound_with_wait(
    sound: StoppedSound,
    video: &Path,
    video_began: Option<Instant>,
    video_ok: bool,
    detach: Option<PrivacyDetachGuard>,
    wait_limit: Duration,
) -> (Vec<String>, Vec<String>, Option<String>) {
    let StoppedSound {
        file,
        began,
        finished,
        cb_handle,
        capture_stop_confirmed: _,
        heard,
        left_out,
    } = sound;
    let written =
        wait_for_terminal_with(&finished, wait_limit, || writer_shutdown_deadline(video_ok));
    let sound_began = *began.lock();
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
                    let mode = fs_err::metadata(video)
                        .map(|m| m.permissions().mode())
                        .unwrap_or(0o644);
                    if let Err(error) =
                        fs_err::set_permissions(&joined, std::fs::Permissions::from_mode(mode))
                    {
                        tracing::warn!("recording sound: setting permissions failed: {error}");
                    }
                    match fs_err::rename(&joined, video) {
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
        // Immediately arm delegate deletion AND synchronously unlink the
        // timed-out `.sound.mov` BEFORE entering any deferred wait so an
        // unmerged or compromised sound file never sits on disk.
        privacy_runtime::discard_compromised_file(&file, &cb_handle);
        defer_unlink_after_terminal(finished, file, cb_handle, detach);
    } else {
        cb_handle.release_sender();
        super::discard(&file);
        drop(detach);
    }
    if let Some(problem) = &problem {
        tracing::info!("recording sound: {problem}");
    }
    (heard, left_out, problem)
}
