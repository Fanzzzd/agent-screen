use super::PartialFiles;
use agent_screen_model::model::DisplayId;
use agent_screen_model::recording_playback::{self, Size};
use fs_err::os::unix::fs::OpenOptionsExt as _;
use screencapturekit::recording_output::{
    SCRecordingOutputCodec, SCRecordingOutputConfiguration, SCRecordingOutputFileType,
};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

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
