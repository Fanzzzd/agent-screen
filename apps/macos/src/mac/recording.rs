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
use agent_screen_model::recording_playback::{self, Size};
use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutput, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A recording stops by itself after this long, so a forgotten one doesn't
/// fill the disk.
pub const LONGEST: Duration = Duration::from_secs(30 * 60);

/// Shared delegate completion state for one `SCRecordingOutput`.
///
/// Storing the `mpsc::Sender` inside `Option` lets deferred cleanup release
/// our Rust channel sender immediately on timeout (even if ScreenCaptureKit
/// 11's internal `ActiveRecordingDelegates` table retains the native output
/// and delegate until macOS delivers a late terminal callback). Arming
/// `delete_on_terminal` lets any late callback unlink an abandoned partial
/// file safely after writer completion without keeping `in_flight > 0`.
struct CallbackState {
    tx: Option<mpsc::Sender<Result<(), String>>>,
    delete_on_terminal: Option<PathBuf>,
    terminal: bool,
}

impl CallbackState {
    fn new() -> (Arc<Mutex<Self>>, mpsc::Receiver<Result<(), String>>) {
        let (tx, rx) = mpsc::channel();
        (
            Arc::new(Mutex::new(Self {
                tx: Some(tx),
                delete_on_terminal: None,
                terminal: false,
            })),
            rx,
        )
    }

    fn complete(state: &Arc<Mutex<Self>>, result: Result<(), String>) {
        let (tx, delete_path) = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.terminal = true;
            (guard.tx.take(), guard.delete_on_terminal.take())
        };
        if let Some(tx) = tx {
            let _ = tx.send(result);
        }
        if let Some(path) = delete_path {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Arm unlink-on-terminal for `file`. Returns `true` if the delegate has
    /// already fired (in which case `file` was unlinked and the sender dropped).
    fn arm_delete(state: &Arc<Mutex<Self>>, file: PathBuf) -> bool {
        let already_terminal = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.terminal {
                guard.tx = None;
                guard.delete_on_terminal = None;
                true
            } else {
                guard.delete_on_terminal = Some(file.clone());
                false
            }
        };
        if already_terminal {
            let _ = std::fs::remove_file(file);
        }
        already_terminal
    }

    /// Drop the channel sender without disarming `delete_on_terminal`.
    fn release_sender(state: &Arc<Mutex<Self>>) {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.tx = None;
    }

    /// Drop the channel sender and unlink any armed `delete_on_terminal` path
    /// once terminal confirmation or delegate deallocation has been observed.
    fn finish_unlink(state: &Arc<Mutex<Self>>) {
        let path = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.tx = None;
            guard.delete_on_terminal.take()
        };
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The sound side of a recording.
struct Sound {
    stream: SCStream,
    output: SCRecordingOutput,
    file: PathBuf,
    began: Arc<Mutex<Option<Instant>>>,
    finished: mpsc::Receiver<Result<(), String>>,
    cb_state: Arc<Mutex<CallbackState>>,
    /// Names of the apps heard at any point, and of those left out.
    heard: Arc<Mutex<std::collections::BTreeSet<String>>>,
    left_out: Arc<Mutex<std::collections::BTreeSet<String>>>,
    running: Arc<std::sync::atomic::AtomicBool>,
}

struct Recording {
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
    cb_state: Arc<Mutex<CallbackState>>,
    actions: usize,
}

/// One display's place in the registry. A recording holds its `Starting`
/// slot while ScreenCaptureKit sets up, so a second start, a stop or a quit
/// during that setup finds it. Active recordings live behind their own mutex
/// so `with_active` never holds the registry lock across native duration reads
/// or buffered timeline writes.
enum Slot<R> {
    Starting {
        token: u64,
        cancelled: bool,
    },
    Active {
        token: u64,
        recording: Arc<Mutex<Option<R>>>,
    },
}

struct Registry<R> {
    slots: BTreeMap<DisplayId, Slot<R>>,
    shutting_down: bool,
    /// Single shared deadline initialized on the first `stop_all()` call so
    /// repeat shutdown calls (e.g. `on_app_quit` after `applicationShouldTerminate`)
    /// never wait a second full 180 s budget when a finalizer is stalled.
    shutdown_deadline: Option<Instant>,
    next_token: u64,
    /// Starts holding a `Ticket`, active recordings in `finish()`, plus any
    /// deferred partial-file cleanup watchers. `any_active()` stays true and
    /// `stop_all()` waits (up to `shutdown_deadline`) until this reaches 0.
    in_flight: usize,
}

/// The registry and the signal that its in-flight starts and finalizations
/// have all ended. Generic over the recording so tests need no
/// ScreenCaptureKit.
struct Shared<R> {
    state: Mutex<Registry<R>>,
    idle: Condvar,
}

/// A reserved `Starting` slot. Dropping it frees the slot if it is still
/// ours and wakes `wait_idle`, so every early return or cancelled cleanup of
/// `start_reserved` keeps `in_flight > 0` until teardown finishes.
struct Ticket<'a, R> {
    shared: &'a Shared<R>,
    id: DisplayId,
    token: u64,
}

/// An active recording extracted from the registry to be finalized. Holding
/// this guard keeps `in_flight > 0` so `any_active()` stays true and
/// `stop_all()` waits for MP4, timeline, and sound finalization to finish.
struct Finishing<'a, R> {
    shared: &'a Shared<R>,
    id: DisplayId,
    recording: Option<Arc<Mutex<Option<R>>>>,
}

/// Tracks a detached background cleanup task (such as a deferred partial-file
/// watcher waiting on a late ScreenCaptureKit delegate callback) in
/// `in_flight` so `stop_all()` waits for it within the shared shutdown budget.
struct InFlightGuard<'a, R>(&'a Shared<R>);

impl<R> Drop for InFlightGuard<'_, R> {
    fn drop(&mut self) {
        let mut all = self.0.lock();
        all.in_flight -= 1;
        drop(all);
        self.0.idle.notify_all();
    }
}

/// Main-thread reservation for `start_reserved`, ensuring `end_display`
/// running before the background worker starts always cancels this start.
pub struct StartTicket(Ticket<'static, Recording>);

/// Owned active recording taken synchronously on the main thread when a
/// display ends, so a delayed background worker finishes only this recording
/// and can never stop a successor on a reused display ID.
pub struct PendingStop(Finishing<'static, Recording>);

impl PendingStop {
    /// Finalize this recording off the main thread. Blocking.
    pub fn finish(self) -> Done {
        finish(self.0)
    }
}

impl<R> Shared<R> {
    const fn new() -> Self {
        Shared {
            state: Mutex::new(Registry {
                slots: BTreeMap::new(),
                shutting_down: false,
                shutdown_deadline: None,
                next_token: 1,
                in_flight: 0,
            }),
            idle: Condvar::new(),
        }
    }

    fn track_in_flight(&self) -> InFlightGuard<'_, R> {
        let mut all = self.lock();
        all.in_flight += 1;
        InFlightGuard(self)
    }

    fn shutdown_deadline(&self) -> Option<Instant> {
        self.lock().shutdown_deadline
    }

    fn lock(&self) -> MutexGuard<'_, Registry<R>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reserve display `id` for a start, atomically with the check.
    fn reserve(&self, id: DisplayId) -> Result<Ticket<'_, R>, String> {
        let mut all = self.lock();
        if all.shutting_down {
            return Err("Agent Screen is quitting; recording can't start".into());
        }
        if all.slots.contains_key(&id) {
            return Err("display is already being recorded; stop that recording first".into());
        }
        let token = all.next_token;
        all.next_token += 1;
        all.slots.insert(
            id,
            Slot::Starting {
                token,
                cancelled: false,
            },
        );
        all.in_flight += 1;
        Ok(Ticket {
            shared: self,
            id,
            token,
        })
    }

    fn is_recording(&self, id: DisplayId) -> bool {
        self.lock().slots.contains_key(&id)
    }

    fn any_active(&self) -> bool {
        let all = self.lock();
        !all.slots.is_empty() || all.in_flight > 0
    }

    fn with_active<T>(&self, id: DisplayId, f: impl FnOnce(&mut R) -> T) -> Option<T> {
        let handle = match self.lock().slots.get(&id) {
            Some(Slot::Active { recording, .. }) => recording.clone(),
            _ => return None,
        };
        let mut guard = handle.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_mut().map(f)
    }

    /// Take the active recording of `id` out wrapped in a `Finishing` guard,
    /// or cancel a start in flight (`None`).
    fn take(&self, id: DisplayId) -> Option<Finishing<'_, R>> {
        let mut all = self.lock();
        match all.slots.remove(&id)? {
            Slot::Active { recording, .. } => {
                all.in_flight += 1;
                Some(Finishing {
                    shared: self,
                    id,
                    recording: Some(recording),
                })
            }
            Slot::Starting { token, .. } => {
                all.slots.insert(
                    id,
                    Slot::Starting {
                        token,
                        cancelled: true,
                    },
                );
                None
            }
        }
    }

    /// Take the active recording of `id` out, if it is still the one with
    /// `token`: a timer of an older recording finds a newer one and leaves it.
    fn take_token(&self, id: DisplayId, token: u64) -> Option<Finishing<'_, R>> {
        let mut all = self.lock();
        match all.slots.get(&id) {
            Some(Slot::Active { token: t, .. }) if *t == token => {}
            _ => return None,
        }
        match all.slots.remove(&id) {
            Some(Slot::Active { recording, .. }) => {
                all.in_flight += 1;
                Some(Finishing {
                    shared: self,
                    id,
                    recording: Some(recording),
                })
            }
            _ => None,
        }
    }

    /// Refuse new starts, cancel those in flight, initialize the shared
    /// shutdown deadline on the first call, and take out every active
    /// recording wrapped in `Finishing`. Repeating it finds nothing new and
    /// returns the same shared deadline so `on_app_quit` never waits a second
    /// full budget after `applicationShouldTerminate` already timed out.
    fn begin_shutdown_with(&self, budget: Duration) -> (Vec<Finishing<'_, R>>, Instant) {
        let mut all = self.lock();
        all.shutting_down = true;
        let deadline = *all
            .shutdown_deadline
            .get_or_insert_with(|| Instant::now() + budget);
        let mut taken = Vec::new();
        let ids: Vec<DisplayId> = all.slots.keys().copied().collect();
        for id in ids {
            match all.slots.remove(&id) {
                Some(Slot::Active { recording, .. }) => {
                    all.in_flight += 1;
                    taken.push(Finishing {
                        shared: self,
                        id,
                        recording: Some(recording),
                    });
                }
                Some(Slot::Starting { token, .. }) => {
                    all.slots.insert(
                        id,
                        Slot::Starting {
                            token,
                            cancelled: true,
                        },
                    );
                }
                None => {}
            }
        }
        (taken, deadline)
    }

    #[cfg(test)]
    fn begin_shutdown(&self) -> Vec<Finishing<'_, R>> {
        self.begin_shutdown_with(SHUTDOWN_WAIT).0
    }

    /// Wait until no start, finalization, or deferred cleanup is in flight, at
    /// most until `deadline`. Returns immediately if `deadline` already passed.
    fn wait_idle_until(&self, deadline: Instant) -> bool {
        let mut all = self.lock();
        while all.in_flight > 0 {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, _) = self
                .idle
                .wait_timeout(all, remaining)
                .unwrap_or_else(|e| e.into_inner());
            all = next;
        }
        true
    }

    /// Wait until no start or finalization is in flight, at most `limit`.
    #[cfg(test)]
    fn wait_idle(&self, limit: Duration) -> bool {
        self.wait_idle_until(Instant::now() + limit)
    }
}

impl<R> Ticket<'_, R> {
    fn is_cancelled(&self) -> bool {
        let all = self.shared.lock();
        all.shutting_down
            || !matches!(
                all.slots.get(&self.id),
                Some(Slot::Starting { token, cancelled: false, .. }) if *token == self.token
            )
    }

    /// Make the recording active, unless the start was cancelled or the app
    /// is quitting. On `Err(recording)`, the `Starting` slot and `in_flight`
    /// count stay active until `Ticket` drops after teardown finishes.
    fn promote(&self, recording: R) -> Result<(), R> {
        let mut all = self.shared.lock();
        let ours = matches!(
            all.slots.get(&self.id),
            Some(Slot::Starting { token, cancelled: false, .. }) if *token == self.token
        );
        if !ours || all.shutting_down {
            return Err(recording);
        }
        all.slots.insert(
            self.id,
            Slot::Active {
                token: self.token,
                recording: Arc::new(Mutex::new(Some(recording))),
            },
        );
        Ok(())
    }
}

impl<R> Drop for Ticket<'_, R> {
    fn drop(&mut self) {
        let mut all = self.shared.lock();
        if matches!(
            all.slots.get(&self.id),
            Some(Slot::Starting { token, .. }) if *token == self.token
        ) {
            all.slots.remove(&self.id);
        }
        all.in_flight -= 1;
        drop(all);
        self.shared.idle.notify_all();
    }
}

impl<R> Finishing<'_, R> {
    fn take_recording(&mut self) -> R {
        self.recording
            .take()
            .expect("Finishing consumed once")
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("Active recording consumed once")
    }
}

impl<R> Drop for Finishing<'_, R> {
    fn drop(&mut self) {
        let mut all = self.shared.lock();
        all.in_flight -= 1;
        drop(all);
        self.shared.idle.notify_all();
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
            let _ = std::fs::remove_file(path);
        }
    }
}

static RECORDINGS: Shared<Recording> = Shared::new();

/// What a finished recording left.
pub struct Done {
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

/// The apps display `id` lets a recording hear, as ScreenCaptureKit
/// knows them, with the names of those heard and left out.
fn heard_apps(
    id: DisplayId,
    content: &SCShareableContent,
) -> (Vec<SCRunningApplication>, Vec<String>, Vec<String>) {
    let shown = super::cg::on_screen_ids();
    let windows: Vec<(i32, agent_screen_model::model::Rect, bool)> = super::cg::all_windows()
        .into_iter()
        .map(|w| (w.target.pid, w.bounds, shown.contains(&w.target.window_id)))
        .collect();
    let area = super::cg::display_bounds(id);
    let (heard, left_out) = agent_screen_model::model::heard_apps(&windows, &area);
    log::debug!("display {id} at {area:?}: hears pids {heard:?}, leaves out {left_out:?}");
    let apps = content.applications();
    let name = |pid: &i32| {
        apps.iter()
            .find(|a| a.process_id() == *pid)
            .map(|a| a.application_name())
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

/// Maximum time a deferred partial-cleanup watcher waits for a late
/// ScreenCaptureKit terminal delegate callback before dropping our `in_flight`
/// guard and channel sender so Quit/SIGTERM never waits indefinitely or
/// consumes the full 180 s budget when ScreenCaptureKit omits a callback.
const DEFERRED_CLEANUP_WAIT: Duration = Duration::from_secs(30);

/// Interactive wait for a normal `stop` / `end_display` call; if shutdown
/// (`stop_all`) is active or starts mid-wait, extends to the full remaining
/// shutdown deadline so Quit never exits while an active writer is finalizing.
const FINISH_WAIT: Duration = Duration::from_secs(5);

/// Wait for a recording delegate callback (`Ok`) or delegate deallocation
/// (`Err(Disconnected)`). Uses `interactive_wait` normally, and automatically
/// extends to `shutdown_deadline()` whenever Quit is active or starts mid-wait.
fn wait_for_terminal_with(
    finished: &mpsc::Receiver<Result<(), String>>,
    interactive_wait: Duration,
    shutdown_deadline: impl Fn() -> Option<Instant>,
) -> Result<Result<(), String>, mpsc::RecvTimeoutError> {
    let mut deadline = shutdown_deadline().unwrap_or_else(|| Instant::now() + interactive_wait);
    loop {
        let now = Instant::now();
        if let Some(sd) = shutdown_deadline() {
            deadline = sd;
        }
        let Some(left) = deadline.checked_duration_since(now) else {
            return Err(mpsc::RecvTimeoutError::Timeout);
        };
        match finished.recv_timeout(left.min(Duration::from_millis(250))) {
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            other => return other,
        }
    }
}

/// Wait for a deferred partial-cleanup watcher: bounded strictly by `max_wait`,
/// and also clamped by `shutdown_deadline()` if Quit is active with less time
/// remaining. Never invokes blocking native ScreenCaptureKit calls.
fn wait_for_deferred_with(
    finished: &mpsc::Receiver<Result<(), String>>,
    max_wait: Duration,
    shutdown_deadline: impl Fn() -> Option<Instant>,
) -> Result<Result<(), String>, mpsc::RecvTimeoutError> {
    let cap = Instant::now() + max_wait;
    loop {
        let now = Instant::now();
        let deadline = shutdown_deadline().map_or(cap, |sd| sd.min(cap));
        let Some(left) = deadline.checked_duration_since(now) else {
            return Err(mpsc::RecvTimeoutError::Timeout);
        };
        match finished.recv_timeout(left.min(Duration::from_millis(250))) {
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            other => return other,
        }
    }
}

/// Stop a recording stream, detach its recording output (retrying once if the
/// first removal errored), drop our Rust `output` and `stream` handles so an
/// unstarted output immediately deallocates its delegate and closes `finished`,
/// and wait up to `drain` for either a terminal delegate callback (`Ok`) or
/// delegate deallocation (`Err(Disconnected)`). Returns `false` only on
/// `RecvTimeoutError::Timeout`, when a started writer is still finalizing.
fn stop_and_detach(
    stream: SCStream,
    output: SCRecordingOutput,
    finished: &mpsc::Receiver<Result<(), String>>,
    drain: Duration,
) -> bool {
    let _ = stream.stop_capture();
    if stream.remove_recording_output(&output).is_err() {
        let _ = stream.stop_capture();
        let _ = stream.remove_recording_output(&output);
    }
    drop(output);
    drop(stream);
    !matches!(
        finished.recv_timeout(drain),
        Err(mpsc::RecvTimeoutError::Timeout)
    )
}

/// Hand an unconfirmed partial file to a strictly bounded background watcher
/// tracked in `in_flight` (holding NO `SCStream` / `SCRecordingOutput` and
/// making NO blocking native calls). On terminal callback or delegate
/// deallocation it unlinks `file`; if `DEFERRED_CLEANUP_WAIT` expires first,
/// it releases our `mpsc::Sender` and drops `InFlightGuard` while leaving
/// `delete_on_terminal` armed so any late callback still unlinks `file`.
fn defer_unlink_after_terminal(
    finished: mpsc::Receiver<Result<(), String>>,
    file: PathBuf,
    cb_state: Arc<Mutex<CallbackState>>,
) {
    if CallbackState::arm_delete(&cb_state, file.clone()) {
        return;
    }
    log::warn!(
        "recording teardown did not confirm delegate completion for {}; deferring partial cleanup for up to {} s",
        file.display(),
        DEFERRED_CLEANUP_WAIT.as_secs()
    );
    let in_flight = RECORDINGS.track_in_flight();
    let _ = std::thread::Builder::new()
        .name("recording-deferred-cleanup".into())
        .spawn(move || {
            let _guard = in_flight;
            let outcome = wait_for_deferred_with(&finished, DEFERRED_CLEANUP_WAIT, || {
                RECORDINGS.shutdown_deadline()
            });
            match outcome {
                Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    CallbackState::finish_unlink(&cb_state);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    CallbackState::release_sender(&cb_state);
                    log::warn!(
                        "recording deferred cleanup timed out after {} s without delegate callback for {}; releasing wait guard (any late callback will still unlink it)",
                        DEFERRED_CLEANUP_WAIT.as_secs(),
                        file.display()
                    );
                }
            }
        });
}

/// Hold `in_flight` for a real video recording whose interactive 5 s wait
/// timed out, so a subsequent Quit (`stop_all`) waits for the late writer to
/// finish (extending to `shutdown_deadline` if Quit starts) before exiting.
fn defer_wait_after_terminal(
    finished: mpsc::Receiver<Result<(), String>>,
    cb_state: Arc<Mutex<CallbackState>>,
    video: PathBuf,
) {
    let in_flight = RECORDINGS.track_in_flight();
    let _ = std::thread::Builder::new()
        .name("recording-late-video-wait".into())
        .spawn(move || {
            let _guard = in_flight;
            let outcome = wait_for_terminal_with(&finished, DEFERRED_CLEANUP_WAIT, || {
                RECORDINGS.shutdown_deadline()
            });
            CallbackState::release_sender(&cb_state);
            if matches!(outcome, Err(mpsc::RecvTimeoutError::Timeout)) {
                log::warn!(
                    "late video writer for {} did not report completion before wait limit; releasing wait guard",
                    video.display()
                );
            }
        });
}

/// Tear down an unpromoted stream/output and remove `file` once the recording
/// delegate confirms completion or deallocates without starting.
fn cleanup_partial_output(
    stream: SCStream,
    output: SCRecordingOutput,
    finished: mpsc::Receiver<Result<(), String>>,
    cb_state: Arc<Mutex<CallbackState>>,
    file: PathBuf,
    drain: Duration,
) {
    if stop_and_detach(stream, output, &finished, drain) {
        CallbackState::release_sender(&cb_state);
        let _ = std::fs::remove_file(&file);
        return;
    }
    defer_unlink_after_terminal(finished, file, cb_state);
}

/// Start the sound stream for display `id`, writing to `file`.
fn start_sound(id: DisplayId, file: &Path) -> Result<Sound, String> {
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
    let (cb_state, finished) = CallbackState::new();
    let failed_state = cb_state.clone();
    let finish_state = cb_state.clone();
    let mark = began.clone();
    let callbacks = RecordingCallbacks::new()
        .on_start(move || {
            mark.lock().unwrap().get_or_insert_with(Instant::now);
        })
        .on_fail(move |error| {
            CallbackState::complete(&failed_state, Err(error));
        })
        .on_finish(move || {
            CallbackState::complete(&finish_state, Ok(()));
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
            cb_state,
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
        let mut pids: Vec<i32> = apps.iter().map(|a| a.process_id()).collect();
        std::thread::spawn(move || {
            while running.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                let Ok(content) = SCShareableContent::get() else {
                    continue;
                };
                let (apps, names, left) = heard_apps(id, &content);
                let now: Vec<i32> = apps.iter().map(|a| a.process_id()).collect();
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
                        heard.lock().unwrap().extend(names);
                        left_out.lock().unwrap().extend(left);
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
        cb_state,
        heard,
        left_out,
        running,
    })
}

/// The folder recordings go to: ~/Movies/Agent Screen.
pub fn folder() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home).join("Movies").join("Agent Screen")
}

/// True while display `id` is starting or being recorded.
pub fn is_recording(id: DisplayId) -> bool {
    RECORDINGS.is_recording(id)
}

/// True while any display is starting, being recorded, or finalizing.
pub fn any_active() -> bool {
    RECORDINGS.any_active()
}

/// Reserve display `id` synchronously on the main thread before spawning
/// `start_reserved`, so `end_display` running before the worker starts always
/// cancels it.
pub fn reserve(id: DisplayId) -> Result<StartTicket, String> {
    RECORDINGS.reserve(id).map(StartTicket)
}

/// Cancel a start of display `id` in flight, or take its active recording
/// synchronously so a background worker finishes only this recording.
pub fn take_for_stop(id: DisplayId) -> Option<PendingStop> {
    RECORDINGS.take(id).map(PendingStop)
}

const CANCELLED: &str = "the recording was cancelled before it started";

/// Start recording the display reserved by `ticket`, whose label names the
/// files. Blocking.
pub fn start_reserved(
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
    let video = folder.join(format!("{base}.mp4"));
    let sound_file = folder.join(format!(".{base}.sound.mov"));
    let timeline = folder.join(format!("{base}.timeline.jsonl"));

    let bounds = super::cg::display_bounds(id);
    let mut pixels =
        super::cg::pixel_size(id).unwrap_or((bounds.width as u32, bounds.height as u32));
    // Test builds may record at one pixel per point, to compare the cost.
    if cfg!(debug_assertions) && std::env::var("AGENTSCREEN_RECORD_SCALE").as_deref() == Ok("1") {
        pixels = (bounds.width as u32, bounds.height as u32);
    }
    let filter = super::screenshot::filter(id, true, false)?;
    let configuration = SCStreamConfiguration::new()
        .with_width(pixels.0)
        .with_height(pixels.1)
        .with_pixel_format(PixelFormat::BGRA)
        .with_minimum_frame_interval(&CMTime::new(1, 30))
        .with_shows_cursor(false)
        .with_queue_depth(6);
    let stream = SCStream::new(&filter, &configuration).map_err(|e| e.to_string())?;
    let output_configuration = SCRecordingOutputConfiguration::new().map_err(|e| e.to_string())?;
    let codecs = output_configuration.available_video_codecs();
    let identifiers = codecs.iter().map(|c| c.identifier()).collect::<Vec<_>>();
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
    let output_configuration = output_configuration
        .with_output_url(&video)
        .map_err(|e| e.to_string())?
        .with_video_codec(selected)
        .with_output_file_type(SCRecordingOutputFileType::MP4);
    let began = Arc::new(Mutex::new(None));
    let (cb_state, finished) = CallbackState::new();
    let failed_state = cb_state.clone();
    let finish_state = cb_state.clone();
    let start_mark = began.clone();
    let callbacks = RecordingCallbacks::new()
        .on_start(move || {
            start_mark
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(Instant::now);
        })
        .on_fail(move |error| {
            log::warn!("recording of display {id} failed: {error}");
            CallbackState::complete(&failed_state, Err(error));
        })
        .on_finish(move || {
            CallbackState::complete(&finish_state, Ok(()));
        });
    let output = SCRecordingOutput::new_with_delegate(&output_configuration, callbacks)
        .ok_or("ScreenCaptureKit wouldn't make a recording output")?;
    stream
        .add_recording_output(&output)
        .map_err(|e| e.to_string())?;
    if ticket.0.is_cancelled() {
        let _ = stream.remove_recording_output(&output);
        return Err(CANCELLED.into());
    }
    let logical = Size {
        width: bounds.width,
        height: bounds.height,
    };
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&timeline)
        .map_err(|e| format!("can't write {}: {e}", timeline.display()))?;
    let mut partial = PartialFiles(vec![timeline.clone(), video.clone()]);
    let mut writer = BufWriter::new(file);
    writeln!(
        writer,
        "{}",
        recording_playback::metadata(
            logical,
            Size {
                width: pixels.0 as f64,
                height: pixels.1 as f64
            },
            agent_screen_model::model::shot_scale((bounds.width, bounds.height)),
            codec
        )
    )
    .map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())?;
    if let Err(error) = stream.start_capture() {
        drop(writer);
        partial.keep();
        let _ = std::fs::remove_file(&timeline);
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_state,
            video,
            Duration::from_secs(5),
        );
        return Err(error.to_string());
    }
    if ticket.0.is_cancelled() {
        // Stop video immediately without starting the blocking sound stream.
        drop(writer);
        partial.keep();
        let _ = std::fs::remove_file(&timeline);
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_state,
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
        cb_state,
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
    Ok((video, timeline, codec))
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
        cb_state,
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
                    sound.cb_state,
                    sound.file,
                    Duration::from_secs(5),
                );
            })
        });
        cleanup_partial_output(
            stream,
            output,
            finished,
            cb_state,
            video,
            Duration::from_secs(5),
        );
        if let Some(handle) = sound_handle {
            let _ = handle.join();
        }
    });
    drop(writer);
    let _ = std::fs::remove_file(&timeline);
}

/// Add a line to display `id`'s timeline, if it is being recorded:
/// `event` with `t`, the seconds into the video.
fn clock(recording: &Recording) -> Option<f64> {
    (*recording.began.lock().unwrap_or_else(|e| e.into_inner()))?;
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

pub fn note(id: DisplayId, mut event: Value) {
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
pub fn pointer(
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

/// Bounded shutdown budget for `stop_all()` so Quit and first-SIGTERM wait
/// for parallel finalizers without hanging indefinitely on a stalled native
/// call or filesystem operation. A second SIGTERM still exits immediately.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(180);

/// Finish every recording before the app quits: refuse new ones, cancel
/// those still starting, finalize active ones in parallel on detached threads,
/// and wait up to `SHUTDOWN_WAIT` for all in-flight starts and finalizers to
/// settle. Blocking, and safe to call again.
pub fn stop_all() {
    let (active, deadline) = RECORDINGS.begin_shutdown_with(SHUTDOWN_WAIT);
    for rec in active {
        std::thread::spawn(move || {
            finish(rec);
        });
    }
    if !RECORDINGS.wait_idle_until(deadline) {
        log::warn!(
            "recording shutdown reached {} s with finalizers still in flight; quitting anyway",
            SHUTDOWN_WAIT.as_secs()
        );
    }
}

fn finish(mut active: Finishing<'_, Recording>) -> Done {
    let id = active.id;
    let recording = active.take_recording();
    let last_clock = clock(&recording).unwrap_or(0.0);
    // Stop capture before any sidecar flush can wait on disk I/O.
    let _ = recording.stream.remove_recording_output(&recording.output);
    let _ = recording.stream.stop_capture();
    let started = recording
        .began
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    let (
        video_wait,
        seconds,
        sound,
        video,
        timeline,
        mut writer,
        codec,
        mut timeline_failed,
        began,
        finished,
        cb_state,
        actions,
    ) = if !started {
        // Capture never reported a first frame: drop `output` and `stream`
        // before waiting so an unstarted output immediately deallocates
        // its delegate (`Err(Disconnected)`) instead of waiting out the
        // full interactive or shutdown budget.
        let Recording {
            sound,
            stream,
            output,
            video,
            timeline,
            writer,
            codec,
            timeline_failed,
            began,
            finished,
            cb_state,
            actions,
            ..
        } = recording;
        drop(output);
        drop(stream);
        let video_wait =
            wait_for_terminal_with(&finished, FINISH_WAIT, || RECORDINGS.shutdown_deadline());
        (
            video_wait,
            last_clock,
            sound,
            video,
            timeline,
            writer,
            codec,
            timeline_failed,
            began,
            finished,
            cb_state,
            actions,
        )
    } else {
        let video_wait = wait_for_terminal_with(&recording.finished, FINISH_WAIT, || {
            RECORDINGS.shutdown_deadline()
        });
        let seconds = clock(&recording).unwrap_or(last_clock).max(last_clock);
        let Recording {
            sound,
            stream,
            output,
            video,
            timeline,
            writer,
            codec,
            timeline_failed,
            began,
            finished,
            cb_state,
            actions,
            ..
        } = recording;
        drop(output);
        drop(stream);
        (
            video_wait,
            seconds,
            sound,
            video,
            timeline,
            writer,
            codec,
            timeline_failed,
            began,
            finished,
            cb_state,
            actions,
        )
    };
    let problem = match video_wait {
        Ok(Ok(())) => {
            CallbackState::release_sender(&cb_state);
            None
        }
        Ok(Err(error)) => {
            CallbackState::release_sender(&cb_state);
            Some(error)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            CallbackState::release_sender(&cb_state);
            Some("the video stream never started".into())
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if RECORDINGS.shutdown_deadline().is_none() {
                defer_wait_after_terminal(finished, cb_state, video.clone());
            } else {
                CallbackState::release_sender(&cb_state);
            }
            Some("the video took more than 5 s to finish writing".into())
        }
    };
    if let Err(error) = writer.flush() {
        timeline_failed = true;
        log::warn!("timeline flush: {error}");
    }
    let complete = !timeline_failed && problem.is_none();
    if let Err(error) = writeln!(
        writer,
        "{}",
        recording_playback::timeline_end(seconds, complete)
    ) {
        log::warn!("timeline of {}: {error}", video.display());
    }
    if let Err(error) = writer.flush() {
        log::warn!("timeline footer flush: {error}");
    }
    let video_began = *began.lock().unwrap_or_else(|e| e.into_inner());
    let (heard, left_out, sound_problem) = match sound {
        Some(sound) => finish_sound(sound, &video, video_began, problem.is_none()),
        None => (
            Vec::new(),
            Vec::new(),
            Some("the sound stream didn't start".into()),
        ),
    };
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

/// Stop the sound stream and put its sound into `video`.
fn finish_sound(
    sound: Sound,
    video: &Path,
    video_began: Option<Instant>,
    video_ok: bool,
) -> (Vec<String>, Vec<String>, Option<String>) {
    sound
        .running
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let _ = sound.stream.remove_recording_output(&sound.output);
    let _ = sound.stream.stop_capture();
    let Sound {
        stream,
        output,
        file,
        began,
        finished,
        cb_state,
        heard,
        left_out,
        ..
    } = sound;
    drop(output);
    drop(stream);
    let heard: Vec<String> = heard
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect();
    let left_out: Vec<String> = left_out
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect();
    let written = wait_for_terminal_with(&finished, FINISH_WAIT, || RECORDINGS.shutdown_deadline());
    let sound_began = *began.lock().unwrap_or_else(|e| e.into_inner());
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
            match super::mux::merge(video, &file, offset, &joined) {
                Ok(true) => {
                    // AVFoundation writes the file for its owner alone.
                    use std::os::unix::fs::PermissionsExt;
                    let mode = std::fs::metadata(video)
                        .map(|m| m.permissions().mode())
                        .unwrap_or(0o644);
                    let _ =
                        std::fs::set_permissions(&joined, std::fs::Permissions::from_mode(mode));
                    match std::fs::rename(&joined, video) {
                        Ok(()) => None,
                        Err(e) => Some(e.to_string()),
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
        defer_unlink_after_terminal(finished, file, cb_state);
    } else {
        CallbackState::release_sender(&cb_state);
        let _ = std::fs::remove_file(&file);
    }
    if let Some(problem) = &problem {
        log::info!("recording sound: {problem}");
    }
    (heard, left_out, problem)
}

/// Local time as 2026-10-15 02-30-05, for file names.
fn chrono_like_stamp() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const BUSY: &str = "display is already being recorded; stop that recording first";

    #[test]
    fn overlapping_start_is_rejected_while_starting_and_active() {
        let all: Shared<&str> = Shared::new();
        let first = all.reserve(1).unwrap();
        assert_eq!(all.reserve(1).err().as_deref(), Some(BUSY));
        assert!(all.is_recording(1));
        assert!(all.reserve(2).is_ok(), "another display is free");
        first.promote("one").unwrap();
        assert_eq!(all.reserve(1).err().as_deref(), Some(BUSY));
        assert_eq!(all.with_active(1, |r| *r), Some("one"));
    }

    #[test]
    fn failed_start_frees_its_slot() {
        let all: Shared<&str> = Shared::new();
        {
            let _failed = all.reserve(1).unwrap();
            assert!(all.is_recording(1));
        }
        assert!(!all.is_recording(1));
        assert!(!all.any_active());
        let again = all.reserve(1).unwrap();
        again.promote("two").unwrap();
        drop(again);
        let mut active = all.take(1).unwrap();
        assert_eq!(active.take_recording(), "two");
    }

    #[test]
    fn partial_files_go_unless_kept() {
        let dir = std::env::temp_dir().join(format!("as-recording-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (gone_tl, gone_mp4, kept) = (
            dir.join("gone.jsonl"),
            dir.join("gone.mp4"),
            dir.join("kept"),
        );
        std::fs::write(&gone_tl, "x").unwrap();
        std::fs::write(&gone_mp4, "x").unwrap();
        std::fs::write(&kept, "x").unwrap();
        drop(PartialFiles(vec![gone_tl.clone(), gone_mp4.clone()]));
        let mut files = PartialFiles(vec![kept.clone()]);
        files.keep();
        drop(files);
        assert!(!gone_tl.exists());
        assert!(!gone_mp4.exists());
        assert!(kept.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_while_starting_cancels_and_holds_slot_until_cleanup_drops_ticket() {
        let all: Shared<&str> = Shared::new();
        let ticket = all.reserve(1).unwrap();
        assert!(!ticket.is_cancelled());
        // The display ends: `take` cancels the starting slot without taking anything.
        assert!(all.take(1).is_none());
        assert!(ticket.is_cancelled());
        assert!(all.is_recording(1), "slot stays held while start cleans up");
        assert!(all.any_active());
        let torn_down = AtomicUsize::new(0);
        if let Err(recording) = ticket.promote("late") {
            assert_eq!(recording, "late");
            // Still in_flight while teardown runs.
            assert!(!all.wait_idle(Duration::from_millis(10)));
            torn_down.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(torn_down.load(Ordering::SeqCst), 1);
        drop(ticket);
        assert!(!all.is_recording(1), "no orphan stays active after cleanup");
        assert!(!all.any_active());
        assert!(all.wait_idle(Duration::from_millis(10)));
        // A new start may follow once cleanup is done.
        assert!(all.reserve(1).is_ok());
    }

    #[test]
    fn owned_take_never_stops_successor_on_reused_display_id() {
        let all: Shared<&str> = Shared::new();
        let t1 = all.reserve(1).unwrap();
        t1.promote("first").unwrap();
        drop(t1);
        // Display ends: main thread takes ownership of "first" synchronously.
        let mut first_pending = all.take(1).unwrap();
        assert!(all.take(1).is_none(), "second end call is a no-op");
        // Display ID 1 is reused and starts a successor recording while "first" is still finalizing.
        let t2 = all.reserve(1).unwrap();
        t2.promote("second").unwrap();
        drop(t2);
        // "first" finishes in the background without touching "second".
        assert_eq!(first_pending.take_recording(), "first");
        drop(first_pending);
        assert_eq!(all.with_active(1, |r| *r), Some("second"));
    }

    #[test]
    fn quit_waits_for_already_finishing_recording_and_any_active_stays_true() {
        let all: Shared<&str> = Shared::new();
        let ticket = all.reserve(1).unwrap();
        ticket.promote("one").unwrap();
        drop(ticket);
        // Manual stop / end_display takes the recording before Quit begins.
        let finishing = all.take(1).unwrap();
        assert!(!all.is_recording(1));
        assert!(
            all.any_active(),
            "Quit must hold while finish() is in flight"
        );
        // Quit calls begin_shutdown() + wait_idle().
        assert!(all.begin_shutdown().is_empty());
        assert!(!all.wait_idle(Duration::from_millis(20)));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                drop(finishing);
            });
            assert!(all.wait_idle(Duration::from_secs(5)));
        });
        assert!(!all.any_active());
    }

    #[test]
    fn stop_all_drains_cancels_blocks_and_repeats() {
        let all: Shared<&str> = Shared::new();
        let active = all.reserve(1).unwrap();
        active.promote("one").unwrap();
        drop(active);
        let second = all.reserve(2).unwrap();
        second.promote("two").unwrap();
        drop(second);
        let starting = all.reserve(3).unwrap();

        let mut taken: Vec<(DisplayId, &str)> = all
            .begin_shutdown()
            .into_iter()
            .map(|mut f| (f.id, f.take_recording()))
            .collect();
        taken.sort();
        assert_eq!(taken, vec![(1, "one"), (2, "two")]);
        assert!(all.reserve(4).is_err(), "no start after shutdown begins");
        assert!(all.with_active(1, |_| ()).is_none());
        assert!(starting.is_cancelled());
        assert!(
            !all.wait_idle(Duration::from_millis(20)),
            "a start is still in flight"
        );
        assert!(starting.promote("late").is_err(), "the start is cancelled");
        drop(starting);
        assert!(all.wait_idle(Duration::from_millis(20)));
        assert!(!all.any_active());
        // A second call, as `on_app_quit` makes, finds nothing and is quick.
        assert!(all.begin_shutdown().is_empty());
        assert!(all.wait_idle(Duration::from_millis(20)));
    }

    #[test]
    fn wait_idle_wakes_when_the_start_ends() {
        let all: Shared<&str> = Shared::new();
        let ticket = all.reserve(1).unwrap();
        assert!(all.begin_shutdown().is_empty());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                assert!(ticket.promote("late").is_err());
                drop(ticket);
            });
            assert!(all.wait_idle(Duration::from_secs(5)));
        });
    }

    #[test]
    fn timer_only_stops_the_recording_it_was_made_for() {
        let all: Shared<&str> = Shared::new();
        let old = all.reserve(1).unwrap();
        old.promote("old").unwrap();
        let old_token = old.token;
        drop(old);
        let mut taken_old = all.take(1).unwrap();
        assert_eq!(taken_old.take_recording(), "old");
        drop(taken_old);
        let new = all.reserve(1).unwrap();
        new.promote("new").unwrap();
        let new_token = new.token;
        drop(new);
        assert_ne!(old_token, new_token);
        assert!(all.take_token(1, old_token).is_none(), "stale timer");
        assert!(all.is_recording(1));
        let mut taken_new = all.take_token(1, new_token).unwrap();
        assert_eq!(taken_new.take_recording(), "new");
        drop(taken_new);
        assert!(!all.is_recording(1));
    }

    #[test]
    fn shutdown_deadline_is_shared_and_never_blocked_by_active_io_or_deferred_cleanup() {
        let all: Shared<&str> = Shared::new();
        let t = all.reserve(1).unwrap();
        t.promote("one").unwrap();
        drop(t);

        // 1. A stalled `with_active` callback (e.g. native duration read or
        // buffered timeline write) must NOT hold the registry lock or block
        // `begin_shutdown_with` / `wait_idle_until`.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let all_ref = &all;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                all_ref.with_active(1, |_| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                });
            });
            entered_rx.recv().unwrap();
            let (taken, deadline) = all.begin_shutdown_with(Duration::from_millis(40));
            assert_eq!(taken.len(), 1);
            // First shutdown wait times out cleanly while the recording is held.
            assert!(!all.wait_idle_until(deadline));
            // Second shutdown call (e.g. `on_app_quit` after terminate timed out)
            // shares the exact same expired deadline and returns immediately.
            let second_start = Instant::now();
            let (taken2, deadline2) = all.begin_shutdown_with(Duration::from_secs(180));
            assert!(taken2.is_empty());
            assert_eq!(deadline2, deadline);
            assert!(!all.wait_idle_until(deadline2));
            assert!(second_start.elapsed() < Duration::from_millis(50));

            let _ = release_tx.send(());
            drop(taken);
        });
        assert!(all.wait_idle(Duration::from_millis(50)));

        // 2. A deferred cleanup watcher's `InFlightGuard` keeps `any_active()`
        // true and holds `wait_idle` until it finishes.
        let guard = all.track_in_flight();
        assert!(all.any_active());
        assert!(!all.wait_idle(Duration::from_millis(15)));
        drop(guard);
        assert!(!all.any_active());
        assert!(all.wait_idle(Duration::from_millis(15)));
    }

    #[test]
    fn callback_state_releases_sender_on_timeout_and_unlinks_only_on_terminal() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!(
            "agent-screen-rec-test-{}-{}.mov",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&file, b"partial").unwrap();

        let (state, rx) = CallbackState::new();
        assert!(!CallbackState::arm_delete(&state, file.clone()));
        assert!(file.exists(), "must not unlink before terminal callback");

        // Timeout releases our channel sender so `rx` immediately disconnects,
        // yet leaves `delete_on_terminal` armed and the file untouched.
        CallbackState::release_sender(&state);
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(file.exists(), "must still not unlink on timeout");

        // A late terminal callback unlinks the partial file cleanly.
        CallbackState::complete(&state, Ok(()));
        assert!(!file.exists(), "late terminal callback must unlink file");
    }

    #[test]
    fn wait_for_terminal_extends_past_interactive_wait_during_shutdown() {
        let (state, rx) = CallbackState::new();
        let state_bg = state.clone();
        let shutdown = Instant::now() + Duration::from_secs(2);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            CallbackState::complete(&state_bg, Ok(()));
        });
        let outcome = wait_for_terminal_with(&rx, Duration::from_millis(15), || Some(shutdown));
        assert!(matches!(outcome, Ok(Ok(()))));
    }
}
