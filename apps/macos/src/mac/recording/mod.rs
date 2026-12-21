//! Recordings of an Agent Display: a video through ScreenCaptureKit's
//! recording output, and beside it a timeline, one JSON line per agent
//! action with its offset into the video.
//!
//! A recording has a stream of its own at the display's full size, so the
//! Viewer's and thumbnails' rates and sizes don't change the video. It ends
//! when the agent stops it, when the display ends, or after `LONGEST`.
//!
//! Its sound comes from a second stream that hears only the apps whose
//! every window is on the display (`model::heard_apps`): macOS separates
//! audio by app, not by window, so an app the user also has open stays
//! silent. The stream follows apps as they come and go; at the end the
//! sound goes into the video (`mux`).

use agent_screen_model::model::DisplayId;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod completion;
mod lifecycle;
mod privacy;
#[cfg(test)]
mod privacy_tests;
mod sound;
mod state;
#[cfg(test)]
mod tests;
mod timeline;

use lifecycle::{Recording, finish};
pub(crate) use lifecycle::{note, pointer, start_reserved};
pub(crate) use privacy::{clear_takeover, set_takeover};
use state::{Finishing, Shared, Ticket};
pub(crate) use timeline::sanitize_action;

/// A recording stops by itself after this long, so a forgotten one doesn't
/// fill the disk.
pub(crate) const LONGEST: Duration = Duration::from_mins(30);

/// Main-thread reservation for `start_reserved`, ensuring `end_display`
/// running before the background worker starts always cancels this start.
pub(crate) struct StartTicket(Ticket<'static, Recording>);

/// Owned active recording taken synchronously on the main thread when a
/// display ends, so a delayed background worker finishes only this recording
/// and can never stop a successor on a reused display ID.
pub(crate) struct PendingStop(Finishing<'static, Recording>);

impl PendingStop {
    /// Finalize this recording off the main thread. Blocking.
    pub(crate) fn finish(self) -> Done {
        finish(self.0)
    }
}

/// Deletes partial files of a start that didn't become an active recording.
struct PartialFiles(Vec<PathBuf>);

impl PartialFiles {
    fn keep(&mut self) {
        self.0.clear();
    }
}

impl Drop for PartialFiles {
    fn drop(&mut self) {
        for path in self.0.drain(..) {
            discard(&path);
        }
    }
}

fn discard(path: &Path) {
    if let Err(error) = fs_err::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("recording: removing {} failed: {error}", path.display());
    }
}

static RECORDINGS: Shared<Recording> = Shared::new();

/// What a finished recording left.
pub(crate) struct Done {
    pub codec: &'static str,
    pub video: PathBuf,
    pub timeline: PathBuf,
    pub seconds: f64,
    pub actions: usize,
    /// Why the video may be unusable, if ScreenCaptureKit said so.
    pub problem: Option<String>,
    /// The apps whose sound is in the video, and those left out because
    /// they also have windows elsewhere.
    pub heard: Vec<String>,
    pub left_out: Vec<String>,
    /// Why the video has no sound, when it has none for a reason.
    pub sound_problem: Option<String>,
}

/// The folder recordings go to: ~/Movies/Agent Screen.
pub(crate) fn folder() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home).join("Movies").join("Agent Screen")
}

/// True while display `id` is starting or being recorded.
pub(crate) fn is_recording(id: DisplayId) -> bool {
    RECORDINGS.is_recording(id)
}

/// True while any display is starting, being recorded, or finalizing.
pub(crate) fn any_active() -> bool {
    RECORDINGS.any_active()
}

/// Reserve display `id` synchronously on the main thread before spawning
/// `start_reserved`, so `end_display` running before the worker starts always
/// cancels it.
pub(crate) fn reserve(id: DisplayId) -> Result<StartTicket, String> {
    RECORDINGS.reserve(id).map(StartTicket)
}

/// Cancel a start of display `id` in flight, or take its active recording
/// synchronously so a background worker finishes only this recording.
pub(crate) fn take_for_stop(id: DisplayId) -> Option<PendingStop> {
    RECORDINGS
        .take_under_lock(id, |tok| privacy::detach_recording(id, tok))
        .map(PendingStop)
}

/// Bounded shutdown budget for `stop_all()` so Quit and first-SIGTERM wait
/// for parallel finalizers without hanging indefinitely on a stalled native
/// call or filesystem operation. A second SIGTERM still exits immediately.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(180);

/// Finish every recording before the app quits: refuse new ones, cancel
/// those still starting, finalize active ones in parallel on detached threads,
/// and wait up to `SHUTDOWN_WAIT` for all in-flight starts and finalizers to
/// settle. Blocking, and safe to call again.
pub(crate) fn stop_all() {
    let (active, deadline) =
        RECORDINGS.begin_shutdown_under_lock(SHUTDOWN_WAIT, privacy::detach_recording);
    for rec in active {
        std::thread::spawn(move || {
            finish(rec);
        });
    }
    if !RECORDINGS.wait_idle_until(deadline) {
        tracing::warn!(
            "recording shutdown reached {} s with finalizers still in flight; quitting anyway",
            SHUTDOWN_WAIT.as_secs()
        );
    }
}
