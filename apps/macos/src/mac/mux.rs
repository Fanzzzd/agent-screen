//! Putting a recording's sound into its video: `AVFoundation` copies the
//! video track and the audio track, shifted by when each began, into one
//! MP4, without encoding either again.

use block2::RcBlock;
use objc2::encode::{Encode, Encoding};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSArray, NSString, NSURL};
use std::path::Path;
use std::time::{Duration, Instant};

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

// SAFETY: `CMTime` is `#[repr(C)]` with exactly the fields encoded here, in
// the same order, matching Core Media's `CMTime` layout.
unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING],
    );
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTimeRange {
    start: CMTime,
    duration: CMTime,
}

// SAFETY: `CMTimeRange` is `#[repr(C)]` of two `CMTime`s, which is the layout
// Core Media's `CMTimeRange` has.
unsafe impl Encode for CMTimeRange {
    const ENCODING: Encoding = Encoding::Struct("?", &[CMTime::ENCODING, CMTime::ENCODING]);
}

const VALID: u32 = 1;

fn seconds(s: f64) -> CMTime {
    CMTime {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "recordings are far shorter than i64::MAX / 600 seconds"
        )]
        value: (s * 600.0).round() as i64,
        timescale: 600,
        flags: VALID,
        epoch: 0,
    }
}

fn as_seconds(t: CMTime) -> f64 {
    if t.timescale == 0 {
        0.0
    } else {
        #[expect(
            clippy::cast_precision_loss,
            reason = "tick counts of a recording stay far below 2^52"
        )]
        let ticks = t.value as f64;
        ticks / f64::from(t.timescale)
    }
}

fn class(name: &str) -> Result<&'static AnyClass, String> {
    let c_name = std::ffi::CString::new(name).map_err(|e| format!("class name {name:?}: {e}"))?;
    AnyClass::get(&c_name).ok_or_else(|| format!("no class {name}"))
}

fn asset(path: &Path) -> Result<Retained<AnyObject>, String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let none: Option<&AnyObject> = None;
    let class = class("AVURLAsset")?;
    // SAFETY: `+[AVURLAsset URLAssetWithURL:options:]` takes an NSURL and a
    // nullable NSDictionary and returns an autoreleased AVURLAsset or nil,
    // which `Option<Retained<_>>` models.
    let made: Option<Retained<AnyObject>> =
        unsafe { msg_send![class, URLAssetWithURL: &*url, options: none] };
    made.ok_or_else(|| format!("can't open {}", path.display()))
}

fn first_track(asset: &AnyObject, kind: &str) -> Option<Retained<AnyObject>> {
    // The synchronous form: these are local files, already written.
    // SAFETY: `-[AVAsset tracksWithMediaType:]` takes an NSString media type
    // and returns an NSArray of AVAssetTrack, matching the declared types.
    let tracks: Retained<NSArray<AnyObject>> =
        unsafe { msg_send![asset, tracksWithMediaType: &*NSString::from_str(kind)] };
    tracks.firstObject()
}

/// The `AVMutableComposition` holding `video_track` whole and `audio_track`
/// shifted by `offset` and cut to the video's length. `video_length` is the
/// video asset's duration; `audio_length` the audio asset's.
fn compose(
    video_track: &AnyObject,
    audio_track: &AnyObject,
    video_length: CMTime,
    audio_length: CMTime,
    offset: f64,
) -> Result<Retained<AnyObject>, String> {
    let length = as_seconds(video_length);
    let class = class("AVMutableComposition")?;
    // SAFETY: `+[AVMutableComposition composition]` takes no arguments and
    // returns a new composition.
    let composition: Retained<AnyObject> = unsafe { msg_send![class, composition] };
    let add = |kind: &str| -> Option<Retained<AnyObject>> {
        // SAFETY: `-[AVMutableComposition addMutableTrackWithMediaType:
        // preferredTrackID:]` takes an NSString and an int32 track ID
        // (0 = kCMPersistentTrackID_Invalid, let AVFoundation pick) and
        // returns a track or nil.
        unsafe {
            msg_send![&composition, addMutableTrackWithMediaType: &*NSString::from_str(kind), preferredTrackID: 0i32]
        }
    };
    let picture = add("vide").ok_or("can't add a video track")?;
    let sound = add("soun").ok_or("can't add an audio track")?;
    let mut error: *mut AnyObject = std::ptr::null_mut();
    let whole = CMTimeRange {
        start: seconds(0.0),
        duration: video_length,
    };
    // SAFETY: `-[AVMutableCompositionTrack insertTimeRange:ofTrack:atTime:
    // error:]` takes a CMTimeRange, an AVAssetTrack, a CMTime and an
    // NSError** out-parameter, which `error` points to, and returns BOOL.
    let ok: bool = unsafe {
        msg_send![&picture, insertTimeRange: whole, ofTrack: video_track, atTime: seconds(0.0), error: &mut error]
    };
    if !ok {
        return Err("can't copy the video track".into());
    }
    // Audio that began before the video loses its head; audio that began
    // after it starts that much in.
    let skip = (-offset).max(0.0);
    let at = offset.max(0.0);
    let take = (as_seconds(audio_length) - skip).min(length - at);
    if take > 0.05 {
        let range = CMTimeRange {
            start: seconds(skip),
            duration: seconds(take),
        };
        // SAFETY: as for the video track above, with the audio track.
        let ok: bool = unsafe {
            msg_send![&sound, insertTimeRange: range, ofTrack: audio_track, atTime: seconds(at), error: &mut error]
        };
        if !ok {
            return Err("can't copy the audio track".into());
        }
    }
    Ok(composition)
}

/// Remove a partial or stale output; a file that is not there is fine.
fn remove_output(out: &Path) {
    if let Err(error) = std::fs::remove_file(out)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("mux: removing {} failed: {error}", out.display());
    }
}

/// Margin reserved inside `deadline` so `cancelExport`, completion settling,
/// and partial `.joined.mp4` unlinking finish strictly BEFORE `deadline`.
const CANCEL_MARGIN: Duration = Duration::from_millis(750);

/// Export `composition` to `out` without re-encoding, cancelling and
/// removing any partial `out` strictly before `deadline`. `export_cutoff` is
/// when the export itself must be done.
fn export(
    composition: &AnyObject,
    out: &Path,
    deadline: Instant,
    export_cutoff: Instant,
) -> Result<(), String> {
    remove_output(out);
    let class = class("AVAssetExportSession")?;
    // SAFETY: `+alloc` returns an uninitialised AVAssetExportSession, which
    // `-initWithAsset:presetName:` consumes (taking an AVAsset and an
    // NSString) and returns initialised or nil.
    let session: Option<Retained<AnyObject>> = unsafe {
        msg_send![msg_send![class, alloc], initWithAsset: composition, presetName: &*NSString::from_str("AVAssetExportPresetPassthrough")]
    };
    let session = session.ok_or("can't make an export session")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(&out.to_string_lossy()));
    // SAFETY: `-setOutputURL:` takes an NSURL and `-setOutputFileType:` an
    // NSString; both return void.
    unsafe {
        let () = msg_send![&session, setOutputURL: &*url];
        let () = msg_send![&session, setOutputFileType: &*NSString::from_str("public.mpeg-4")];
    }
    if Instant::now() >= export_cutoff {
        return Err("no shutdown time left to join sound".into());
    }
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let block = RcBlock::new(move || {
        // The receiver is gone once the wait gave up; nothing to tell then.
        done.send(()).ok();
    });
    // SAFETY: `-exportAsynchronouslyWithCompletionHandler:` takes a
    // `void (^)(void)` block, which `block` is; AVFoundation copies it, so
    // it outlives this call.
    unsafe {
        let () = msg_send![&session, exportAsynchronouslyWithCompletionHandler: &*block];
    }
    // Compute wait relative to the fixed `export_cutoff` AFTER launching
    // AVFoundation export so export startup/scheduling overhead never shifts
    // the cutoff past `deadline - CANCEL_MARGIN`.
    let export_wait = export_cutoff.saturating_duration_since(Instant::now());
    let timed_out = if export_wait.is_zero() {
        wait.try_recv().is_err()
    } else {
        wait.recv_timeout(export_wait).is_err()
    };
    if timed_out {
        // SAFETY: `-cancelExport` takes no arguments and returns void.
        unsafe {
            let () = msg_send![&session, cancelExport];
        }
        // Keep cancellation wait strictly inside `deadline`, leaving ~250 ms
        // for `remove_file(out)` so Quit never exits before partial cleanup.
        let cancel_wait = deadline
            .checked_sub(Duration::from_millis(250))
            .and_then(|d| d.checked_duration_since(Instant::now()))
            .unwrap_or(Duration::ZERO)
            .min(Duration::from_millis(500));
        if !cancel_wait.is_zero() {
            // Either way the export is cancelled; this only gives it time to
            // settle.
            wait.recv_timeout(cancel_wait).ok();
        }
        remove_output(out);
        return Err(format!(
            "joining the sound took over {} s",
            export_wait.as_secs().max(1)
        ));
    }
    // AVAssetExportSessionStatusCompleted.
    // SAFETY: `-[AVAssetExportSession status]` returns an NSInteger.
    let status: isize = unsafe { msg_send![&session, status] };
    if status != 3 {
        // SAFETY: `-[AVAssetExportSession error]` returns an NSError or nil.
        let error: Option<Retained<AnyObject>> = unsafe { msg_send![&session, error] };
        let text = error.map_or_else(
            || format!("status {status}"),
            |e| {
                // SAFETY: `-[NSError localizedDescription]` returns an NSString.
                let d: Retained<NSString> = unsafe { msg_send![&e, localizedDescription] };
                d.to_string()
            },
        );
        remove_output(out);
        return Err(format!("joining the sound failed: {text}"));
    }
    Ok(())
}

/// Write `video` with `audio`'s sound into `out`, completing or cancelling and
/// removing any partial `out` strictly before `deadline`. `offset` is how many
/// seconds after the video the audio began; the audio is cut to the video's
/// length. False when the audio file holds no sound.
pub(crate) fn merge(
    video: &Path,
    audio: &Path,
    offset: f64,
    out: &Path,
    deadline: Instant,
) -> Result<bool, String> {
    if Instant::now() + CANCEL_MARGIN >= deadline {
        return Err("no shutdown time left to join sound".into());
    }
    let video_asset = asset(video)?;
    let audio_asset = asset(audio)?;
    let video_track = first_track(&video_asset, "vide").ok_or("the video has no picture")?;
    let Some(audio_track) = first_track(&audio_asset, "soun") else {
        return Ok(false);
    };
    // SAFETY: `-[AVAsset duration]` returns a CMTime, which `CMTime`
    // mirrors field for field.
    let video_length: CMTime = unsafe { msg_send![&video_asset, duration] };
    // SAFETY: as above, for the audio asset.
    let audio_length: CMTime = unsafe { msg_send![&audio_asset, duration] };
    let composition = compose(
        &video_track,
        &audio_track,
        video_length,
        audio_length,
        offset,
    )?;
    let Some(export_cutoff) = deadline.checked_sub(CANCEL_MARGIN) else {
        return Err("no shutdown time left to join sound".into());
    };
    export(&composition, out, deadline, export_cutoff)?;
    Ok(true)
}
