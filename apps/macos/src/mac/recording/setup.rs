use super::PartialFiles;
use super::completion::CallbackSink;
use super::privacy_runtime;
use crate::mac::screenshot::FilterPlan;
use agent_screen_model::model::DisplayId;
use agent_screen_model::recording_playback::{self, Size};
use fs_err::os::unix::fs::OpenOptionsExt as _;
use parking_lot::Mutex;
use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

pub(super) fn abandon_timeline(
    writer: BufWriter<std::fs::File>,
    partial: &mut PartialFiles,
    timeline: &Path,
) {
    drop(writer);
    partial.keep();
    super::discard(timeline);
}

pub(super) fn file_names(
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

pub(super) fn capture_pixels(id: DisplayId, width: f64, height: f64) -> (u32, u32) {
    let points = (crate::num::trunc_u32(width), crate::num::trunc_u32(height));
    // Test builds may record at one pixel per point, to compare the cost.
    if cfg!(debug_assertions) && std::env::var("AGENTSCREEN_RECORD_SCALE").as_deref() == Ok("1") {
        return points;
    }
    crate::mac::cg::pixel_size(id).unwrap_or(points)
}

pub(super) fn output_configuration(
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

pub(super) fn open_timeline(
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

pub(super) fn initial_video_stream(
    id: DisplayId,
    pixels: (u32, u32),
    redacted: &SCContentFilter,
    started_redacted: bool,
) -> Result<(SCStream, Option<FilterPlan>), String> {
    let (filter, plan) = if started_redacted {
        (redacted.clone(), None)
    } else {
        crate::mac::screenshot::filter(id)?
    };
    let configuration = SCStreamConfiguration::new()
        .with_width(pixels.0)
        .with_height(pixels.1)
        .with_pixel_format(PixelFormat::BGRA)
        .with_minimum_frame_interval(&CMTime::new(1, 30))
        .with_shows_cursor(false)
        .with_queue_depth(6);
    let stream = SCStream::new(&filter, &configuration).map_err(|e| e.to_string())?;
    Ok((stream, plan))
}

pub(super) fn apply_pre_start_privacy(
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

pub(super) fn recording_callbacks(
    id: DisplayId,
    began: &Arc<Mutex<Option<Instant>>>,
    sink: CallbackSink,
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
