//! Local file library and `AVPlayer` bridge. No display or input dependencies.

use agent_screen_model::recording_playback::{
    MAX_BYTES, Support, Timeline, recording_name, seek_time, sidecar_name,
};
use fs_err::os::unix::fs::OpenOptionsExt;
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use std::ffi::{CString, c_void};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

unsafe extern "C" {
    fn ASPlaybackCreate(path: *const std::ffi::c_char) -> *mut c_void;
    fn ASPlaybackDestroy(player: *mut c_void);
    fn ASPlaybackSetPlaying(player: *mut c_void, playing: bool);
    fn ASPlaybackSeek(player: *mut c_void, seconds: f64);
    fn ASPlaybackSnapshot(
        player: *mut c_void,
        seconds: *mut f64,
        duration: *mut f64,
        status: *mut i32,
        playing: *mut bool,
        seeking: *mut bool,
    ) -> *mut CVPixelBuffer;
}

pub(crate) struct Player(NonNull<c_void>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Loading,
    Ready,
    Failed,
}

pub(crate) struct Snapshot {
    pub seconds: f64,
    pub duration: f64,
    pub status: Status,
    pub playing: bool,
    pub seeking: bool,
    pub frame: Option<CFRetained<CVPixelBuffer>>,
}

impl Player {
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        if sidecar_name(
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default(),
        )
        .is_none()
        {
            return Err("only local MP4 files can be played".into());
        }
        let path = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: `path` is a NUL-terminated string that outlives the call; `ASPlaybackCreate` copies it and returns an owned player or null.
        NonNull::new(unsafe { ASPlaybackCreate(path.as_ptr()) })
            .map(Self)
            .ok_or_else(|| "AVPlayer could not open the file".into())
    }

    pub(crate) fn set_playing(&self, playing: bool) {
        // SAFETY: `self.0` is the live player from `ASPlaybackCreate`; it is destroyed only in `Drop`.
        unsafe { ASPlaybackSetPlaying(self.0.as_ptr(), playing) }
    }

    pub(crate) fn seek(&self, seconds: f64, duration: f64) {
        // SAFETY: `self.0` is the live player from `ASPlaybackCreate`; it is destroyed only in `Drop`.
        unsafe { ASPlaybackSeek(self.0.as_ptr(), seek_time(seconds, duration)) }
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let (mut seconds, mut duration, mut status, mut playing, mut seeking) =
            (0.0, 0.0, 0, false, false);
        // SAFETY: `self.0` is the live player, and the five out-pointers are valid locals of the types the bridge writes (f64, f64, i32, bool, bool).
        let raw = unsafe {
            ASPlaybackSnapshot(
                self.0.as_ptr(),
                &raw mut seconds,
                &raw mut duration,
                &raw mut status,
                &raw mut playing,
                &raw mut seeking,
            )
        };
        // SAFETY: a non-null buffer from `ASPlaybackSnapshot` is +1 owned by the caller, as `CFRetained::from_raw` takes it.
        let frame = NonNull::new(raw).map(|ptr| unsafe { CFRetained::from_raw(ptr) });
        Snapshot {
            seconds,
            duration,
            status: match status {
                1 => Status::Ready,
                2 => Status::Failed,
                _ => Status::Loading,
            },
            playing,
            seeking,
            frame,
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the live player, and `Drop` runs once, so it is destroyed exactly once and never used afterwards.
        unsafe { ASPlaybackDestroy(self.0.as_ptr()) }
    }
}

#[derive(Clone)]
pub(crate) struct Video {
    pub path: PathBuf,
    pub name: String,
    pub label: String,
    pub started: Option<String>,
}

pub(crate) fn library(folder: &Path) -> std::io::Result<Vec<Video>> {
    if !folder.exists() {
        return Ok(Vec::new());
    }
    let mut files = fs_err::read_dir(folder)?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            sidecar_name(&name)?;
            let parsed = recording_name(&name);
            Some(Video {
                path: entry.path(),
                name,
                label: parsed.label,
                started: parsed.started,
            })
        })
        .collect::<Vec<_>>();
    sort_newest_first(&mut files);
    files.truncate(2000);
    Ok(files)
}

/// Newest start time first; files without one go last, by name.
fn sort_newest_first(files: &mut [Video]) {
    files.sort_by(|a, b| {
        b.started
            .is_some()
            .cmp(&a.started.is_some())
            .then_with(|| b.started.cmp(&a.started))
            .then_with(|| a.name.cmp(&b.name))
    });
}

pub(crate) fn timeline(video: &Path) -> Timeline {
    let Some(name) = video
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(sidecar_name)
    else {
        return Timeline::unavailable(Support::Missing);
    };
    let file = match fs_err::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(video.with_file_name(name))
    {
        Ok(file) => file,
        Err(error) => {
            return Timeline::unavailable(if error.kind() == std::io::ErrorKind::NotFound {
                Support::Missing
            } else {
                Support::Invalid
            });
        }
    };
    // A sidecar is data, not a pipe/device or a link to another resource.
    // Inspect the opened descriptor so a path swap cannot bypass this gate.
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Timeline::unavailable(Support::Invalid);
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Timeline::unavailable(Support::Invalid);
    }
    if bytes.len() > MAX_BYTES {
        return Timeline::unavailable(Support::TooLarge);
    }
    match std::str::from_utf8(&bytes) {
        Ok(source) => Timeline::parse(Some(source)),
        Err(_) => Timeline::unavailable(Support::Invalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_folder_still_lists_the_newest_recordings() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..2300 {
            let (hour, minute, second) = (i / 3600, i / 60 % 60, i % 60);
            let name = format!("Run 2026-12-26 {hour:02}-{minute:02}-{second:02}.mp4");
            fs_err::write(dir.path().join(name), b"").unwrap();
        }
        let files = library(dir.path()).unwrap();
        assert_eq!(files.len(), 2000);
        assert_eq!(files[0].started.as_deref(), Some("2026-12-26 00:38:19"));
        assert_eq!(files[1999].started.as_deref(), Some("2026-12-26 00:05:00"));
    }

    #[test]
    fn damaged_sidecar_does_not_hide_its_video_and_discovery_stays_local() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let video = folder.join("Fixture.mp4");
        fs_err::write(&video, b"synthetic placeholder, never opened by AVPlayer").unwrap();
        fs_err::write(folder.join("Fixture.timeline.jsonl"), b"invalid sidecar").unwrap();
        fs_err::write(folder.join(".sound.mov"), b"").unwrap();
        fs_err::create_dir(folder.join("directory.mp4")).unwrap();
        let files = library(folder).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, video);
        assert_eq!(timeline(&video).support, Support::Invalid);
        fs_err::remove_file(folder.join("Fixture.timeline.jsonl")).unwrap();
        assert_eq!(timeline(&video).support, Support::Missing);
        fs_err::write(folder.join("Fixture.timeline.jsonl"), [0xff, 0xfe]).unwrap();
        assert_eq!(timeline(&video).support, Support::Invalid);
        fs_err::write(
            folder.join("Fixture.timeline.jsonl"),
            vec![b' '; MAX_BYTES + 1],
        )
        .unwrap();
        assert_eq!(timeline(&video).support, Support::TooLarge);
        assert_eq!(library(folder).unwrap().len(), 1);
        std::os::unix::fs::symlink(&video, folder.join("Alias.mp4")).unwrap();
        assert_eq!(library(folder).unwrap().len(), 1);
        fs_err::write(folder.join("Uppercase.MP4"), b"synthetic").unwrap();
        assert_eq!(library(folder).unwrap().len(), 2);
        let companion = folder.join("Fixture.timeline.jsonl");
        fs_err::remove_file(&companion).unwrap();
        let linked_data = folder.join("linked-data.jsonl");
        let size = agent_screen_model::recording_playback::Size {
            width: 1280.0,
            height: 800.0,
        };
        let valid = format!(
            "{}\n{}",
            agent_screen_model::recording_playback::metadata(size, size, 1.0, "hvc1"),
            agent_screen_model::recording_playback::timeline_end(0.0, true)
        );
        assert_eq!(Timeline::parse(Some(&valid)).support, Support::Ready);
        fs_err::write(&linked_data, valid).unwrap();
        std::os::unix::fs::symlink(&linked_data, &companion).unwrap();
        assert_eq!(timeline(&video).support, Support::Invalid);
        fs_err::remove_file(&companion).unwrap();
        let fifo = CString::new(companion.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: `fifo` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(timeline(&video).support, Support::Invalid);
        fs_err::remove_file(&companion).unwrap();
        fs_err::create_dir(&companion).unwrap();
        assert_eq!(timeline(&video).support, Support::Invalid);
    }

    #[test]
    fn library_lists_newest_recording_first_regardless_of_label() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        for name in [
            "Zebra 2026-10-01 09-00-00.mp4",
            "Alpha 2026-10-27 08-03-09.mp4",
            "Middle 2026-10-15 12-00-00-3-17930.mp4",
            "untitled.mp4",
        ] {
            fs_err::write(folder.join(name), b"synthetic").unwrap();
        }
        let files = library(folder).unwrap();
        let labels: Vec<&str> = files.iter().map(|v| v.label.as_str()).collect();
        assert_eq!(labels, ["Alpha", "Middle", "Zebra", "untitled"]);
        assert_eq!(files[0].started.as_deref(), Some("2026-10-27 08:03:09"));
        assert_eq!(files[3].started, None);
    }
}
