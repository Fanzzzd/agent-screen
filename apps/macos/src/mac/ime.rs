//! Keys through the user's input method, the one exception to typing in the
//! background (ADR 0008). An input method composes only for the frontmost
//! app, so for one call the agent's app becomes frontmost, the keys go in
//! as the keyboard's would, and the user's app comes back to the front.
//!
//! While it lasts the user's keyboard belongs to the agent: keys the user
//! types reach the agent's app. So it runs only after the user has left
//! the keyboard and pointer alone for a moment, stops the moment they touch
//! either, and gives up at `BORROW_DEADLINE`. Its rules are
//! `agent_screen_model::ime`.

use super::real_input::ObserverToken;
use super::{app, ax};
use crate::keychord::KeyChord;
use crate::model::WindowTarget;
use agent_screen_model::ime::{
    BorrowCheck, BorrowStop, KEY_HELD, TouchSigns, fits_one_borrow, handback_confirmed,
    key_up_wait, resolve_user_idle, target_focused, user_touched,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString};
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation};
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The user must have left the keyboard and pointer alone this long.
pub const QUIET: Duration = Duration::from_secs(2);
/// After the user's app comes back to the front, wait this long before
/// replaying keys an armed hold kept, so the caret is back.
const REPLAY_SETTLE: Duration = Duration::from_millis(200);
/// Recent Agent Screen posts kept as fallback when the input observer isn't
/// watching yet (e.g. before Accessibility is granted). Large enough that a
/// burst of notes cannot evict an active HID reset.
const RECENT_POSTS: usize = 64;
/// Hardware HID gesture and tablet event types outside `real_input::watch`'s
/// tap mask (Rotate=18, BeginGesture=19, EndGesture=20, TabletPoint=23,
/// TabletProximity=24, Gesture=29, Magnify=30, Swipe=31). Agent Screen never
/// posts any of these, so their CoreGraphics per-type counters and idle
/// timers are completely immune to Agent Screen's own events.
const UNTAPPED_HID_TYPES: [u32; 8] = [18, 19, 20, 23, 24, 29, 30, 31];
const OBSERVER_UNAVAILABLE: &str = "the input observer isn't running, so Agent Screen can't tell when the user touches the keyboard or pointer; keys can't go through the input method now";
const HOLD_UNAVAILABLE: &str = "the armed hold couldn't start, so Agent Screen can't protect the user's keys; keys can't go through the input method in this Autonomy Mode now";

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: CGEventSourceStateID, kind: u32) -> f64;
    fn CGEventSourceCounterForEventType(state: CGEventSourceStateID, kind: u32) -> u32;
    fn TISCopyCurrentKeyboardInputSource() -> *mut std::ffi::c_void;
    fn TISCreateInputSourceList(
        properties: *const std::ffi::c_void,
        include_all: bool,
    ) -> *mut CFArray;
    fn TISSelectInputSource(source: *mut std::ffi::c_void) -> i32;
    fn TISGetInputSourceProperty(
        source: *mut std::ffi::c_void,
        key: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    static kTISPropertyInputSourceID: *const std::ffi::c_void;
    static kTISPropertyBundleID: *const std::ffi::c_void;
    static kTISPropertyInputSourceType: *const std::ffi::c_void;
    static kTISTypeKeyboardLayout: *const std::ffi::c_void;
    fn CFArrayGetCount(array: &CFArray) -> isize;
    fn CFArrayGetValueAtIndex(array: &CFArray, index: isize) -> *const std::ffi::c_void;
    fn CFRelease(object: *const std::ffi::c_void);
    fn CFRetain(object: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn IsSecureEventInputEnabled() -> bool;
}

/// The agent's app this module brought to the front, 0 for none. The guard
/// that gives the front back to the user's app leaves it alone (issue #67).
static HOLDING: AtomicI32 = AtomicI32::new(0);

/// Whether a call here holds the front for `pid` now.
pub fn holding(pid: i32) -> bool {
    HOLDING.load(Ordering::Relaxed) == pid
}

/// Chronological ring of Agent Screen's most recent posts: when each was
/// noted and how long the user had been idle just before.
struct PostedHistory {
    entries: [Option<(Instant, f64)>; RECENT_POSTS],
    len: usize,
}

impl PostedHistory {
    const fn new() -> Self {
        Self {
            entries: [None; RECENT_POSTS],
            len: 0,
        }
    }

    fn push(&mut self, at: Instant, before: f64) {
        if self.len == RECENT_POSTS {
            self.entries.copy_within(1.., 0);
            self.entries[RECENT_POSTS - 1] = Some((at, before));
        } else {
            self.entries[self.len] = Some((at, before));
            self.len += 1;
        }
    }

    fn snapshot(&self, now: Instant) -> ([(f64, f64); RECENT_POSTS], usize) {
        let mut out = [(0.0, 0.0); RECENT_POSTS];
        let mut n = 0;
        for entry in &self.entries[..self.len] {
            if let Some((at, before)) = *entry {
                out[n] = (now.saturating_duration_since(at).as_secs_f64(), before);
                n += 1;
            }
        }
        (out, n)
    }
}

static POSTED: std::sync::Mutex<PostedHistory> = std::sync::Mutex::new(PostedHistory::new());

fn raw_hid_idle() -> f64 {
    unsafe { CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::HIDSystemState, !0) }
}

/// Wrapping sum of CoreGraphics hardware event counters for untapped gesture
/// and tablet types. Agent Screen never posts these types, so any change is
/// genuine user input even 1 ms after an Agent Screen post.
fn untapped_hid_counter() -> u64 {
    UNTAPPED_HID_TYPES.iter().fold(0u64, |acc, &kind| {
        let count =
            unsafe { CGEventSourceCounterForEventType(CGEventSourceStateID::HIDSystemState, kind) };
        acc.wrapping_add(u64::from(count))
    })
}

/// Exact seconds since the user's last untapped trackpad gesture or tablet
/// event, completely unaffected by Agent Screen posts.
fn untapped_hid_idle() -> f64 {
    UNTAPPED_HID_TYPES
        .iter()
        .map(|&kind| unsafe {
            CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::HIDSystemState, kind)
        })
        .fold(f64::INFINITY, f64::min)
}

/// Compute the user's pre-post idle duration BEFORE a Keyboard Borrow key's
/// final lock-free Stop / user-touch check so acquiring `POSTED` and reading
/// CoreGraphics idle counters never run AFTER Stop was already checked.
fn prepare_post_idle() -> f64 {
    let history = POSTED.lock().unwrap_or_else(|e| e.into_inner());
    let raw = raw_hid_idle();
    let now = Instant::now();
    let untapped = untapped_hid_idle();
    match super::real_input::cached_observer_tapped_idle(raw) {
        Some(tapped) => tapped.min(untapped),
        None => {
            let (posts, n) = history.snapshot(now);
            resolve_user_idle(raw, None, &posts[..n]).min(untapped)
        }
    }
}

/// Record a pre-computed pre-post idle value in `POSTED` after posting.
fn commit_posted(idle: f64) {
    let mut history = POSTED.lock().unwrap_or_else(|e| e.into_inner());
    history.push(Instant::now(), idle);
}

/// Note an event Agent Screen is about to post. Posted events reset the HID
/// idle timer as the user's do (ADR 0007), so `user_idle` tells them apart
/// when the input observer isn't watching yet.
pub fn note_posted() {
    let idle = prepare_post_idle();
    commit_posted(idle);
}

/// Seconds since the user last touched the keyboard, pointer, trackpad or
/// tablet. While the input observer watches, combines the observer's exact
/// tapped-input idle with CoreGraphics's contamination-free untapped gesture
/// and tablet idle, with zero post-dispatch heuristic. Only falls back to
/// `POSTED` when the observer isn't watching yet.
pub fn user_idle() -> f64 {
    let raw = raw_hid_idle();
    let untapped = untapped_hid_idle();
    if let Some(tapped) = super::real_input::observer_tapped_idle(raw) {
        return tapped.min(untapped);
    }
    let history = POSTED.lock().unwrap_or_else(|e| e.into_inner());
    let raw = raw_hid_idle();
    let now = Instant::now();
    let (posts, n) = history.snapshot(now);
    resolve_user_idle(raw, None, &posts[..n]).min(untapped)
}

/// How a borrow ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    All,
    /// The user pressed Stop on the Input Bar, menu, or Stop chord.
    Halted(usize),
    /// The screen locked, the Mac slept, or the session was switched out.
    Revoked(usize),
    /// The user changed the Autonomy Mode after this many keys.
    ModeChanged(usize),
    /// The user touched the keyboard, pointer, trackpad or tablet.
    Stopped(usize),
    /// The input observer stopped watching or restarted after this many keys.
    ObserverLost(usize),
    /// The armed hold stopped protecting the user's input after this many keys.
    HoldLost(usize),
    /// `BORROW_DEADLINE` passed after this many keys.
    TimeLimit(usize),
    /// Another app or window took keyboard focus after this many keys.
    FocusLost(usize),
    /// Secure input came on after this many keys.
    SecureInput(usize),
    /// The display entered Takeover or ended after this many keys.
    Cancelled(usize),
}

/// The result of one Keyboard Borrow: whether all keys went (or why it
/// stopped) and whether the user's previous app and window were confirmed
/// back in front afterward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorrowOutcome {
    pub typed: Typed,
    pub restored: bool,
}

impl Typed {
    /// How many of `total` keys went.
    fn sent(self, total: usize) -> usize {
        match self {
            Self::All => total,
            Self::Halted(sent)
            | Self::Revoked(sent)
            | Self::ModeChanged(sent)
            | Self::Stopped(sent)
            | Self::ObserverLost(sent)
            | Self::HoldLost(sent)
            | Self::TimeLimit(sent)
            | Self::FocusLost(sent)
            | Self::SecureInput(sent)
            | Self::Cancelled(sent) => sent,
        }
    }

    fn stopped(why: BorrowStop, sent: usize) -> Self {
        match why {
            BorrowStop::Halted => Self::Halted(sent),
            BorrowStop::Revoked => Self::Revoked(sent),
            BorrowStop::ModeChanged => Self::ModeChanged(sent),
            BorrowStop::UserTouched => Self::Stopped(sent),
            BorrowStop::ObserverLost => Self::ObserverLost(sent),
            BorrowStop::HoldLost => Self::HoldLost(sent),
            BorrowStop::TimeLimit => Self::TimeLimit(sent),
            BorrowStop::FocusLost => Self::FocusLost(sent),
            BorrowStop::SecureInput => Self::SecureInput(sent),
        }
    }
}

const STOP_NONE: u8 = 0;
/// The user pressed Stop on the Input Bar, menu, or Stop chord.
const STOP_USER: u8 = 1;
/// The screen locked, the Mac is going to sleep, or the session was
/// switched out.
const STOP_REVOKED: u8 = 2;

/// Stop signal during a Keyboard Borrow: `type_keys` reads it during setup
/// and before each key.
static STOP: AtomicU8 = AtomicU8::new(STOP_NONE);

/// The user pressed Stop: no key goes after the one going now. Serializes
/// under `armed_hold::STATE` so Stop can never land between a key-down
/// authorization read and `CGEvent::post`.
pub fn stop_typing() {
    super::armed_hold::with_state_lock(|| {
        STOP.store(STOP_USER, Ordering::SeqCst);
    });
}

/// The screen locked, the Mac is going to sleep, or the session was
/// switched out: stop the borrow without blaming it on a user Stop press.
/// Never overwrites a user Stop press. `clear_stop` resets it for the next
/// borrow.
pub fn stop_typing_revoked() {
    super::armed_hold::with_state_lock(|| {
        let _ = STOP.compare_exchange(STOP_NONE, STOP_REVOKED, Ordering::SeqCst, Ordering::SeqCst);
    });
}

/// A borrow begins, before the bar shows its Stop: a Stop from an earlier
/// one doesn't stop it.
pub fn clear_stop() {
    super::armed_hold::with_state_lock(|| {
        STOP.store(STOP_NONE, Ordering::SeqCst);
    });
}

fn stop_signal() -> Option<BorrowStop> {
    match STOP.load(Ordering::SeqCst) {
        STOP_USER => Some(BorrowStop::Halted),
        STOP_REVOKED => Some(BorrowStop::Revoked),
        _ => None,
    }
}

/// Keyboard Borrows whose worker hasn't returned the keyboard yet, on any
/// display. Counted app-wide: a display can end while its worker types.
static BORROWS: AtomicUsize = AtomicUsize::new(0);

/// One Keyboard Borrow, counted until dropped.
pub struct Borrow(());

impl Borrow {
    /// A borrow starts. Whether no other one was running.
    pub fn start() -> (Self, bool) {
        let before = BORROWS.fetch_add(1, Ordering::SeqCst);
        (Self(()), before == 0)
    }
}

impl Drop for Borrow {
    fn drop(&mut self) {
        BORROWS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A Keyboard Borrow's worker still has the user's keyboard.
pub fn borrowing() -> bool {
    BORROWS.load(Ordering::SeqCst) > 0
}

/// An input source, retained.
struct Source(*mut std::ffi::c_void);
unsafe impl Send for Source {}
// Only touched on the main thread, through `on_main`.
unsafe impl Sync for Source {}

/// Run `work` on the main thread and wait for it. HIToolbox aborts when an
/// input source call races the main thread's own, as GPUI's on a source
/// change. Never from a task the main thread waits on.
fn on_main<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    if unsafe { libc::pthread_main_np() } == 1 {
        return work();
    }
    let mut out = None;
    let slot = &mut out;
    dispatch2::DispatchQueue::main().exec_sync(move || *slot = Some(work()));
    out.expect("the main queue ran it")
}

/// Whether secure input is on, as a focused password field turns it on.
pub fn secure_input() -> bool {
    unsafe { IsSecureEventInputEnabled() }
}

/// Whether the user's current input source is a keyboard layout or an
/// input method, for keys typed in the Viewer. Main thread only, as the
/// Viewer's event monitor runs there.
pub fn current_kind() -> agent_screen_model::viewer_keys::Source {
    use agent_screen_model::viewer_keys::Source as Kind;
    let source = unsafe { TISCopyCurrentKeyboardInputSource() };
    if source.is_null() {
        return Kind::Layout;
    }
    let source = Source(source);
    let kind = unsafe { TISGetInputSourceProperty(source.0, kTISPropertyInputSourceType) };
    if kind.is_null() {
        return Kind::Layout;
    }
    let kind = unsafe { &*(kind as *const CFString) };
    let layout = unsafe { &*(kTISTypeKeyboardLayout as *const CFString) };
    if kind == layout {
        Kind::Layout
    } else {
        Kind::InputMethod
    }
}

/// The bundle id of the current input source when it is an input method,
/// whose process draws its candidate window. Any thread.
pub fn input_method_bundle() -> Option<String> {
    on_main(|| {
        if current_kind() != agent_screen_model::viewer_keys::Source::InputMethod {
            return None;
        }
        let source = unsafe { TISCopyCurrentKeyboardInputSource() };
        if source.is_null() {
            return None;
        }
        let source = Source(source);
        let id = unsafe { TISGetInputSourceProperty(source.0, kTISPropertyBundleID) };
        (!id.is_null()).then(|| unsafe { &*(id as *const CFString) }.to_string())
    })
}

fn current_source_id() -> Option<String> {
    on_main(|| {
        let now = unsafe { TISCopyCurrentKeyboardInputSource() };
        if now.is_null() {
            return None;
        }
        let now = Source(now);
        try_source_id(now.0)
    })
}

enum SourceSwitch {
    Cancelled,
    Unchanged,
    Switched { before: Source, wanted_id: String },
    Failed(String),
}

fn switch_source_with<S>(
    wanted_id: Option<String>,
    read_current: impl FnOnce() -> Option<(S, String)>,
    allowed: impl FnOnce() -> bool,
    select_wanted: impl FnOnce() -> i32,
) -> Result<Option<(S, String)>, Result<(), String>> {
    // Snapshot current source FIRST, then check `allowed()` immediately before
    // mutating TIS state, and propagate missing/empty TIS source IDs or
    // non-zero TIS selection status as explicit failures (never `Unchanged`).
    let Some(wanted_id) = wanted_id.filter(|id| !id.is_empty()) else {
        return Err(Err("couldn't read the target macOS input source id".into()));
    };
    let Some((before, current_id)) = read_current().filter(|(_, id)| !id.is_empty()) else {
        return Err(Err("couldn't read the current macOS input source".into()));
    };
    if !allowed() {
        return Err(Ok(()));
    }
    if current_id == wanted_id {
        return Ok(None);
    }
    let status = select_wanted();
    if status != 0 {
        return Err(Err(format!(
            "macOS failed to switch to input source {wanted_id} (status {status})"
        )));
    }
    Ok(Some((before, wanted_id)))
}

fn restore_source_with(
    wanted_id: &str,
    read_current_id: impl FnOnce() -> Option<String>,
    select_before: impl FnOnce() -> i32,
) -> Result<(), String> {
    let Some(current_id) = read_current_id().filter(|id| !id.is_empty()) else {
        return Err("couldn't read the active macOS input source during restore".into());
    };
    if current_id == wanted_id {
        let status = select_before();
        if status != 0 {
            return Err(format!(
                "macOS failed to restore the prior input source after {wanted_id} (status {status})"
            ));
        }
    }
    Ok(())
}

/// Snapshot the current input source, re-check `allowed()` immediately before
/// `TISSelectInputSource`, and switch to `wanted` in ONE main-queue turn so
/// the user selecting `wanted` between snapshot and switch is a no-op
/// (`Unchanged`) while any TIS read/select failure returns `Failed` instead of
/// silently typing under the wrong source.
fn switch_source_if(wanted: &Source, allowed: &(impl Fn() -> bool + Sync)) -> SourceSwitch {
    on_main(|| {
        let wanted_id = try_source_id(wanted.0);
        match switch_source_with(
            wanted_id,
            || {
                let now = unsafe { TISCopyCurrentKeyboardInputSource() };
                if now.is_null() {
                    return None;
                }
                let before = Source(now);
                let id = try_source_id(before.0)?;
                Some((before, id))
            },
            allowed,
            || unsafe { TISSelectInputSource(wanted.0) },
        ) {
            Ok(Some((before, wanted_id))) => SourceSwitch::Switched { before, wanted_id },
            Ok(None) => SourceSwitch::Unchanged,
            Err(Ok(())) => SourceSwitch::Cancelled,
            Err(Err(reason)) => SourceSwitch::Failed(reason),
        }
    })
}

/// Restore `before` on the main queue ONLY if our temporary `wanted_id` is
/// still the active input source, logging any TIS read/selection failure so
/// non-zero `TISSelectInputSource` results or unreadable source IDs are never
/// silently ignored.
fn restore_source_if_still(before: &Source, wanted_id: &str) -> bool {
    let result = on_main(|| {
        restore_source_with(
            wanted_id,
            || {
                let now = unsafe { TISCopyCurrentKeyboardInputSource() };
                if now.is_null() {
                    return None;
                }
                let now = Source(now);
                try_source_id(now.0)
            },
            || unsafe { TISSelectInputSource(before.0) },
        )
    });
    if let Err(why) = &result {
        log::warn!("ime: {why}");
    }
    result.is_ok()
}

impl Drop for Source {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn try_source_id(source: *mut std::ffi::c_void) -> Option<String> {
    if source.is_null() {
        return None;
    }
    let id = unsafe { TISGetInputSourceProperty(source, kTISPropertyInputSourceID) };
    if id.is_null() {
        return None;
    }
    let s = unsafe { &*(id as *const CFString) }.to_string();
    (!s.is_empty()).then_some(s)
}

/// The input source with this id, if it is enabled.
fn find_source(id: &str) -> Option<Source> {
    let list = unsafe { TISCreateInputSourceList(std::ptr::null(), false) };
    if list.is_null() {
        return None;
    }
    let array = unsafe { &*list };
    let found = (0..unsafe { CFArrayGetCount(array) })
        .map(|i| unsafe { CFArrayGetValueAtIndex(array, i) } as *mut std::ffi::c_void)
        .find(|&s| try_source_id(s).as_deref() == Some(id))
        .map(|s| Source(unsafe { CFRetain(s) } as *mut _));
    unsafe { CFRelease(list as *const _) };
    found
}

/// Whether `count` keys may borrow the user's keyboard now: why not, else
/// Ok. Checked before the Red Glow shows, and again by `type_keys`.
/// `mode` is the one the borrow runs under: Ask for a Protected App.
pub fn may_borrow(count: usize, mode: agent_screen_model::autonomy::Mode) -> Result<(), String> {
    if let Some(why) = super::activity::session_pause() {
        return Err(format!(
            "{why}, so keys can't go through the input method now"
        ));
    }
    may_borrow_with(
        count,
        mode,
        crate::autonomy::unrestricted(),
        secure_input(),
        super::real_input::armed(),
        super::real_input::watching(),
        user_idle(),
    )
}

fn may_borrow_with(
    count: usize,
    mode: agent_screen_model::autonomy::Mode,
    unrestricted: bool,
    secure: bool,
    real_input_armed: bool,
    observer_watching: bool,
    idle: f64,
) -> Result<(), String> {
    if !fits_one_borrow(count) {
        return Err(format!(
            "at most {} keys go through the input method in one call; split the text",
            agent_screen_model::ime::MAX_BORROW_KEYS
        ));
    }
    // A password field has the keyboard, and keys would land in it.
    if !unrestricted && secure {
        return Err(
            "a password field on the user's screen has the keyboard (secure input is on), so keys can't go through the input method now".into(),
        );
    }
    if real_input_armed {
        return Err("an approved Input Queue drag may be using the user's pointer; try again when the approval ends".into());
    }
    // Without the input observer a user keystroke arriving inside a post's
    // HID reset slack could be lost for the rest of the borrow.
    if !observer_watching {
        return Err(OBSERVER_UNAVAILABLE.into());
    }
    // YOLO overrides ADR 0008's 2 s of quiet: the user's keys are held
    // meanwhile (ADR 0025).
    let yolo = mode == agent_screen_model::autonomy::Mode::Yolo;
    if idle < QUIET.as_secs_f64() && !yolo {
        return Err(format!(
            "the user is using the keyboard or pointer (last input {idle:.1} s ago), and typing through the input method takes their keyboard; try again in a few seconds"
        ));
    }
    Ok(())
}

/// Start the armed hold required by Auto and YOLO (ADR 0025). Refuses to
/// proceed without a working hold when `mode.acts()`, so YOLO can never take
/// focus without holding the user's keys. Returns the active hold id.
fn start_hold_for_borrow(
    mode: agent_screen_model::autonomy::Mode,
    start_hold: impl FnOnce(agent_screen_model::autonomy::Mode) -> Option<u64>,
) -> Result<Option<u64>, String> {
    if !mode.acts() {
        return Ok(None);
    }
    start_hold(mode)
        .map(Some)
        .ok_or_else(|| HOLD_UNAVAILABLE.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BorrowBaseline {
    seq: u64,
    untapped: u64,
    token: ObserverToken,
}

/// Capture the input baseline BEFORE calling the quiet/admission check so
/// any touch or observer outage during or after the quiet check is caught
/// against the pre-check baseline rather than absorbed into a newer one.
fn capture_baseline_and_admit(
    read_seq: impl FnOnce() -> u64,
    read_untapped: impl FnOnce() -> u64,
    read_token: impl FnOnce() -> Option<ObserverToken>,
    admit: impl FnOnce() -> Result<(), String>,
) -> Result<BorrowBaseline, String> {
    let seq = read_seq();
    let untapped = read_untapped();
    let token = read_token();
    admit()?;
    let Some(token) = token else {
        return Err(OBSERVER_UNAVAILABLE.into());
    };
    Ok(BorrowBaseline {
        seq,
        untapped,
        token,
    })
}

/// The user's front app and focused/main window saved before a borrow takes
/// keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SavedFront {
    pid: Option<i32>,
    window: Option<u32>,
    main: Option<u32>,
}

fn save_front() -> SavedFront {
    let pid = app::frontmost_pid();
    let theirs = pid.filter(|&p| p != std::process::id() as i32);
    let window = theirs.and_then(ax::focused_window_id);
    let main = theirs.and_then(|p| {
        let app = ax::application(p);
        unsafe { app.set_messaging_timeout(0.1) };
        ax::window_id(&*ax::element_attribute(&app, "AXMainWindow")?)
    });
    SavedFront { pid, window, main }
}

fn restore_allowed(hold_id: Option<u64>, deadline: Instant) -> bool {
    Instant::now() < deadline
        && hold_id.is_none_or(|id| super::armed_hold::within_hold_budget(id, deadline))
}

fn restore_saved_windows(
    front: i32,
    saved: SavedFront,
    target: WindowTarget,
    deadline: Instant,
    hold_id: Option<u64>,
    cancelled: &dyn Fn() -> bool,
) {
    let make = |window_id| WindowTarget {
        pid: front,
        window_id,
    };
    let ok = || !cancelled() && restore_allowed(hold_id, deadline);
    if !ok() {
        return;
    }
    if let Some(main) = saved
        .main
        .filter(|&w| front != target.pid || w != target.window_id)
        && !ax::make_main_if(make(main), ok)
    {
        log::info!("ime: window {main} of pid {front} could not be made main again");
    }
    if !ok() {
        return;
    }
    if let Some(focused) = saved
        .window
        .filter(|&w| Some(w) != saved.main && (front != target.pid || w != target.window_id))
    {
        let focused_again = ax::window_element(make(focused)).is_some_and(|w| {
            ax::set_attribute_if(&w, "AXFocused", CFBoolean::new(true), ok).unwrap_or(false)
                || ax::set_attribute_if(&w, "AXMain", CFBoolean::new(true), ok).unwrap_or(false)
        });
        if !focused_again {
            log::info!("ime: window {focused} of pid {front} could not be focused again");
        }
    }
}

/// Verify target window focus without allowing a slow per-app window IPC
/// to mask a global focus switch to another app or non-activating panel.
///
/// Fast-fails if the global focused app is not `target_pid`; otherwise
/// queries `target_pid`'s focused window and re-reads the global focused
/// app AFTER the per-app query completes.
fn target_focused_with(
    mut read_focused_app: impl FnMut() -> Option<i32>,
    read_focused_window: impl FnOnce() -> Option<u32>,
    target_pid: i32,
    target_window_id: u32,
) -> bool {
    if read_focused_app() != Some(target_pid) {
        return false;
    }
    let window = read_focused_window();
    let app_after = read_focused_app();
    target_focused(app_after, window, target_pid, target_window_id)
}

/// Sample focus state for hand-back confirmation so a slow per-app window
/// query cannot mask another app or non-activating panel taking global
/// keyboard focus during the query: checks global focus before the window
/// read, reads the window, then reads frontmost and global focus AFTER the
/// window read completes.
fn read_handback_focus_with(
    saved_pid: Option<i32>,
    our_pid: i32,
    read_window: impl FnOnce(i32) -> Option<u32>,
    mut read_front: impl FnMut() -> Option<i32>,
    mut read_focused_app: impl FnMut() -> Option<i32>,
) -> (Option<i32>, Option<i32>, Option<u32>) {
    let focused_before = read_focused_app();
    if saved_pid.is_none() || focused_before != saved_pid {
        return (read_front(), focused_before, None);
    }
    let focused_window_now = saved_pid.filter(|&p| p != our_pid).and_then(read_window);
    let front_now = read_front();
    let focused_app_now = read_focused_app();
    (front_now, focused_app_now, focused_window_now)
}

/// Runs a synchronous OS/AX operation on a lazy helper thread bounded strictly
/// by an absolute `Instant` deadline (`deadline.checked_duration_since`), so
/// thread/channel setup plus a hung 1 s system-wide AX query can never stall
/// hand-back or drain past `MAX_HOLD_MS`. Once a call times out, the worker
/// closes its channel and never starts another blocked call.
struct BoundedOp<T, F> {
    op: Option<F>,
    worker: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<T>,
    )>,
    timed_out: bool,
}

impl<T: Send + 'static, F: FnMut() -> T + Send + 'static> BoundedOp<T, F> {
    fn new(op: F) -> Self {
        Self {
            op: Some(op),
            worker: None,
            timed_out: false,
        }
    }

    fn run_until(&mut self, deadline: Instant) -> Option<T> {
        if self.timed_out || Instant::now() >= deadline {
            return None;
        }
        if self.worker.is_none() {
            let mut op = self.op.take()?;
            let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let (resp_tx, resp_rx) = std::sync::mpsc::sync_channel::<T>(1);
            if thread::Builder::new()
                .name("ime-handback-check".into())
                .spawn(move || {
                    while req_rx.recv().is_ok() {
                        let out = op();
                        if resp_tx.send(out).is_err() {
                            break;
                        }
                    }
                })
                .is_err()
            {
                return None;
            }
            self.worker = Some((req_tx, resp_rx));
        }
        let (req_tx, resp_rx) = self.worker.as_ref()?;
        if req_tx.send(()).is_err() {
            self.timed_out = true;
            self.worker = None;
            return None;
        }
        // Compute remaining wait AFTER worker setup and dispatch so setup time
        // cannot push `recv_timeout` past the absolute `deadline`.
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            self.timed_out = true;
            self.worker = None;
            return None;
        };
        match resp_rx.recv_timeout(remaining) {
            Ok(out) => Some(out),
            Err(_) => {
                self.timed_out = true;
                self.worker = None;
                None
            }
        }
    }
}

struct BoundedCheck<F>(BoundedOp<bool, F>);

impl<F: FnMut() -> bool + Send + 'static> BoundedCheck<F> {
    fn new(check: F) -> Self {
        Self(BoundedOp::new(check))
    }

    fn run_until(&mut self, deadline: Instant) -> bool {
        self.0.run_until(deadline).unwrap_or(false)
    }
}

fn finish_borrow_hold(id: u64, confirmed: bool, saved: SavedFront, target: WindowTarget) -> bool {
    let mut checker = BoundedCheck::new(move || handback_confirmed_now(saved, target));
    super::armed_hold::finish_id_checked(id, None, confirmed, |deadline| {
        checker.run_until(deadline)
    })
}

fn handback_confirmed_now(saved: SavedFront, target: WindowTarget) -> bool {
    let our_pid = std::process::id() as i32;
    let (front_now, focused_app_now, focused_window_now) = read_handback_focus_with(
        saved.pid,
        our_pid,
        ax::focused_window_id,
        app::frontmost_pid,
        ax::focused_app_pid,
    );
    let confirmed = handback_confirmed(
        saved.pid,
        saved.window,
        target.pid,
        target.window_id,
        front_now,
        focused_app_now,
        focused_window_now,
    );
    if !confirmed {
        log::warn!(
            "ime: hand-back couldn't confirm saved front {saved:?} (front_now={front_now:?}, focused_app_now={focused_app_now:?}, focused_window_now={focused_window_now:?}, target={target:?})"
        );
    }
    confirmed
}

/// Core hand-back and armed-hold release choreography, separated from OS
/// calls so same-PID window restoration, global focus-owner verification,
/// and failed-confirmation key dropping are unit-tested directly.
#[allow(clippy::too_many_arguments)]
fn complete_handback_with(
    saved: SavedFront,
    target: WindowTarget,
    held: bool,
    mut restore_windows: impl FnMut(i32, SavedFront, WindowTarget),
    mut bring_front: impl FnMut(i32),
    mut wait_for_focus_back: impl FnMut(i32, Option<u32>),
    mut clear_holding: impl FnMut(),
    mut restore_source: impl FnMut(),
    mut read_front_and_focused: impl FnMut(Option<i32>) -> (Option<i32>, Option<i32>, Option<u32>),
    mut finish_hold: impl FnMut(bool) -> bool,
) -> bool {
    if let Some(front) = saved.pid {
        restore_windows(front, saved, target);
        bring_front(front);
        let want_window = saved
            .window
            .filter(|&w| front != target.pid || w != target.window_id);
        wait_for_focus_back(front, want_window);
    }
    clear_holding();
    restore_source();
    let (front_now, focused_app_now, focused_window_now) = read_front_and_focused(saved.pid);
    let confirmed = handback_confirmed(
        saved.pid,
        saved.window,
        target.pid,
        target.window_id,
        front_now,
        focused_app_now,
        focused_window_now,
    );
    if held {
        finish_hold(confirmed)
    } else {
        confirmed
    }
}

/// Why setup stopped before sending keys: either Takeover cancelled the
/// display or a `BorrowStop` condition triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetupStop {
    Cancelled,
    Reason(BorrowStop),
}

impl SetupStop {
    fn into_typed(self) -> Typed {
        match self {
            Self::Cancelled => Typed::Cancelled(0),
            Self::Reason(why) => Typed::stopped(why, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusWait {
    Focused,
    Cancelled,
    Stopped(BorrowStop),
    TimedOut,
}

fn wait_for_focus_with(
    mut focused: impl FnMut() -> bool,
    mut retry_window: impl FnMut(),
    mut stop_check: impl FnMut() -> Option<SetupStop>,
    mut sleep: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
) -> FocusWait {
    while !focused() {
        match stop_check() {
            Some(SetupStop::Cancelled) => return FocusWait::Cancelled,
            Some(SetupStop::Reason(why)) => return FocusWait::Stopped(why),
            None => {}
        }
        if elapsed() > Duration::from_secs(1) {
            return FocusWait::TimedOut;
        }
        retry_window();
        sleep(Duration::from_millis(20));
    }
    match stop_check() {
        Some(SetupStop::Cancelled) => FocusWait::Cancelled,
        Some(SetupStop::Reason(why)) => FocusWait::Stopped(why),
        None => FocusWait::Focused,
    }
}

/// Acquire keyboard focus on the target window in two phases so windows
/// that require a wake click to become key (file panels, newly-launched
/// background windows, or windows returning from a prior hand-back) receive
/// `wake()` once their app owns global focus, and exact target window focus
/// is still verified before any key is posted.
#[allow(clippy::too_many_arguments)]
fn acquire_target_focus_with(
    mut app_focused: impl FnMut() -> bool,
    wake: impl FnOnce(),
    mut window_focused: impl FnMut() -> bool,
    mut retry_window: impl FnMut(),
    mut stop_check: impl FnMut() -> Option<SetupStop>,
    mut sleep: impl FnMut(Duration),
    mut now: impl FnMut() -> Duration,
) -> FocusWait {
    let phase1 = now();
    match wait_for_focus_with(
        &mut app_focused,
        || {},
        &mut stop_check,
        &mut sleep,
        || now().saturating_sub(phase1),
    ) {
        FocusWait::Focused => {}
        other => return other,
    }
    wake();
    match stop_check() {
        Some(SetupStop::Cancelled) => return FocusWait::Cancelled,
        Some(SetupStop::Reason(why)) => return FocusWait::Stopped(why),
        None => {}
    }
    let phase2 = now();
    wait_for_focus_with(
        &mut window_focused,
        &mut retry_window,
        &mut stop_check,
        &mut sleep,
        || now().saturating_sub(phase2),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceWait {
    Ready,
    Cancelled,
    Stopped(BorrowStop),
    TimedOut,
}

fn wait_for_source_with(
    mut ready: impl FnMut() -> bool,
    mut stop_check: impl FnMut() -> Option<SetupStop>,
    mut sleep: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
) -> SourceWait {
    while !ready() {
        match stop_check() {
            Some(SetupStop::Cancelled) => return SourceWait::Cancelled,
            Some(SetupStop::Reason(why)) => return SourceWait::Stopped(why),
            None => {}
        }
        if elapsed() >= Duration::from_secs(1) {
            return SourceWait::TimedOut;
        }
        sleep(Duration::from_millis(20));
    }
    match stop_check() {
        Some(SetupStop::Cancelled) => SourceWait::Cancelled,
        Some(SetupStop::Reason(why)) => SourceWait::Stopped(why),
        None => SourceWait::Ready,
    }
}

fn unconfirmed_handback_suffix(restored: bool) -> &'static str {
    if restored {
        ""
    } else {
        "; the user's previous app couldn't be confirmed back in front"
    }
}

fn sleep_watching(
    duration: Duration,
    mut stop_check: impl FnMut() -> Option<SetupStop>,
) -> Option<SetupStop> {
    let start = Instant::now();
    while start.elapsed() < duration {
        if let Some(why) = stop_check() {
            return Some(why);
        }
        let left = duration.saturating_sub(start.elapsed());
        thread::sleep(left.min(Duration::from_millis(20)));
    }
    stop_check()
}

/// Type `keys` into `target` through the input method, `source` if named,
/// else the user's current one. Blocking. An error says why nothing was
/// typed.
pub fn type_keys(
    target: WindowTarget,
    keys: &[KeyChord],
    source: Option<&str>,
    wake: impl FnOnce(std::sync::Arc<dyn Fn() -> bool + Send + Sync>),
    mode: agent_screen_model::autonomy::Mode,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<BorrowOutcome, String> {
    let cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync> = std::sync::Arc::new(cancelled);
    if cancelled() {
        return Ok(BorrowOutcome {
            typed: Typed::Cancelled(0),
            restored: false,
        });
    }
    let _session = super::real_input::SESSION_INPUT.try_lock().map_err(|_| {
        "an operation is using the session's keyboard or pointer; try again after it ends"
            .to_string()
    })?;
    if cancelled() {
        return Ok(BorrowOutcome {
            typed: Typed::Cancelled(0),
            restored: false,
        });
    }
    let baseline = capture_baseline_and_admit(
        super::real_input::user_input_seq,
        untapped_hid_counter,
        super::real_input::observer_token,
        || may_borrow(keys.len(), mode),
    )?;
    let clock = Instant::now();
    if cancelled() {
        return Ok(BorrowOutcome {
            typed: Typed::Cancelled(0),
            restored: false,
        });
    }
    // Respect Stop / YOLO revocation before touching focus or arming a hold.
    if let Some(why) = stop_signal() {
        return Ok(BorrowOutcome {
            typed: Typed::stopped(why, 0),
            restored: true,
        });
    }
    if mode.acts() && crate::autonomy::mode() != mode {
        return Err(
            "the user changed the Autonomy Mode before the keys went, so nothing was typed; try again".into(),
        );
    }
    // Validate the requested input source before arming the hold or changing
    // focus.
    let wanted = match source {
        Some(id) => match on_main(|| find_source(id)) {
            Some(found) => Some(found),
            None => return Err(format!("no enabled input source {id}")),
        },
        None => None,
    };
    if cancelled() {
        return Ok(BorrowOutcome {
            typed: Typed::Cancelled(0),
            restored: false,
        });
    }
    // Re-check Stop and Autonomy Mode after source lookup (which hopped to
    // the main thread) so a mode downgrade during lookup never arms a hold.
    if let Some(why) = stop_signal() {
        return Ok(BorrowOutcome {
            typed: Typed::stopped(why, 0),
            restored: true,
        });
    }
    if mode.acts() && crate::autonomy::mode() != mode {
        return Err(
            "the user changed the Autonomy Mode before the keys went, so nothing was typed; try again".into(),
        );
    }
    // In Auto and YOLO an armed hold is required (ADR 0025): without it the
    // borrow refuses before touching focus.
    let hold_id = start_hold_for_borrow(mode, super::armed_hold::start_borrow_id)?;
    let yolo = hold_id.is_some() && mode == agent_screen_model::autonomy::Mode::Yolo;
    let enforced_mode = mode.acts().then_some(mode);
    let saved = save_front();
    let watch = Watch {
        yolo,
        hold_id,
        started_token: baseline.token,
        started_seq: baseline.seq,
        started_untapped: baseline.untapped,
    };
    let setup_stop = || -> Option<SetupStop> {
        if cancelled() {
            return Some(SetupStop::Cancelled);
        }
        let mut mac = Mac {
            clock,
            target,
            hold_id,
            enforced_mode,
            cancelled: std::sync::Arc::clone(&cancelled),
            source: None,
        };
        check_setup_stop(&mut mac, watch).map(SetupStop::Reason)
    };
    let release_early = |is_cancelled: bool| -> bool {
        if is_cancelled {
            if let Some(id) = hold_id {
                super::armed_hold::finish_id(id, None, false);
            }
            return false;
        }
        let confirmed = handback_confirmed_now(saved, target);
        if let Some(id) = hold_id {
            finish_borrow_hold(id, confirmed, saved, target)
        } else {
            confirmed
        }
    };
    if let Some(why) = setup_stop() {
        let confirmed = release_early(matches!(why, SetupStop::Cancelled));
        return Ok(BorrowOutcome {
            typed: why.into_typed(),
            restored: confirmed,
        });
    }

    // The source first: switching in the agent's app would commit what its
    // input method still holds from the last call.
    let switched_to = if let Some(wanted) = &wanted {
        match switch_source_if(wanted, &|| setup_stop().is_none()) {
            SourceSwitch::Cancelled => {
                let why = setup_stop().unwrap_or(SetupStop::Cancelled);
                let confirmed = release_early(matches!(why, SetupStop::Cancelled));
                return Ok(BorrowOutcome {
                    typed: why.into_typed(),
                    restored: confirmed,
                });
            }
            SourceSwitch::Failed(reason) => {
                let confirmed = release_early(false);
                let suffix = unconfirmed_handback_suffix(confirmed);
                return Err(format!("{reason}, so nothing was typed{suffix}"));
            }
            SourceSwitch::Unchanged => None,
            SourceSwitch::Switched { before, wanted_id } => Some((before, wanted_id)),
        }
    } else {
        None
    };
    let source_ref = || switched_to.as_ref().map(|(b, id)| (b, id.as_str()));
    if let Some(why) = setup_stop() {
        if let Some((before, wanted_id)) = source_ref() {
            let _ = restore_source_if_still(before, wanted_id);
        }
        let confirmed = release_early(matches!(why, SetupStop::Cancelled));
        return Ok(BorrowOutcome {
            typed: why.into_typed(),
            restored: confirmed,
        });
    }
    // The agent's app comes to the front, its window key, the pointer
    // where it is.
    let application = ax::application(target.pid);
    HOLDING.store(target.pid, Ordering::Relaxed);
    super::catch::note_ours(target.pid);
    if ax::set_attribute_if(&application, "AXFrontmost", CFBoolean::new(true), || {
        setup_stop().is_none()
    })
    .is_none()
        && let Some(why) = setup_stop()
    {
        HOLDING.store(0, Ordering::Relaxed);
        if let Some((before, wanted_id)) = source_ref() {
            let _ = restore_source_if_still(before, wanted_id);
        }
        let confirmed = release_early(matches!(why, SetupStop::Cancelled));
        return Ok(BorrowOutcome {
            typed: why.into_typed(),
            restored: confirmed,
        });
    }
    if !ax::make_main_if(target, || setup_stop().is_none())
        && let Some(why) = setup_stop()
    {
        let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
        return Ok(BorrowOutcome {
            typed: why.into_typed(),
            restored,
        });
    }
    // Keys go to whichever app and window have keyboard focus. Wait for the
    // app to take global focus first, run `wake()` (with live stop/hold
    // cancellation) so windows that need a titlebar click to become key (file
    // panels, background windows, windows returning from a prior hand-back)
    // can become key, then require the exact target window (both PID and
    // window) to own focus before sending any key.
    let wake_cancelled = std::sync::Arc::clone(&cancelled);
    let wake_stop: std::sync::Arc<dyn Fn() -> bool + Send + Sync> =
        std::sync::Arc::new(move || {
            if wake_cancelled() {
                return true;
            }
            let mut mac = Mac {
                clock,
                target,
                hold_id,
                enforced_mode,
                cancelled: std::sync::Arc::clone(&wake_cancelled),
                source: None,
            };
            check_setup_stop(&mut mac, watch).is_some()
        });
    let asked = Instant::now();
    match acquire_target_focus_with(
        || ax::focused_app_pid() == Some(target.pid),
        || wake(std::sync::Arc::clone(&wake_stop)),
        || {
            target_focused_with(
                ax::focused_app_pid,
                || ax::focused_window_id(target.pid),
                target.pid,
                target.window_id,
            )
        },
        || {
            if setup_stop().is_none() && ax::focused_app_pid() == Some(target.pid) {
                let _ = ax::make_main_if(target, || setup_stop().is_none());
            }
        },
        setup_stop,
        thread::sleep,
        || asked.elapsed(),
    ) {
        FocusWait::Focused => {}
        FocusWait::Cancelled => {
            let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
            return Ok(BorrowOutcome {
                typed: Typed::Cancelled(0),
                restored,
            });
        }
        FocusWait::Stopped(why) => {
            let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
            return Ok(BorrowOutcome {
                typed: Typed::stopped(why, 0),
                restored,
            });
        }
        FocusWait::TimedOut => {
            let holder = ax::focused_app_pid();
            let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
            if cancelled() {
                return Ok(BorrowOutcome {
                    typed: Typed::Cancelled(0),
                    restored,
                });
            }
            let suffix = unconfirmed_handback_suffix(restored);
            let why_holder = if holder == Some(target.pid) {
                "another window of the same app keeps keyboard focus".to_string()
            } else {
                format!(
                    "{} keeps it",
                    holder
                        .and_then(app::name)
                        .unwrap_or_else(|| "another app".into())
                )
            };
            return Err(format!(
                "the window couldn't take keyboard focus: {why_holder}, so nothing was typed{suffix}"
            ));
        }
    }
    // A source just selected takes the app's keys only once the input
    // method has set up there: until then, a first letter goes in raw.
    if let Some((_, id)) = switched_to.as_ref() {
        let asked = Instant::now();
        match wait_for_source_with(
            || current_source_id().as_deref() == Some(id.as_str()),
            setup_stop,
            thread::sleep,
            || asked.elapsed(),
        ) {
            SourceWait::Ready => {}
            SourceWait::Cancelled => {
                let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
                return Ok(BorrowOutcome {
                    typed: Typed::Cancelled(0),
                    restored,
                });
            }
            SourceWait::Stopped(why) => {
                let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
                return Ok(BorrowOutcome {
                    typed: Typed::stopped(why, 0),
                    restored,
                });
            }
            SourceWait::TimedOut => {
                let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
                if cancelled() {
                    return Ok(BorrowOutcome {
                        typed: Typed::Cancelled(0),
                        restored,
                    });
                }
                let suffix = unconfirmed_handback_suffix(restored);
                return Err(format!(
                    "macOS didn't switch to input source {id} within 1 s, so nothing was typed{suffix}"
                ));
            }
        }
        if let Some(why) = sleep_watching(Duration::from_millis(250), setup_stop) {
            let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
            return Ok(BorrowOutcome {
                typed: why.into_typed(),
                restored,
            });
        }
    }
    if let Some(why) = sleep_watching(Duration::from_millis(100), setup_stop) {
        let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
        return Ok(BorrowOutcome {
            typed: why.into_typed(),
            restored,
        });
    }
    let typed = send_keys(
        &mut Mac {
            clock,
            target,
            hold_id,
            enforced_mode,
            cancelled: std::sync::Arc::clone(&cancelled),
            source: CGEventSource::new(CGEventSourceStateID::Private),
        },
        keys,
        watch,
    );
    if typed == Typed::All && !cancelled() {
        let _ = sleep_watching(Duration::from_millis(100), || {
            cancelled().then_some(SetupStop::Cancelled)
        });
    }

    let restored = give_back(saved, target, source_ref(), hold_id, &cancelled);
    log::info!(
        "typed {} of {} keys through the input method into pid {} window {} ({typed:?}); front app back to {:?} (confirmed={restored})",
        typed.sent(keys.len()),
        keys.len(),
        target.pid,
        target.window_id,
        saved.pid
    );
    Ok(BorrowOutcome { typed, restored })
}

/// What a borrow's keys read and do: macOS in the app, a script in tests.
trait Desk {
    /// On a monotonic clock.
    fn now(&mut self) -> Duration;
    /// The display entered Takeover or ended.
    fn cancelled(&mut self) -> bool {
        false
    }
    /// The user pressed the Input Bar's Stop, menu Stop, or Stop chord.
    fn stop_pressed(&mut self) -> bool;
    /// The screen locked, the Mac slept, or the session was switched out.
    fn revoked(&mut self) -> bool;
    /// Read `(stop_pressed, revoked)` from one atomic load when available so a
    /// `STOP_USER` transition arriving between two reads is never missed.
    fn stop_flags(&mut self) -> (bool, bool) {
        (self.stop_pressed(), self.revoked())
    }
    /// The user changed Autonomy Mode away from the mode this borrow started under.
    fn mode_changed(&mut self) -> bool;
    /// YOLO's grace after the user's first held key is over.
    fn grace_over(&mut self) -> bool;
    /// The armed hold holds a key or press of the user's.
    fn holding(&mut self) -> bool;
    /// The armed hold (when required) is still armed and enabled.
    fn hold_active(&mut self) -> bool;
    /// Atomically read `(hold_active, grace_over, holding)` under one lock when
    /// available so watchdog expiry cannot leave `hold_lost == false` while
    /// `grace_over == false`.
    fn hold_status(&mut self) -> (bool, bool, bool) {
        (self.hold_active(), self.grace_over(), self.holding())
    }
    /// The observer's continuous-watching token, or None when down.
    fn observer_token(&mut self) -> Option<ObserverToken>;
    /// The observer's count of the user's tapped events.
    fn user_input_seq(&mut self) -> u64;
    /// Contamination-free counter of untapped HID gesture/tablet events.
    fn untapped_hid_counter(&mut self) -> u64;
    /// The agent's target window (both PID and window) has keyboard focus.
    fn focused(&mut self) -> bool;
    /// Secure input is on, and the Autonomy Mode doesn't type past it.
    fn secure_input(&mut self) -> bool;
    /// Read live: the screen is locked, the user's displays sleep, or
    /// another session is in front. Stops the borrow as a revocation.
    fn session_paused(&mut self) -> bool {
        false
    }
    /// Prepare pre-post idle bookkeeping BEFORE the final lock-free Stop /
    /// user-touch checks so posting never acquires `POSTED` or reads HID
    /// counters after Stop has already been checked.
    fn prepare_post(&mut self) -> f64 {
        0.0
    }
    /// Send one key event to the front app.
    fn post(&mut self, chord: &KeyChord, down: bool);
    /// Send one key event using the pre-computed `idle` from `prepare_post`.
    fn post_prepared(&mut self, chord: &KeyChord, down: bool, _idle: f64) {
        self.post(chord, down);
    }
    /// Atomically inspect hold status and run `authorize` right before posting
    /// a key-down event (on macOS, holding `armed_hold::STATE` across
    /// authorization and `CGEvent::post` so hold teardown cannot win the gap).
    fn try_post_key_down(
        &mut self,
        chord: &KeyChord,
        idle: f64,
        _sent: usize,
        mut authorize: impl FnMut(&mut Self, bool, bool, bool) -> Option<Typed>,
    ) -> Result<(), Typed> {
        let (hold_active, grace_over, holding) = self.hold_status();
        if let Some(stop) = authorize(self, hold_active, grace_over, holding) {
            return Err(stop);
        }
        self.post_prepared(chord, true, idle);
        Ok(())
    }
    fn sleep(&mut self, time: Duration);
}

/// How a borrow watches for the user, fixed before admission.
#[derive(Clone, Copy)]
struct Watch {
    /// YOLO with the hold armed: the user's keys are held and the grace
    /// ends the borrow.
    yolo: bool,
    /// Auto or YOLO armed the hold with this id.
    hold_id: Option<u64>,
    /// The input observer's token captured before admission. Any change
    /// (disable, timeout, or recovery) means an observation gap occurred.
    started_token: ObserverToken,
    /// Its count of the user's tapped events then.
    started_seq: u64,
    /// CoreGraphics counter of untapped HID gesture/tablet events then.
    started_untapped: u64,
}

fn check_setup_stop(desk: &mut impl Desk, watch: Watch) -> Option<BorrowStop> {
    // Run WindowServer IPC checks (secure input, observer token, untapped HID
    // counter) BEFORE atomically sampling `(hold_active, grace_over, holding)`
    // and lock-free atomics (`user_input_seq`, single-load `STOP`), so a
    // watchdog expiry during `untapped_hid_counter()` is always observed in
    // `hold_lost` / `grace_over`.
    let secure_input = desk.secure_input();
    let paused = desk.session_paused();
    let observer_lost = desk.observer_token() != Some(watch.started_token);
    let untapped_now = desk.untapped_hid_counter();
    let (hold_active, grace_over, holding) = if watch.hold_id.is_some() {
        desk.hold_status()
    } else {
        (true, false, false)
    };
    let hold_lost = watch.hold_id.is_some() && !hold_active;
    let touched = user_touched(TouchSigns {
        grace_over: watch.yolo.then_some(grace_over),
        holding: watch.hold_id.is_some() && holding,
        seq_at_start: watch.started_seq,
        seq_now: desk.user_input_seq(),
        untapped_at_start: watch.started_untapped,
        untapped_now,
    });
    let (stop_pressed, revoked) = desk.stop_flags();
    BorrowCheck {
        stop_pressed,
        revoked: revoked || paused,
        mode_changed: desk.mode_changed(),
        touched,
        observer_lost,
        hold_lost,
        focused: true,
        secure_input,
        elapsed: desk.now(),
    }
    .stop()
}

/// Send `keys` one by one, each paced to `BORROW_PER_KEY`, and stop before
/// the next the moment Takeover or `BorrowCheck` says why.
fn send_keys(desk: &mut impl Desk, keys: &[KeyChord], watch: Watch) -> Typed {
    let started = desk.now();
    for (sent, chord) in keys.iter().enumerate() {
        if desk.cancelled() {
            return Typed::Cancelled(sent);
        }
        let key_start = desk.now();
        // Run pre-post idle bookkeeping FIRST, then WindowServer IPC checks
        // (focus, secure input, observer token, untapped HID counter), and
        // FINALLY atomically verify hold status + lock-free atomics
        // (`cancelled`, `user_input_seq`, single atomic `STOP` load, mode,
        // elapsed) while holding `armed_hold::STATE` across key-down post.
        let post_idle = desk.prepare_post();
        let focused = desk.focused();
        let secure_input = desk.secure_input();
        let paused = desk.session_paused();
        let observer_lost = desk.observer_token() != Some(watch.started_token);
        let untapped_now = desk.untapped_hid_counter();
        if let Err(stop) = desk.try_post_key_down(
            chord,
            post_idle,
            sent,
            |desk, hold_active, grace_over, holding| {
                if desk.cancelled() {
                    return Some(Typed::Cancelled(sent));
                }
                let hold_lost = watch.hold_id.is_some() && !hold_active;
                let touched = user_touched(TouchSigns {
                    grace_over: watch.yolo.then_some(grace_over),
                    holding: watch.hold_id.is_some() && holding,
                    seq_at_start: watch.started_seq,
                    seq_now: desk.user_input_seq(),
                    untapped_at_start: watch.started_untapped,
                    untapped_now,
                });
                let (stop_pressed, revoked) = desk.stop_flags();
                let check = BorrowCheck {
                    stop_pressed,
                    revoked: revoked || paused,
                    mode_changed: desk.mode_changed(),
                    touched,
                    observer_lost,
                    hold_lost,
                    focused,
                    secure_input,
                    elapsed: desk.now().saturating_sub(started),
                };
                check.stop().map(|why| Typed::stopped(why, sent))
            },
        ) {
            return stop;
        }
        desk.sleep(KEY_HELD);
        desk.post(chord, false);
        let into_key = desk.now().saturating_sub(key_start);
        desk.sleep(key_up_wait(into_key));
    }
    Typed::All
}

/// The user's Mac during a borrow.
struct Mac {
    clock: Instant,
    /// The agent's target window.
    target: WindowTarget,
    /// Active armed-hold id when running under Auto or YOLO.
    hold_id: Option<u64>,
    /// Autonomy Mode that authorized this borrow (Auto or YOLO); None for Ask.
    enforced_mode: Option<agent_screen_model::autonomy::Mode>,
    /// True once Takeover cancelled or ended this display.
    cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    source: Option<CFRetained<CGEventSource>>,
}

impl Mac {
    fn build_event(&self, chord: &KeyChord, down: bool) -> Option<CFRetained<CGEvent>> {
        let event = CGEvent::new_keyboard_event(self.source.as_deref(), chord.code, down)?;
        CGEvent::set_flags(Some(&event), super::input::flags(chord.modifiers));
        // Agent Screen's own: an armed hold lets it pass.
        CGEvent::set_integer_value_field(
            Some(&event),
            objc2_core_graphics::CGEventField::EventSourceUserData,
            super::real_input::TAG,
        );
        Some(event)
    }
}

impl Desk for Mac {
    fn now(&mut self) -> Duration {
        self.clock.elapsed()
    }

    fn cancelled(&mut self) -> bool {
        (self.cancelled)()
    }

    fn stop_pressed(&mut self) -> bool {
        STOP.load(Ordering::SeqCst) == STOP_USER
    }

    fn revoked(&mut self) -> bool {
        STOP.load(Ordering::SeqCst) == STOP_REVOKED
    }

    fn stop_flags(&mut self) -> (bool, bool) {
        match STOP.load(Ordering::SeqCst) {
            STOP_USER => (true, false),
            STOP_REVOKED => (false, true),
            _ => (false, false),
        }
    }

    fn mode_changed(&mut self) -> bool {
        self.enforced_mode
            .is_some_and(|mode| crate::autonomy::mode() != mode)
    }

    fn grace_over(&mut self) -> bool {
        super::armed_hold::grace_over()
    }

    fn holding(&mut self) -> bool {
        super::armed_hold::holding()
    }

    fn hold_active(&mut self) -> bool {
        self.hold_id.is_none_or(super::armed_hold::hold_active)
    }

    fn hold_status(&mut self) -> (bool, bool, bool) {
        self.hold_id
            .map_or((true, false, false), super::armed_hold::hold_status)
    }

    fn observer_token(&mut self) -> Option<ObserverToken> {
        super::real_input::observer_token()
    }

    fn user_input_seq(&mut self) -> u64 {
        super::real_input::user_input_seq()
    }

    fn untapped_hid_counter(&mut self) -> u64 {
        untapped_hid_counter()
    }

    fn focused(&mut self) -> bool {
        target_focused_with(
            ax::focused_app_pid,
            || ax::focused_window_id(self.target.pid),
            self.target.pid,
            self.target.window_id,
        )
    }

    fn secure_input(&mut self) -> bool {
        !crate::autonomy::unrestricted() && secure_input()
    }

    fn session_paused(&mut self) -> bool {
        super::activity::session_pause().is_some()
    }

    fn prepare_post(&mut self) -> f64 {
        prepare_post_idle()
    }

    fn post(&mut self, chord: &KeyChord, down: bool) {
        let idle = prepare_post_idle();
        self.post_prepared(chord, down, idle);
    }

    fn post_prepared(&mut self, chord: &KeyChord, down: bool, idle: f64) {
        let Some(event) = self.build_event(chord, down) else {
            return;
        };
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&event));
        commit_posted(idle);
    }

    fn try_post_key_down(
        &mut self,
        chord: &KeyChord,
        idle: f64,
        sent: usize,
        mut authorize: impl FnMut(&mut Self, bool, bool, bool) -> Option<Typed>,
    ) -> Result<(), Typed> {
        // Construct the CGEvent BEFORE locking `armed_hold::STATE` so the lock
        // covers only the lock-free authorization checks and `CGEvent::post`.
        let event = self.build_event(chord, true);
        if let Some(hold_id) = self.hold_id {
            let mut stop_out = None;
            let posted = super::armed_hold::post_while_armed(
                hold_id,
                |hold_active, grace_over, holding| {
                    if let Some(stop) = authorize(self, hold_active, grace_over, holding) {
                        stop_out = Some(stop);
                        false
                    } else {
                        true
                    }
                },
                || {
                    if let Some(ev) = &event {
                        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(ev));
                    }
                },
            );
            if let Some(stop) = stop_out {
                return Err(stop);
            }
            if posted.is_err() {
                return Err(Typed::HoldLost(sent));
            }
            if event.is_some() {
                commit_posted(idle);
            }
            return Ok(());
        }
        // Even without an armed hold (Ask mode), hold `armed_hold::STATE`
        // across `authorize` + `CGEvent::post` so `stop_typing()` can never
        // race between loading `STOP` and posting the key-down event.
        let mut stop_out = None;
        super::armed_hold::with_state_lock(|| {
            if let Some(stop) = authorize(self, true, false, false) {
                stop_out = Some(stop);
                return;
            }
            if let Some(ev) = &event {
                CGEvent::post(CGEventTapLocation::SessionEventTap, Some(ev));
            }
        });
        if let Some(stop) = stop_out {
            return Err(stop);
        }
        if event.is_some() {
            commit_posted(idle);
        }
        Ok(())
    }

    fn sleep(&mut self, time: Duration) {
        thread::sleep(time);
    }
}

/// Wait up to 500 ms for hand-back to complete, requiring BOTH `frontmost_pid`
/// and AX focus (plus the saved window when known) so the wait never exits
/// early while `frontmost_pid` is still catching up to AX focus.
fn wait_for_handback_with(
    saved: SavedFront,
    target: WindowTarget,
    mut read_focus: impl FnMut() -> (Option<i32>, Option<i32>, Option<u32>),
    mut retry_windows: impl FnMut(),
    mut sleep: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
) -> bool {
    let mut retried = false;
    while elapsed() < Duration::from_millis(500) {
        let (front_now, focused_app_now, focused_window_now) = read_focus();
        let ready = if saved.window.is_some() {
            handback_confirmed(
                saved.pid,
                saved.window,
                target.pid,
                target.window_id,
                front_now,
                focused_app_now,
                focused_window_now,
            )
        } else {
            front_now == saved.pid && focused_app_now == saved.pid
        };
        if ready {
            return true;
        }
        if !retried && elapsed() >= Duration::from_millis(200) {
            retried = true;
            retry_windows();
        }
        sleep(Duration::from_millis(20));
    }
    false
}

/// Emergency non-blocking hand-off when an armed hold expired (either before
/// entering restoration OR mid-restoration, including when Agent Screen itself
/// was the saved front app) while the agent's app still owns frontmost focus.
/// Never runs once Takeover has cancelled the borrow. Rechecks same-PID
/// focused window INSIDE `give_front_if`'s guard so a user switching windows
/// in that PID during lock acquisition is never overridden.
#[allow(clippy::too_many_arguments)]
fn emergency_handback_with(
    front: i32,
    saved: SavedFront,
    target: WindowTarget,
    cancelled: &dyn Fn() -> bool,
    mut frontmost_pid: impl FnMut() -> Option<i32>,
    mut focused_window_id: impl FnMut(i32) -> Option<u32>,
    mut give_front_if: impl FnMut(i32, u32, &mut dyn FnMut() -> bool) -> bool,
    mut activate_if: impl FnMut(i32, &mut dyn FnMut() -> bool) -> bool,
) {
    if cancelled() || frontmost_pid() != Some(target.pid) {
        return;
    }
    if let Some(win) = saved
        .window
        .filter(|&w| front != target.pid || w != target.window_id)
    {
        let mut allowed = || {
            !cancelled()
                && frontmost_pid() == Some(target.pid)
                && (front != target.pid || focused_window_id(target.pid) == Some(target.window_id))
                && frontmost_pid() == Some(target.pid)
                && !cancelled()
        };
        let _ = give_front_if(front, win, &mut allowed);
    }
    if front != target.pid {
        let mut allowed = || !cancelled() && frontmost_pid() == Some(target.pid);
        let _ = activate_if(front, &mut allowed);
    }
}

fn emergency_handback(
    front: i32,
    saved: SavedFront,
    target: WindowTarget,
    cancelled: &dyn Fn() -> bool,
) {
    emergency_handback_with(
        front,
        saved,
        target,
        cancelled,
        app::frontmost_pid,
        ax::focused_window_id,
        |pid, win, allowed| super::input::give_front_if(pid, win, allowed),
        |pid, allowed| app::activate_if(pid, allowed),
    );
}

/// Put the user's front app and window back (unless Takeover cancelled this
/// display), restore their input source if our temporary source is still
/// active, and release any armed hold only once global keyboard focus and
/// window ownership are confirmed. Returns whether hand-back was confirmed.
fn give_back(
    saved: SavedFront,
    target: WindowTarget,
    source: Option<(&Source, &str)>,
    hold_id: Option<u64>,
    cancelled: &std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
) -> bool {
    let our_pid = std::process::id() as i32;
    let before_restore = app::frontmost_pid();
    let returned_at = std::cell::Cell::new(None);
    // Keep hand-back focus writes strictly inside the armed hold's 3 s limit
    // (`MAX_HOLD_MS`). Once the watchdog expires the hold back to `Idle` (or
    // tap fails), `HoldBudget::Ended` returns `None` so hand-back never invents
    // a fresh AX/activation budget after releasing the user's input.
    let hold_deadline = |margin_ms: u64, fallback: Duration| -> Option<Instant> {
        let Some(id) = hold_id else {
            return Some(Instant::now() + fallback);
        };
        match super::armed_hold::hold_budget(id) {
            super::armed_hold::HoldBudget::Unheld => Some(Instant::now() + fallback),
            super::armed_hold::HoldBudget::Until(dl) => Some(
                dl.checked_sub(Duration::from_millis(margin_ms))
                    .unwrap_or(dl),
            ),
            super::armed_hold::HoldBudget::Ended => None,
        }
    };
    let focus_reader = std::cell::RefCell::new(BoundedOp::new(move || {
        read_handback_focus_with(
            saved.pid,
            our_pid,
            ax::focused_window_id,
            app::frontmost_pid,
            ax::focused_app_pid,
        )
    }));
    let confirmed = complete_handback_with(
        saved,
        target,
        hold_id.is_some(),
        |front, saved, target| {
            if cancelled() {
                return;
            }
            if let Some(ax_deadline) = hold_deadline(300, Duration::from_millis(400))
                && restore_allowed(hold_id, ax_deadline)
                && front != our_pid
            {
                // Non-blocking WindowServer focus restore first when we
                // know the user's window (or non-blocking
                // NSRunningApplication activation when the window is
                // unknown or `give_front` didn't switch apps), registering
                // `catch::note_ours` BEFORE checking `restore_allowed`
                // inside `give_front_if`/`activate_if`.
                if let Some(win) = saved
                    .window
                    .filter(|&w| front != target.pid || w != target.window_id)
                {
                    let _ = super::input::give_front_if(front, win, || {
                        !cancelled() && restore_allowed(hold_id, ax_deadline)
                    });
                }
                if !cancelled() && front != target.pid && app::frontmost_pid() != Some(front) {
                    let _ = app::activate_if(front, || {
                        !cancelled() && restore_allowed(hold_id, ax_deadline)
                    });
                }
                if !cancelled() && restore_allowed(hold_id, ax_deadline) {
                    let cancel_worker = std::sync::Arc::clone(cancelled);
                    let mut restorer = BoundedOp::new(move || {
                        restore_saved_windows(
                            front,
                            saved,
                            target,
                            ax_deadline,
                            hold_id,
                            &*cancel_worker,
                        )
                    });
                    let _ = restorer.run_until(ax_deadline);
                }
            }
            // If the hold already expired BEFORE entering OR expired DURING
            // normal restoration above (including when `front == our_pid`
            // deferred activation to the next step), run emergency non-blocking
            // hand-off while the agent app still owns frontmost focus.
            if !cancelled()
                && hold_id.is_some()
                && hold_deadline(300, Duration::from_millis(400))
                    .is_none_or(|dl| !restore_allowed(hold_id, dl))
            {
                emergency_handback(front, saved, target, &**cancelled);
            }
        },
        |front| {
            if cancelled() {
                return;
            }
            if front != target.pid || app::frontmost_pid() != Some(front) {
                if let Some(dl) = hold_deadline(250, Duration::from_secs(1))
                    && restore_allowed(hold_id, dl)
                {
                    return_front_before(front, dl, hold_id, cancelled);
                    if app::frontmost_pid() == Some(front) {
                        returned_at.set(Some(Instant::now()));
                    }
                }
                // If hold expired before or during `return_front_before`
                // (including when Agent Screen itself was `front`), fall
                // through to emergency hand-off instead of stranding the agent
                // app in front.
                if !cancelled()
                    && hold_id.is_some()
                    && app::frontmost_pid() == Some(target.pid)
                    && hold_deadline(250, Duration::from_secs(1))
                        .is_none_or(|dl| !restore_allowed(hold_id, dl))
                {
                    emergency_handback(front, saved, target, &**cancelled);
                }
            }
        },
        |_front, _want| {
            if cancelled() {
                return;
            }
            let start = Instant::now();
            let ready = wait_for_handback_with(
                saved,
                target,
                || {
                    if cancelled() {
                        return (None, None, None);
                    }
                    let Some(dl) = hold_deadline(200, Duration::from_millis(500)) else {
                        return (None, None, None);
                    };
                    focus_reader
                        .borrow_mut()
                        .run_until(dl)
                        .unwrap_or((None, None, None))
                },
                || {
                    if !cancelled()
                        && let Some(dl) = hold_deadline(200, Duration::from_millis(500))
                        && restore_allowed(hold_id, dl)
                        && let Some(front) = saved.pid.filter(|&p| p != our_pid)
                    {
                        if let Some(win) = saved
                            .window
                            .filter(|&w| front != target.pid || w != target.window_id)
                        {
                            let _ = super::input::give_front_if(front, win, || {
                                !cancelled() && restore_allowed(hold_id, dl)
                            });
                        }
                        if !cancelled()
                            && front != target.pid
                            && app::frontmost_pid() != Some(front)
                        {
                            let _ = app::activate_if(front, || {
                                !cancelled() && restore_allowed(hold_id, dl)
                            });
                        }
                    }
                },
                thread::sleep,
                || {
                    if cancelled() {
                        return Duration::from_millis(500);
                    }
                    match hold_deadline(200, Duration::from_millis(500)) {
                        Some(dl) if Instant::now() < dl => start.elapsed(),
                        _ => Duration::from_millis(500),
                    }
                },
            );
            // If focus was still unconfirmed when the hold expired during the
            // final wait, attempt non-blocking emergency handback before
            // finishing so the agent app isn't left in front.
            if !ready
                && !cancelled()
                && hold_id.is_some()
                && let Some(front) = saved.pid
                && hold_deadline(200, Duration::from_millis(500))
                    .is_none_or(|dl| !restore_allowed(hold_id, dl))
            {
                emergency_handback(front, saved, target, &**cancelled);
            }
        },
        || HOLDING.store(0, Ordering::Relaxed),
        || {
            if let Some((before, wanted_id)) = source {
                let _ = restore_source_if_still(before, wanted_id);
            }
        },
        |_pid| {
            if cancelled() {
                return (None, None, None);
            }
            if hold_id.is_some()
                && let Some(at) = returned_at.get()
                && before_restore != saved.pid
                && let Some(dl) = hold_deadline(150, REPLAY_SETTLE)
            {
                let left = REPLAY_SETTLE
                    .saturating_sub(at.elapsed())
                    .min(dl.saturating_duration_since(Instant::now()));
                if !left.is_zero() {
                    let _ = sleep_watching(left, || cancelled().then_some(SetupStop::Cancelled));
                }
            }
            if cancelled() {
                return (None, None, None);
            }
            let Some(dl) = hold_deadline(100, Duration::from_millis(500)) else {
                if let Some(front) = saved.pid {
                    emergency_handback(front, saved, target, &**cancelled);
                }
                return (None, None, None);
            };
            focus_reader
                .borrow_mut()
                .run_until(dl)
                .unwrap_or((None, None, None))
        },
        |confirmed| {
            if let Some(id) = hold_id {
                if cancelled() {
                    super::armed_hold::finish_id(id, None, false);
                    false
                } else {
                    finish_borrow_hold(id, confirmed, saved, target)
                }
            } else {
                confirmed
            }
        },
    );
    if !confirmed && !cancelled() {
        log::warn!(
            "ime: hand-back couldn't confirm saved front {saved:?} for target {target:?}; held key downs dropped if armed"
        );
    }
    confirmed
}

/// Bring the user's app `front` back to the front strictly before `deadline`
/// (while `hold_id` has not expired and Takeover has not cancelled), issuing
/// non-blocking `app::activate_if` first and bounding the `AXFrontmost` write
/// through `BoundedOp` + `ax::set_attribute_if` so neither activation nor a
/// delayed AX IPC can move focus after the armed hold releases the user's
/// input or Takeover begins.
fn return_front_before(
    front: i32,
    deadline: Instant,
    hold_id: Option<u64>,
    cancelled: &std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
) {
    if cancelled() {
        return;
    }
    let _ = app::activate_if(front, || !cancelled() && restore_allowed(hold_id, deadline));
    if cancelled() || app::frontmost_pid() == Some(front) || !restore_allowed(hold_id, deadline) {
        return;
    }
    let cancel_worker = std::sync::Arc::clone(cancelled);
    let mut setter = BoundedOp::new(move || {
        ax::set_attribute_if(
            &ax::application(front),
            "AXFrontmost",
            CFBoolean::new(true),
            || !cancel_worker() && restore_allowed(hold_id, deadline),
        )
        .unwrap_or(false)
    });
    let _ = setter.run_until(deadline);
    let asked = Instant::now();
    let mut retried = false;
    while !cancelled() && app::frontmost_pid() != Some(front) && restore_allowed(hold_id, deadline)
    {
        if !retried && asked.elapsed() > Duration::from_millis(120) {
            retried = true;
            if !app::activate_if(front, || !cancelled() && restore_allowed(hold_id, deadline)) {
                break;
            }
        }
        let step =
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now()));
        if step.is_zero() {
            break;
        }
        thread::sleep(step);
    }
}

/// Bring the user's app `front` back to the front, waiting up to 1 s.
pub fn return_front(front: i32) {
    return_front_unless(front, || false);
}

/// As `return_front`, but stop waiting once `stop` says so, as when the
/// user acts: then what they did stands. Some apps, Electron ones and
/// Dia, take AXFrontmost and stay behind; NSRunningApplication brings
/// those.
pub fn return_front_unless(front: i32, stop: impl Fn() -> bool) {
    if stop() {
        return;
    }
    super::catch::note_ours(front);
    if ax::set_attribute_if(
        &ax::application(front),
        "AXFrontmost",
        CFBoolean::new(true),
        || !stop(),
    )
    .is_none()
        && stop()
    {
        return;
    }
    let asked = Instant::now();
    let mut fallback = false;
    while app::frontmost_pid() != Some(front) && asked.elapsed() < Duration::from_secs(1) {
        if stop() {
            return;
        }
        if !fallback && asked.elapsed() > Duration::from_millis(200) {
            fallback = true;
            log::debug!("front: pid {front} ignored AXFrontmost; activating it");
            if stop() || !app::activate(front) {
                // It quit, or macOS refused: waiting won't change that.
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    if app::frontmost_pid() != Some(front) && !stop() {
        log::warn!("front: pid {front} didn't come back to the front");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::ime::{
        BORROW_DEADLINE, BORROW_LONGEST, BORROW_PER_KEY, KEY_UP_SETTLE, MAX_BORROW_KEYS,
    };

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// How long the user had been idle when the script's clock started.
    const QUIET_BEFORE: f64 = 5.0;

    /// A scripted Mac. Its clock moves only when the borrow sleeps or reads
    /// the focus; the user's keys, untapped HID gestures, and other agents'
    /// posts come at set times on it.
    #[derive(Default)]
    struct Script {
        clock: Duration,
        /// What one focus read costs.
        focus_read: Duration,
        /// The idle timer's last reset.
        reset_at: Option<Duration>,
        /// `POSTED`: Agent Screen's recent posts (oldest first).
        posted: Vec<(Duration, f64)>,
        /// The input observer watches, with outage `[dies, recovers)`.
        watching: bool,
        observer_dies_at: Option<Duration>,
        observer_recovers_at: Option<Duration>,
        /// `real_input::user_input_seq` and when the last event was noted.
        seq: u64,
        seen_at: Option<Duration>,
        /// Contamination-free counter for untapped gesture/tablet HID events.
        untapped_counter: u64,
        /// When the user presses or releases a key (tapped by observer/hold).
        user_keys: Vec<Duration>,
        /// When the user makes an untapped HID gesture (such as a trackpad
        /// pinch): increments `untapped_counter` without touching `seq`.
        untapped_hid: Vec<Duration>,
        /// Auto or YOLO armed the hold: it swallows the user's keys.
        hold: bool,
        hold_dies_at: Option<Duration>,
        held_since: Option<Duration>,
        /// Other agents post to their apps this often, noting each post.
        others_post_every: Option<Duration>,
        others_next: Duration,
        stop_at: Option<Duration>,
        revoked_at: Option<Duration>,
        mode_changed_at: Option<Duration>,
        focus_lost_at: Option<Duration>,
        secure_at: Option<Duration>,
        /// The screen locks (or the Mac sleeps, or the session switches)
        /// with no notification seen yet: only the live read knows.
        paused_at: Option<Duration>,
        /// The borrow's own posts: when, and down or up.
        posts: Vec<(Duration, bool)>,
    }

    impl Script {
        fn observer_state(&self) -> Option<ObserverToken> {
            if !self.watching {
                return None;
            }
            match (self.observer_dies_at, self.observer_recovers_at) {
                (Some(dies), Some(recovers)) if self.clock >= recovers => {
                    let _ = dies;
                    Some(ObserverToken::for_test(3))
                }
                (Some(dies), _) if self.clock >= dies => None,
                _ => Some(ObserverToken::for_test(1)),
            }
        }

        fn observer_runs(&self) -> bool {
            self.observer_state().is_some()
        }

        fn hold_runs(&self) -> bool {
            self.hold && self.hold_dies_at.is_none_or(|at| self.clock < at)
        }

        /// `ime::user_idle` over the script's timer, observer and posts.
        fn idle(&self) -> f64 {
            let now = self.clock.as_secs_f64();
            let since = |at: Option<Duration>| match at {
                Some(at) => now - at.as_secs_f64(),
                None => QUIET_BEFORE + now,
            };
            let posts: Vec<(f64, f64)> = self
                .posted
                .iter()
                .map(|&(at, before)| (now - at.as_secs_f64(), before))
                .collect();
            resolve_user_idle(
                since(self.reset_at),
                self.observer_runs().then(|| since(self.seen_at)),
                &posts,
            )
        }

        /// `ime::note_posted`, then the post's reset of the idle timer.
        fn note_and_post(&mut self) {
            let before = self.idle();
            self.posted.push((self.clock, before));
            if self.posted.len() > RECENT_POSTS {
                self.posted.remove(0);
            }
            self.reset_at = Some(self.clock);
        }

        /// One tapped event of the user's, now.
        fn user_key(&mut self) {
            self.reset_at = Some(self.clock);
            if self.hold_runs() {
                // Swallowed: the observer never sees it, the hold notes it.
                self.held_since.get_or_insert(self.clock);
            } else if !self.observer_runs() {
                return;
            }
            self.seq += 1;
            self.seen_at = Some(self.clock);
        }

        /// One untapped HID event (trackpad gesture), now.
        fn untapped(&mut self) {
            self.reset_at = Some(self.clock);
            self.untapped_counter += 1;
        }

        /// Move the clock, with what happens meanwhile in its order.
        fn advance(&mut self, by: Duration) {
            let to = self.clock + by;
            loop {
                let user = self.user_keys.first().copied().filter(|at| *at <= to);
                let hid = self.untapped_hid.first().copied().filter(|at| *at <= to);
                let other = self
                    .others_post_every
                    .map(|_| self.others_next)
                    .filter(|at| *at <= to);
                let next = [user, hid, other].into_iter().flatten().min();
                let Some(at) = next else {
                    break;
                };
                self.clock = at;
                if user == Some(at) {
                    self.user_keys.remove(0);
                    self.user_key();
                } else if hid == Some(at) {
                    self.untapped_hid.remove(0);
                    self.untapped();
                } else {
                    self.note_and_post();
                    self.others_next = at + self.others_post_every.unwrap_or_default();
                }
            }
            self.clock = to;
        }

        /// The borrow's `Watch`, read as `type_keys` reads it.
        fn watch(&self, mode: agent_screen_model::autonomy::Mode) -> Watch {
            let hold_id = (mode.acts() && self.hold).then_some(1);
            Watch {
                yolo: hold_id.is_some() && mode == agent_screen_model::autonomy::Mode::Yolo,
                hold_id,
                started_token: self
                    .observer_state()
                    .expect("a borrow starts only while the observer watches"),
                started_seq: self.seq,
                started_untapped: self.untapped_counter,
            }
        }

        fn downs(&self) -> Vec<Duration> {
            let downs = self.posts.iter().filter(|(_, down)| *down);
            downs.map(|(at, _)| *at).collect()
        }
    }

    impl Desk for Script {
        fn now(&mut self) -> Duration {
            self.clock
        }

        fn stop_pressed(&mut self) -> bool {
            self.stop_at.is_some_and(|at| self.clock >= at)
        }

        fn revoked(&mut self) -> bool {
            self.revoked_at.is_some_and(|at| self.clock >= at)
        }

        fn mode_changed(&mut self) -> bool {
            self.mode_changed_at.is_some_and(|at| self.clock >= at)
        }

        fn grace_over(&mut self) -> bool {
            if !self.hold_runs() {
                // Simulate hard-timeout releasing the hold and clearing grace state.
                return false;
            }
            let grace = ms(agent_screen_model::user_activity::HELD_GRACE_MS);
            self.held_since
                .is_some_and(|since| self.clock >= since + grace)
        }

        fn holding(&mut self) -> bool {
            self.hold_runs() && self.held_since.is_some()
        }

        fn hold_active(&mut self) -> bool {
            self.hold_runs()
        }

        fn observer_token(&mut self) -> Option<ObserverToken> {
            self.observer_state()
        }

        fn user_input_seq(&mut self) -> u64 {
            self.seq
        }

        fn untapped_hid_counter(&mut self) -> u64 {
            self.untapped_counter
        }

        fn focused(&mut self) -> bool {
            self.advance(self.focus_read);
            self.focus_lost_at.is_none_or(|at| self.clock < at)
        }

        fn secure_input(&mut self) -> bool {
            self.secure_at.is_some_and(|at| self.clock >= at)
        }

        fn session_paused(&mut self) -> bool {
            self.paused_at.is_some_and(|at| self.clock >= at)
        }

        fn post(&mut self, _chord: &KeyChord, down: bool) {
            self.note_and_post();
            self.posts.push((self.clock, down));
        }

        fn sleep(&mut self, time: Duration) {
            self.advance(time);
        }
    }

    fn keys(count: usize) -> Vec<KeyChord> {
        let key = KeyChord {
            code: 0,
            modifiers: Default::default(),
        };
        vec![key; count]
    }

    use agent_screen_model::autonomy::Mode;

    fn run(script: &mut Script, count: usize, mode: Mode) -> Typed {
        let watch = script.watch(mode);
        send_keys(script, &keys(count), watch)
    }

    /// The observer watches, and other agents note a post every 10 ms.
    fn watched() -> Script {
        Script {
            watching: true,
            others_post_every: Some(ms(10)),
            ..Script::default()
        }
    }

    #[test]
    fn a_users_key_stops_an_ask_borrow_before_the_next_key() {
        let mut script = watched();
        script.user_keys = vec![ms(202)];
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
        assert_eq!(script.posts.len(), 12);
        assert_eq!(script.posts.last(), Some(&(ms(210), false)));
        assert_eq!(script.clock, ms(240));
    }

    #[test]
    fn a_users_pointer_move_stops_it_whenever_it_comes() {
        for at in [201, 210, 225, 239] {
            let mut script = watched();
            script.user_keys = vec![ms(at)];
            assert_eq!(
                run(&mut script, 250, Mode::Ask),
                Typed::Stopped(6),
                "at {at} ms"
            );
        }
    }

    #[test]
    fn a_touch_during_the_focus_read_stops_that_key() {
        let mut script = watched();
        script.focus_read = ms(3);
        // The seventh key's read runs from 240 to 243 ms.
        script.user_keys = vec![ms(241)];
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
        assert_eq!(script.posts.len(), 12);
    }

    #[test]
    fn a_touch_while_the_app_comes_forward_sends_no_key() {
        let mut script = watched();
        let watch = script.watch(Mode::Ask);
        script.user_keys = vec![ms(120)];
        script.advance(ms(300));
        assert_eq!(send_keys(&mut script, &keys(10), watch), Typed::Stopped(0));
        assert!(script.posts.is_empty());
    }

    #[test]
    fn untapped_trackpad_gesture_2_ms_after_post_stops_a_live_borrow() {
        // Even 2 ms after key 6's down (202 ms, inside the old 5 ms HID slack)
        // with background posts every 10 ms and `seq` unchanged, the dedicated
        // untapped HID counter catches the trackpad gesture immediately.
        let mut script = watched();
        script.untapped_hid = vec![ms(202)];
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
        assert_eq!(script.posts.len(), 12);

        // And while the app is coming forward before key 0.
        let mut script = watched();
        let watch = script.watch(Mode::Ask);
        script.untapped_hid = vec![ms(120)];
        script.advance(ms(300));
        assert_eq!(send_keys(&mut script, &keys(10), watch), Typed::Stopped(0));
        assert!(script.posts.is_empty());
    }

    #[test]
    fn burst_of_posts_never_causes_a_false_stop_during_live_borrow() {
        // Other agents post every 1 ms (exceeding any small post ring): live
        // borrows use observer seq + untapped HID counter, never the post ring.
        let mut script = Script {
            watching: true,
            others_post_every: Some(ms(1)),
            focus_read: ms(3),
            ..Script::default()
        };
        assert_eq!(run(&mut script, MAX_BORROW_KEYS, Mode::Ask), Typed::All);
        assert_eq!(script.posts.len(), 2 * MAX_BORROW_KEYS);
    }

    #[test]
    fn armed_hold_loss_or_timeout_stops_auto_and_yolo_borrow() {
        // YOLO hold tap fails or hard-timeout releases it (clearing grace_over)
        // at 500 ms: borrow stops immediately at key 13 with HoldLost rather
        // than continuing unprotected.
        for mode in [Mode::Auto, Mode::Yolo] {
            let mut script = watched();
            script.hold = true;
            script.hold_dies_at = Some(ms(500));
            assert_eq!(run(&mut script, 250, mode), Typed::HoldLost(13));
            assert_eq!(script.posts.len(), 26);
        }
    }

    #[test]
    fn mid_borrow_mode_change_stops_yolo_and_auto_borrow() {
        for mode in [Mode::Auto, Mode::Yolo] {
            let mut script = watched();
            script.hold = true;
            script.mode_changed_at = Some(ms(215));
            assert_eq!(run(&mut script, 250, mode), Typed::ModeChanged(6));
            assert_eq!(script.posts.len(), 12);
        }
    }

    #[test]
    fn baseline_captured_before_admit_catches_mid_admission_touch_and_outage() {
        let seq = std::cell::Cell::new(10u64);
        let untapped = std::cell::Cell::new(5u64);
        let token = std::cell::Cell::new(Some(ObserverToken::for_test(1)));

        // Touch + observer outage/recovery occur DURING `admit`: baseline
        // keeps the pre-admit values so setup_stop catches both immediately.
        let base = capture_baseline_and_admit(
            || seq.get(),
            || untapped.get(),
            || token.get(),
            || {
                seq.set(11);
                token.set(Some(ObserverToken::for_test(3)));
                Ok(())
            },
        )
        .expect("admit succeeded");
        assert_eq!(base.seq, 10);
        assert_eq!(base.token, ObserverToken::for_test(1));
        assert_ne!(seq.get(), base.seq);
        assert_ne!(token.get(), Some(base.token));

        // If observer was down before admit and recovered during admit, still refused.
        let err = capture_baseline_and_admit(|| 10, || 5, || None, || Ok(())).unwrap_err();
        assert_eq!(err, OBSERVER_UNAVAILABLE);
    }

    #[test]
    fn its_own_keys_and_other_agents_posts_never_stop_a_borrow() {
        for others_post_every in [None, Some(ms(10)), Some(ms(7))] {
            let mut script = Script {
                watching: true,
                others_post_every,
                focus_read: ms(3),
                ..Script::default()
            };
            assert_eq!(
                run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
                Typed::All,
                "others every {others_post_every:?}"
            );
            assert_eq!(script.posts.len(), 2 * MAX_BORROW_KEYS);
            assert!((script.idle() - (QUIET_BEFORE + 10.0)).abs() < 1e-6);
        }
    }

    #[test]
    fn a_full_borrow_with_slow_focus_reads_takes_10_s() {
        let mut script = watched();
        script.focus_read = ms(3);
        assert_eq!(run(&mut script, MAX_BORROW_KEYS, Mode::Ask), Typed::All);
        assert_eq!(script.clock, BORROW_LONGEST);
        assert!(script.clock < BORROW_DEADLINE);
    }

    #[test]
    fn a_key_goes_down_every_40_ms_and_stays_down_10() {
        let mut script = watched();
        script.focus_read = ms(3);
        assert_eq!(run(&mut script, 4, Mode::Ask), Typed::All);
        assert_eq!(
            script.posts,
            vec![
                (ms(3), true),
                (ms(13), false),
                (ms(43), true),
                (ms(53), false),
                (ms(83), true),
                (ms(93), false),
                (ms(123), true),
                (ms(133), false),
            ]
        );
        assert_eq!(script.clock, BORROW_PER_KEY * 4);
    }

    #[test]
    fn a_key_that_ran_late_still_leaves_the_input_method_its_settle() {
        let mut script = watched();
        script.focus_read = ms(35);
        assert_eq!(run(&mut script, 3, Mode::Ask), Typed::All);
        assert_eq!(script.downs(), vec![ms(35), ms(90), ms(145)]);
        assert_eq!(script.clock, (ms(45) + KEY_UP_SETTLE) * 3);
    }

    #[test]
    fn a_borrow_that_runs_past_the_deadline_reports_the_time_limit() {
        let mut script = watched();
        script.focus_read = ms(60);
        assert_eq!(
            run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
            Typed::TimeLimit(150)
        );
        assert_eq!(script.posts.len(), 300);
        assert!(script.clock > BORROW_DEADLINE);
    }

    #[test]
    fn another_app_taking_focus_reports_focus_lost() {
        let mut script = watched();
        script.focus_lost_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::FocusLost(26));
        assert_eq!(script.posts.len(), 52);
    }

    #[test]
    fn a_password_field_reports_secure_input() {
        let mut script = watched();
        script.secure_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::SecureInput(26));
        assert_eq!(script.posts.len(), 52);
    }

    #[test]
    fn stop_and_yolo_revocation_report_distinct_reasons() {
        let mut script = watched();
        script.stop_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(26));
        let mut script = watched();
        script.stop_at = Some(Duration::ZERO);
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(0));
        assert!(script.posts.is_empty());

        let mut script = watched();
        script.hold = true;
        script.revoked_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Yolo), Typed::Revoked(26));
        assert_eq!(script.posts.len(), 52);
    }

    #[test]
    fn a_lock_read_live_stops_the_borrow_in_any_mode() {
        for (mode, hold) in [(Mode::Ask, false), (Mode::Auto, true), (Mode::Yolo, true)] {
            let mut script = watched();
            script.hold = hold;
            script.paused_at = Some(ms(1_010));
            assert_eq!(run(&mut script, 250, mode), Typed::Revoked(26), "{mode:?}");
            assert_eq!(script.posts.len(), 52, "{mode:?}");
        }
    }

    #[test]
    fn the_users_own_act_is_the_reason_when_several_hold() {
        let mut script = watched();
        script.user_keys = vec![ms(1_005)];
        script.focus_lost_at = Some(ms(1_010));
        script.secure_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(26));
        let mut script = watched();
        script.user_keys = vec![ms(1_005)];
        script.stop_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(26));
    }

    #[test]
    fn in_auto_a_key_the_hold_swallowed_stops_it() {
        let mut script = Script {
            watching: true,
            hold: true,
            others_post_every: Some(ms(10)),
            ..Script::default()
        };
        script.user_keys = vec![ms(202)];
        assert_eq!(run(&mut script, 250, Mode::Auto), Typed::Stopped(6));
    }

    #[test]
    fn in_yolo_it_runs_on_until_the_grace_is_over() {
        let mut script = watched();
        script.hold = true;
        script.user_keys = vec![ms(202), ms(260), ms(300)];
        assert_eq!(run(&mut script, 250, Mode::Yolo), Typed::Stopped(43));
        let mut script = watched();
        script.hold = true;
        script.user_keys = vec![ms(202)];
        assert_eq!(run(&mut script, 30, Mode::Yolo), Typed::All);
    }

    #[test]
    fn observer_outage_stops_borrow_and_never_discards_recorded_touch_or_hides_recovery() {
        // Outage with no user touch -> stops immediately at next check with ObserverLost.
        let mut script = watched();
        script.observer_dies_at = Some(ms(500));
        assert_eq!(
            run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
            Typed::ObserverLost(13)
        );
        assert_eq!(script.posts.len(), 26);

        // User touched BEFORE the outage: sequence changed, and must NOT be
        // discarded just because the observer is now down.
        let mut script = watched();
        script.user_keys = vec![ms(495)];
        script.observer_dies_at = Some(ms(500));
        assert_eq!(
            run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
            Typed::Stopped(13)
        );

        // Outage AND recovery both happen between two key checks (500..510 ms,
        // between keys at 480 ms and 520 ms), with a user key at 502 ms (inside
        // the 500 ms post's 5 ms HID slack, so HID alone cannot see it): the
        // epoch change still stops the borrow on ObserverLost rather than
        // continuing past the unobserved gap.
        let mut script = watched();
        script.observer_dies_at = Some(ms(500));
        script.observer_recovers_at = Some(ms(510));
        script.user_keys = vec![ms(502)];
        assert_eq!(
            run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
            Typed::ObserverLost(13)
        );
    }

    #[test]
    fn may_borrow_refuses_without_observer_in_every_mode() {
        for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
            let err = may_borrow_with(10, mode, false, false, false, false, 10.0).unwrap_err();
            assert_eq!(err, OBSERVER_UNAVAILABLE, "mode {mode:?}");
        }
        // With observer live, YOLO bypasses quiet; Ask/Auto enforce QUIET.
        assert!(may_borrow_with(10, Mode::Yolo, false, false, false, true, 0.0).is_ok());
        assert!(may_borrow_with(10, Mode::Ask, false, false, false, true, 0.5).is_err());
        assert!(may_borrow_with(10, Mode::Auto, false, false, false, true, 0.5).is_err());
        assert!(may_borrow_with(10, Mode::Ask, false, false, false, true, 2.5).is_ok());
    }

    #[test]
    fn auto_and_yolo_refuse_borrow_when_armed_hold_fails() {
        assert_eq!(
            start_hold_for_borrow(Mode::Yolo, |_| None),
            Err(HOLD_UNAVAILABLE.into())
        );
        assert_eq!(
            start_hold_for_borrow(Mode::Auto, |_| None),
            Err(HOLD_UNAVAILABLE.into())
        );
        assert_eq!(start_hold_for_borrow(Mode::Yolo, |_| Some(7)), Ok(Some(7)));
        assert_eq!(start_hold_for_borrow(Mode::Ask, |_| None), Ok(None));
    }

    #[test]
    fn handback_confirms_window_and_global_focus_and_drops_keys_otherwise() {
        let target = WindowTarget {
            pid: 500,
            window_id: 20,
        };
        let saved = SavedFront {
            pid: Some(500),
            window: Some(10),
            main: Some(10),
        };

        // Case 1: same PID, distinct user window restored and globally focused -> confirmed = true.
        let mut restored_windows = false;
        let mut finish_arg = None;
        let ok = complete_handback_with(
            saved,
            target,
            true,
            |front, _, _| {
                assert_eq!(front, 500);
                restored_windows = true;
            },
            |_| {},
            |front, want| {
                assert_eq!((front, want), (500, Some(10)));
            },
            || {},
            || {},
            |_| (Some(500), Some(500), Some(10)),
            |confirmed| {
                finish_arg = Some(confirmed);
                confirmed
            },
        );
        assert!(restored_windows);
        assert!(ok);
        assert_eq!(finish_arg, Some(true));

        // Case 2: same PID, agent window 20 stayed focused -> confirmed = false
        // so `armed_hold::finish_id` drops held key downs instead of replaying
        // into the agent's window.
        let mut finish_arg = None;
        let ok = complete_handback_with(
            saved,
            target,
            true,
            |_, _, _| {},
            |_| {},
            |_, _| {},
            || {},
            || {},
            |_| (Some(500), Some(500), Some(20)),
            |confirmed| {
                finish_arg = Some(confirmed);
                confirmed
            },
        );
        assert!(!ok);
        assert_eq!(finish_arg, Some(false));

        // Case 3: Spotlight / non-activating panel (pid 999) owns global
        // keyboard focus while saved app (pid 100) still reads frontmost and
        // focused window 1 -> must NOT confirm replay.
        let mut finish_arg = None;
        let ok = complete_handback_with(
            SavedFront {
                pid: Some(100),
                window: Some(1),
                main: Some(1),
            },
            target,
            true,
            |_, _, _| {},
            |_| {},
            |_, _| {},
            || {},
            || {},
            |_| (Some(100), Some(999), Some(1)),
            |confirmed| {
                finish_arg = Some(confirmed);
                confirmed
            },
        );
        assert!(!ok);
        assert_eq!(finish_arg, Some(false));

        // Case 4: same PID, saved window unknown -> confirmed = false.
        let mut finish_arg = None;
        let ok = complete_handback_with(
            SavedFront {
                pid: Some(500),
                window: None,
                main: None,
            },
            target,
            true,
            |_, _, _| {},
            |_| {},
            |_, _| {},
            || {},
            || {},
            |_| (Some(500), Some(500), Some(20)),
            |confirmed| {
                finish_arg = Some(confirmed);
                confirmed
            },
        );
        assert!(!ok);
        assert_eq!(finish_arg, Some(false));

        // Case 5: different PID, front app failed to return -> confirmed = false.
        let mut finish_arg = None;
        let ok = complete_handback_with(
            SavedFront {
                pid: Some(100),
                window: Some(1),
                main: Some(1),
            },
            target,
            true,
            |_, _, _| {},
            |_| {},
            |_, _| {},
            || {},
            || {},
            |_| (Some(500), Some(500), Some(20)),
            |confirmed| {
                finish_arg = Some(confirmed);
                confirmed
            },
        );
        assert!(!ok);
        assert_eq!(finish_arg, Some(false));

        // Case 6: initial confirmation succeeded, then mid-drain focus loss
        // caused `finish_hold` to drop keys and return false -> overall false.
        let ok = complete_handback_with(
            saved,
            target,
            true,
            |_, _, _| {},
            |_| {},
            |_, _| {},
            || {},
            || {},
            |_| (Some(500), Some(500), Some(10)),
            |confirmed| {
                assert!(confirmed);
                false
            },
        );
        assert!(!ok);
    }

    #[test]
    fn user_touch_arriving_during_observer_token_check_stops_next_key() {
        struct RaceDesk {
            token: ObserverToken,
            seq: u64,
            posts: usize,
        }
        impl Desk for RaceDesk {
            fn now(&mut self) -> Duration {
                Duration::ZERO
            }
            fn stop_pressed(&mut self) -> bool {
                false
            }
            fn revoked(&mut self) -> bool {
                false
            }
            fn mode_changed(&mut self) -> bool {
                false
            }
            fn grace_over(&mut self) -> bool {
                false
            }
            fn holding(&mut self) -> bool {
                false
            }
            fn hold_active(&mut self) -> bool {
                true
            }
            fn observer_token(&mut self) -> Option<ObserverToken> {
                // Simulate a physical user keystroke recorded by the observer
                // while the live tap-health IPC inside `observer_token()` runs.
                self.seq += 1;
                Some(self.token)
            }
            fn user_input_seq(&mut self) -> u64 {
                self.seq
            }
            fn untapped_hid_counter(&mut self) -> u64 {
                0
            }
            fn focused(&mut self) -> bool {
                true
            }
            fn secure_input(&mut self) -> bool {
                false
            }
            fn post(&mut self, _: &KeyChord, _: bool) {
                self.posts += 1;
            }
            fn sleep(&mut self, _: Duration) {}
        }
        let token = ObserverToken::for_test(1);
        let watch = Watch {
            yolo: false,
            hold_id: None,
            started_token: token,
            started_seq: 0,
            started_untapped: 0,
        };
        let mut desk = RaceDesk {
            token,
            seq: 0,
            posts: 0,
        };
        let keys = keys(1);
        assert_eq!(send_keys(&mut desk, &keys, watch), Typed::Stopped(0));
        assert_eq!(desk.posts, 0);
    }

    #[test]
    fn focus_wait_reports_stop_or_revocation_and_retries_window_before_timeout() {
        for reason in [
            BorrowStop::Halted,
            BorrowStop::Revoked,
            BorrowStop::ModeChanged,
        ] {
            let ticks = std::cell::Cell::new(0u64);
            let got = wait_for_focus_with(
                || false,
                || {},
                || (ticks.get() >= 2).then_some(SetupStop::Reason(reason)),
                |_| ticks.set(ticks.get() + 1),
                || Duration::from_millis(ticks.get() * 20),
            );
            assert_eq!(got, FocusWait::Stopped(reason));
        }

        // Retries window focus and succeeds once target window focuses.
        let retries = std::cell::Cell::new(0u64);
        let got = wait_for_focus_with(
            || retries.get() >= 2,
            || retries.set(retries.get() + 1),
            || None,
            |_| {},
            || Duration::from_millis(retries.get() * 20),
        );
        assert_eq!(got, FocusWait::Focused);
        assert_eq!(retries.get(), 2);

        // Without stop, times out after 1 s.
        let ticks = std::cell::Cell::new(0u64);
        let got = wait_for_focus_with(
            || false,
            || {},
            || None,
            |_| ticks.set(ticks.get() + 1),
            || Duration::from_millis(ticks.get() * 250),
        );
        assert_eq!(got, FocusWait::TimedOut);
        assert_eq!(unconfirmed_handback_suffix(true), "");
        assert!(unconfirmed_handback_suffix(false).contains("couldn't be confirmed"));
    }

    #[test]
    fn focus_switch_during_window_ipc_fails_target_and_handback_checks() {
        // Target check: global app matches before per-app window IPC, then
        // another app/panel steals global focus during the window query.
        let global_owner = std::cell::Cell::new(Some(500));
        let ok = target_focused_with(
            || global_owner.get(),
            || {
                global_owner.set(Some(999)); // Spotlight/other app steals focus during IPC
                Some(20) // stale per-app AXFocusedWindow still reports target window
            },
            500,
            20,
        );
        assert!(
            !ok,
            "target_focused_with must re-check global focus after per-app window IPC"
        );

        // Fast-fail when global focus is already elsewhere: window IPC is not called.
        let mut window_queried = false;
        let ok = target_focused_with(
            || Some(999),
            || {
                window_queried = true;
                Some(20)
            },
            500,
            20,
        );
        assert!(!ok);
        assert!(!window_queried);

        // Hand-back confirmation: saved app owns focus before window IPC, then
        // a non-activating panel takes global focus during the window query
        // while saved app stays frontmost. Held keys must be dropped (confirmed=false).
        let focused_app = std::cell::Cell::new(Some(100));
        let (front_now, focused_app_now, focused_window_now) = read_handback_focus_with(
            Some(100),
            9999,
            |_| {
                focused_app.set(Some(777)); // Spotlight takes keyboard focus mid-query
                Some(10)
            },
            || Some(100), // saved app still reads frontmost
            || focused_app.get(),
        );
        assert!(!handback_confirmed(
            Some(100),
            Some(10),
            500,
            20,
            front_now,
            focused_app_now,
            focused_window_now,
        ));

        // Stable saved app + window confirms hand-back.
        let (front_now, focused_app_now, focused_window_now) =
            read_handback_focus_with(Some(100), 9999, |_| Some(10), || Some(100), || Some(100));
        assert!(handback_confirmed(
            Some(100),
            Some(10),
            500,
            20,
            front_now,
            focused_app_now,
            focused_window_now,
        ));
    }

    #[test]
    fn handback_wait_keeps_waiting_until_frontmost_pid_catches_up_to_ax_focus() {
        let saved = SavedFront {
            pid: Some(100),
            window: Some(10),
            main: Some(10),
        };
        let target = WindowTarget {
            pid: 500,
            window_id: 20,
        };
        let polls = std::cell::Cell::new(0u64);
        let ready = wait_for_handback_with(
            saved,
            target,
            || {
                let n = polls.get();
                polls.set(n + 1);
                if n < 3 {
                    // AX focus (100, window 10) already returned, but frontmost_pid
                    // still reports target (500): wait must NOT exit early!
                    (Some(500), Some(100), Some(10))
                } else {
                    (Some(100), Some(100), Some(10))
                }
            },
            || {},
            |_| {},
            || Duration::from_millis(polls.get() * 20),
        );
        assert!(ready);
        assert_eq!(polls.get(), 4);
    }

    #[test]
    fn bounded_handback_check_cuts_off_hung_ax_query_at_remaining_budget() {
        // Fast check returns its result cleanly; past deadline fails immediately.
        let mut fast = BoundedCheck::new(|| true);
        assert!(fast.run_until(Instant::now() + Duration::from_millis(200)));
        assert!(!fast.run_until(Instant::now()));

        // Hung 500 ms AX check returns false within the 40 ms absolute deadline
        // (including worker thread setup) instead of holding the tap past MAX_HOLD_MS.
        let mut hung = BoundedCheck::new(|| {
            thread::sleep(Duration::from_millis(500));
            true
        });
        let started = Instant::now();
        assert!(!hung.run_until(started + Duration::from_millis(40)));
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "bounded check waited {:?}",
            started.elapsed()
        );
        // Once timed out, subsequent calls fail closed immediately without blocking.
        let t2 = Instant::now();
        assert!(!hung.run_until(t2 + Duration::from_millis(200)));
        assert!(t2.elapsed() < Duration::from_millis(20));
    }

    #[test]
    fn acquire_target_focus_runs_wake_before_exact_window_wait() {
        // Window is not key until `wake()` clicks its titlebar strip, even
        // though the app already took global focus.
        let woken = std::cell::Cell::new(false);
        let now = std::cell::Cell::new(Duration::ZERO);
        let got = acquire_target_focus_with(
            || true,
            || woken.set(true),
            || woken.get(),
            || {},
            || None,
            |d| now.set(now.get() + d),
            || now.get(),
        );
        assert_eq!(got, FocusWait::Focused);
        assert!(woken.get(), "wake must run once app owns focus");

        // If another window of the same app still holds focus after wake,
        // Phase 2 retries `make_main` and times out instead of sending keys.
        let woken = std::cell::Cell::new(false);
        let retries = std::cell::Cell::new(0u32);
        let now = std::cell::Cell::new(Duration::ZERO);
        let got = acquire_target_focus_with(
            || true,
            || woken.set(true),
            || false,
            || retries.set(retries.get() + 1),
            || None,
            |_| now.set(now.get() + Duration::from_millis(250)),
            || now.get(),
        );
        assert_eq!(got, FocusWait::TimedOut);
        assert!(woken.get());
        assert!(retries.get() > 0);

        // If the app never takes global focus, Phase 1 times out without calling wake.
        let woken = std::cell::Cell::new(false);
        let now = std::cell::Cell::new(Duration::ZERO);
        let got = acquire_target_focus_with(
            || false,
            || woken.set(true),
            || true,
            || {},
            || None,
            |_| now.set(now.get() + Duration::from_millis(250)),
            || now.get(),
        );
        assert_eq!(got, FocusWait::TimedOut);
        assert!(!woken.get());

        // Stop during wake ends immediately before Phase 2.
        let stopped = std::cell::Cell::new(false);
        let mut phase2_checked = false;
        let got = acquire_target_focus_with(
            || true,
            || stopped.set(true),
            || {
                phase2_checked = true;
                true
            },
            || {},
            || {
                stopped
                    .get()
                    .then_some(SetupStop::Reason(BorrowStop::UserTouched))
            },
            |_| {},
            || Duration::ZERO,
        );
        assert_eq!(got, FocusWait::Stopped(BorrowStop::UserTouched));
        assert!(!phase2_checked);
    }

    #[test]
    fn source_wait_reports_timeout_or_stop_instead_of_falling_through() {
        let ticks = std::cell::Cell::new(0u64);
        let got = wait_for_source_with(
            || false,
            || None,
            |_| ticks.set(ticks.get() + 1),
            || Duration::from_millis(ticks.get() * 250),
        );
        assert_eq!(got, SourceWait::TimedOut);

        let ticks = std::cell::Cell::new(0u64);
        let got = wait_for_source_with(
            || false,
            || (ticks.get() >= 1).then_some(SetupStop::Reason(BorrowStop::Halted)),
            |_| ticks.set(ticks.get() + 1),
            || Duration::from_millis(ticks.get() * 20),
        );
        assert_eq!(got, SourceWait::Stopped(BorrowStop::Halted));

        assert_eq!(
            wait_for_source_with(|| true, || None, |_| {}, || Duration::ZERO),
            SourceWait::Ready
        );
    }

    #[test]
    fn each_stop_keeps_its_count_of_keys_sent() {
        assert_eq!(Typed::All.sent(9), 9);
        for (why, typed) in [
            (BorrowStop::Halted, Typed::Halted(4)),
            (BorrowStop::Revoked, Typed::Revoked(4)),
            (BorrowStop::ModeChanged, Typed::ModeChanged(4)),
            (BorrowStop::UserTouched, Typed::Stopped(4)),
            (BorrowStop::ObserverLost, Typed::ObserverLost(4)),
            (BorrowStop::HoldLost, Typed::HoldLost(4)),
            (BorrowStop::TimeLimit, Typed::TimeLimit(4)),
            (BorrowStop::FocusLost, Typed::FocusLost(4)),
            (BorrowStop::SecureInput, Typed::SecureInput(4)),
        ] {
            assert_eq!(Typed::stopped(why, 4), typed);
            assert_eq!(typed.sent(9), 4);
        }
    }

    #[test]
    fn may_borrow_refuses_more_than_250_keys() {
        let refused = may_borrow(MAX_BORROW_KEYS + 1, Mode::Ask).unwrap_err();
        assert_eq!(
            refused,
            "at most 250 keys go through the input method in one call; split the text"
        );
    }

    #[test]
    fn stop_during_prepare_post_halts_before_posting_key_down() {
        struct StopInPrepare {
            stopped: bool,
            posted: usize,
        }
        impl Desk for StopInPrepare {
            fn now(&mut self) -> Duration {
                Duration::ZERO
            }
            fn stop_pressed(&mut self) -> bool {
                self.stopped
            }
            fn revoked(&mut self) -> bool {
                false
            }
            fn mode_changed(&mut self) -> bool {
                false
            }
            fn grace_over(&mut self) -> bool {
                false
            }
            fn holding(&mut self) -> bool {
                false
            }
            fn hold_active(&mut self) -> bool {
                true
            }
            fn observer_token(&mut self) -> Option<ObserverToken> {
                Some(ObserverToken::for_test(1))
            }
            fn user_input_seq(&mut self) -> u64 {
                0
            }
            fn untapped_hid_counter(&mut self) -> u64 {
                0
            }
            fn focused(&mut self) -> bool {
                true
            }
            fn secure_input(&mut self) -> bool {
                false
            }
            fn prepare_post(&mut self) -> f64 {
                self.stopped = true;
                0.0
            }
            fn post(&mut self, _chord: &KeyChord, _down: bool) {
                self.posted += 1;
            }
            fn sleep(&mut self, _time: Duration) {}
        }
        let mut desk = StopInPrepare {
            stopped: false,
            posted: 0,
        };
        let keys = vec![KeyChord {
            code: 0,
            modifiers: Default::default(),
        }];
        let watch = Watch {
            yolo: false,
            hold_id: None,
            started_token: ObserverToken::for_test(1),
            started_seq: 0,
            started_untapped: 0,
        };
        assert_eq!(send_keys(&mut desk, &keys, watch), Typed::Halted(0));
        assert_eq!(
            desk.posted, 0,
            "Stop during prepare_post must post zero keys"
        );
    }

    #[test]
    fn takeover_and_atomic_hold_loss_stop_before_posting_key_down() {
        struct AtomicHoldDesk {
            cancelled: bool,
            hold_status: (bool, bool, bool),
            posted: usize,
        }
        impl Desk for AtomicHoldDesk {
            fn now(&mut self) -> Duration {
                Duration::ZERO
            }
            fn cancelled(&mut self) -> bool {
                self.cancelled
            }
            fn stop_pressed(&mut self) -> bool {
                false
            }
            fn revoked(&mut self) -> bool {
                false
            }
            fn mode_changed(&mut self) -> bool {
                false
            }
            fn grace_over(&mut self) -> bool {
                self.hold_status.1
            }
            fn holding(&mut self) -> bool {
                self.hold_status.2
            }
            fn hold_active(&mut self) -> bool {
                self.hold_status.0
            }
            fn hold_status(&mut self) -> (bool, bool, bool) {
                self.hold_status
            }
            fn observer_token(&mut self) -> Option<ObserverToken> {
                Some(ObserverToken::for_test(1))
            }
            fn user_input_seq(&mut self) -> u64 {
                0
            }
            fn untapped_hid_counter(&mut self) -> u64 {
                0
            }
            fn focused(&mut self) -> bool {
                true
            }
            fn secure_input(&mut self) -> bool {
                false
            }
            fn post(&mut self, _chord: &KeyChord, _down: bool) {
                self.posted += 1;
            }
            fn sleep(&mut self, _time: Duration) {}
        }
        let keys = vec![KeyChord {
            code: 0,
            modifiers: Default::default(),
        }];
        let yolo_watch = Watch {
            yolo: true,
            hold_id: Some(7),
            started_token: ObserverToken::for_test(1),
            started_seq: 0,
            started_untapped: 0,
        };
        // Failed tap with zero user events returns `(false, false, false)` ->
        // YOLO reports HoldLost, NOT UserTouched, and posts zero keys.
        let mut desk = AtomicHoldDesk {
            cancelled: false,
            hold_status: (false, false, false),
            posted: 0,
        };
        assert_eq!(send_keys(&mut desk, &keys, yolo_watch), Typed::HoldLost(0));
        assert_eq!(desk.posted, 0);

        // Takeover cancellation stops immediately with Typed::Cancelled(0).
        let mut desk = AtomicHoldDesk {
            cancelled: true,
            hold_status: (true, false, false),
            posted: 0,
        };
        assert_eq!(send_keys(&mut desk, &keys, yolo_watch), Typed::Cancelled(0));
        assert_eq!(desk.posted, 0);
        assert_eq!(Typed::Cancelled(3).sent(9), 3);
    }

    #[test]
    fn emergency_handback_rechecks_same_pid_window_inside_guard_and_respects_takeover() {
        let saved = SavedFront {
            pid: Some(500),
            window: Some(10),
            main: Some(10),
        };
        let target = WindowTarget {
            pid: 500,
            window_id: 20,
        };
        // Same-PID user switches from agent window (20) to user window (30)
        // while `give_front_if` acquires its lock -> guard rejects `give_front`.
        let focused = std::cell::Cell::new(Some(20u32));
        let mut gave_front = false;
        emergency_handback_with(
            500,
            saved,
            target,
            &|| false,
            || Some(500),
            |_| focused.get(),
            |_pid, _win, allowed| {
                // User switches window during lock wait BEFORE `allowed()` runs!
                focused.set(Some(30));
                if allowed() {
                    gave_front = true;
                    true
                } else {
                    false
                }
            },
            |_, _| panic!("same-PID handback should not call activate_if"),
        );
        assert!(
            !gave_front,
            "same-PID window switch before give_front_if guard must abort emergency handback"
        );

        // Different-PID saved app (including Agent Screen) activates when
        // target is still frontmost, unless Takeover cancelled the borrow.
        let mut activated = Vec::new();
        let saved_other = SavedFront {
            pid: Some(999),
            window: None,
            main: None,
        };
        emergency_handback_with(
            999,
            saved_other,
            target,
            &|| false,
            || Some(500),
            |_| Some(20),
            |_, _, _| false,
            |pid, allowed| {
                if allowed() {
                    activated.push(pid);
                    true
                } else {
                    false
                }
            },
        );
        assert_eq!(activated, vec![999]);

        let mut activated_on_takeover = false;
        emergency_handback_with(
            999,
            saved_other,
            target,
            &|| true,
            || Some(500),
            |_| Some(20),
            |_, _, _| false,
            |_, allowed| {
                if allowed() {
                    activated_on_takeover = true;
                }
                false
            },
        );
        assert!(!activated_on_takeover);
    }

    #[test]
    fn source_switch_checks_permission_after_snapshot_and_reports_tis_failures() {
        let order = std::cell::RefCell::new(Vec::new());
        let cancelled = switch_source_with(
            Some("com.apple.inputmethod.SCIM.ITABC".into()),
            || {
                order.borrow_mut().push("read");
                Some(("prev", "com.apple.keylayout.ABC".to_string()))
            },
            || {
                order.borrow_mut().push("allowed");
                false
            },
            || {
                order.borrow_mut().push("select");
                0
            },
        );
        assert_eq!(*order.borrow(), vec!["read", "allowed"]);
        assert_eq!(cancelled, Err(Ok(())));

        let failed = switch_source_with(
            Some("com.apple.inputmethod.SCIM.ITABC".into()),
            || Some(("prev", "com.apple.keylayout.ABC".to_string())),
            || true,
            || -50,
        );
        assert!(
            matches!(failed, Err(Err(_))),
            "non-zero TISSelectInputSource must fail instead of returning Unchanged"
        );

        let missing = switch_source_with::<&str>(
            Some("com.apple.inputmethod.SCIM.ITABC".into()),
            || None,
            || true,
            || 0,
        );
        assert!(matches!(missing, Err(Err(_))));

        // Unreadable / empty TIS source IDs (e.g. null kTISPropertyInputSourceID)
        // must fail explicitly rather than switching with an incomplete snapshot
        // or silently skipping restoration.
        let empty_current = switch_source_with(
            Some("com.apple.inputmethod.SCIM.ITABC".into()),
            || Some(("prev", String::new())),
            || true,
            || panic!("must not select when current source id is unreadable"),
        );
        assert!(matches!(empty_current, Err(Err(_))));
        let missing_wanted = switch_source_with(
            None,
            || Some(("prev", "com.apple.keylayout.ABC".to_string())),
            || true,
            || panic!("must not select when wanted source id is unreadable"),
        );
        assert!(matches!(missing_wanted, Err(Err(_))));
        assert!(
            restore_source_with(
                "com.apple.inputmethod.SCIM.ITABC",
                || Some(String::new()),
                || 0,
            )
            .is_err(),
            "restore_source_with must report unreadable/empty current source id"
        );
        assert!(
            restore_source_with("com.apple.inputmethod.SCIM.ITABC", || None, || 0).is_err(),
            "restore_source_with must report null current source"
        );

        assert!(
            restore_source_with(
                "com.apple.inputmethod.SCIM.ITABC",
                || Some("com.apple.inputmethod.SCIM.ITABC".into()),
                || -50,
            )
            .is_err(),
            "restore_source_with must surface non-zero TISSelectInputSource errors"
        );
        assert!(
            restore_source_with(
                "com.apple.inputmethod.SCIM.ITABC",
                || Some("com.apple.keylayout.US".into()),
                || panic!("must not overwrite user-selected input source"),
            )
            .is_ok()
        );
    }

    #[test]
    fn setup_and_wake_stop_check_enforces_borrow_time_limit() {
        let mut desk = Script {
            watching: true,
            ..Script::default()
        };
        let watch = desk.watch(Mode::Ask);
        assert_eq!(check_setup_stop(&mut desk, watch), None);
        desk.clock = BORROW_DEADLINE;
        assert_eq!(check_setup_stop(&mut desk, watch), None);
        desk.clock = BORROW_DEADLINE + Duration::from_millis(1);
        assert_eq!(
            check_setup_stop(&mut desk, watch),
            Some(BorrowStop::TimeLimit),
            "delayed setup/wake past borrow deadline must stop"
        );
    }
}
