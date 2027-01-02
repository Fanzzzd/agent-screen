//! Input for windows on an Agent Display, from the Viewer or an Agent
//! Session. Events go straight to the owning process through SkyLight, so
//! the real cursor stays where the user left it and the user's frontmost app
//! keeps its place in the window stack (ADR 0001).
//!
//! Each display has one worker thread. The focus handshake needs short
//! sleeps, and window list lookups stay off the main thread.

mod activation;
mod agent_keys;
mod agent_pointer;
mod click_target;
mod drag;
mod drag_keys;
mod drag_session;
mod focus;
mod forwarder;
mod hand_back;
mod held_chord;
mod hover;
mod keyboard;
mod mouse;
mod order_click;
mod popup_keys;
mod probe;
mod readback;
mod routing;
mod stamping;
mod worker;
pub(crate) use agent_pointer::{AgentClickRoute, Moved, PrepareError};
pub(crate) use click_target::{
    host_at, other_app_at, real_click_at, real_click_hit_pid, real_drag_window_at,
    remote_panel_pid_at, window_at, window_in,
};
pub(crate) use drag::DragSight;
pub(crate) use drag_session::{Carried, Dragged};
pub(crate) use forwarder::{Forwarder, RunStop};
pub(crate) use hover::note_regions;
pub(crate) use probe::lookup_ms;
pub(crate) use routing::{
    aimed_press_reaches, click_check_at, foreign_window_at, hosted_panel_host_ids, note_reordered,
    press_hit_at, reachable_listed, stacked_at, stacked_on, unmovable_hosts,
};

#[cfg(test)]
mod tests;

use self::stamping::stamp_time;
use crate::keychord::{KeyChord, Modifiers};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::shared_app::{ClickEnd, click_end};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventType, CGMouseButton};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

unsafe extern "C" {
    fn SSPostEventToPid(pid: i32, event: &CGEvent, authenticate: bool) -> bool;
    fn SSEventSetWindowLocation(event: &CGEvent, point: CGPoint) -> bool;
    fn SSEventSetIntegerField(event: &CGEvent, field: u32, value: i64) -> bool;
    fn SSFocusWithoutRaiseForHost(pid: i32, host_pid: i32, window: u32) -> bool;
    fn SSKeyForHost(pid: i32, host_pid: i32, window: u32) -> bool;
    fn SSUnfocusForHost(pid: i32, host_pid: i32, window: u32) -> bool;
    fn SSIsFrontForHost(pid: i32, host_pid: i32, window: u32) -> i32;
    fn SSFrontPid() -> i32;
    fn SSMakeSelfFront(window: u32) -> bool;
    fn SSSetFrontProcess(pid: i32, window: u32) -> bool;
    fn SSMakeKeyWindow(pid: i32, window: u32) -> bool;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" => Some(Self::Middle),
            _ => None,
        }
    }

    fn cg(self) -> CGMouseButton {
        match self {
            Self::Left => CGMouseButton::Left,
            Self::Right => CGMouseButton::Right,
            Self::Middle => CGMouseButton::Center,
        }
    }

    fn down(self) -> CGEventType {
        match self {
            Self::Left => CGEventType::LeftMouseDown,
            Self::Right => CGEventType::RightMouseDown,
            Self::Middle => CGEventType::OtherMouseDown,
        }
    }

    fn up(self) -> CGEventType {
        match self {
            Self::Left => CGEventType::LeftMouseUp,
            Self::Right => CGEventType::RightMouseUp,
            Self::Middle => CGEventType::OtherMouseUp,
        }
    }

    fn dragged(self) -> CGEventType {
        match self {
            Self::Left => CGEventType::LeftMouseDragged,
            Self::Right => CGEventType::RightMouseDragged,
            Self::Middle => CGEventType::OtherMouseDragged,
        }
    }
}

pub(crate) fn flags(m: Modifiers) -> CGEventFlags {
    let mut flags = CGEventFlags::empty();
    if m.control {
        flags |= CGEventFlags::MaskControl;
    }
    if m.shift {
        flags |= CGEventFlags::MaskShift;
    }
    if m.alt {
        flags |= CGEventFlags::MaskAlternate;
    }
    if m.command {
        flags |= CGEventFlags::MaskCommand;
    }
    if m.function {
        flags |= CGEventFlags::MaskSecondaryFn;
    }
    flags
}

/// How much of an agent's text went out.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Sent {
    All,
    /// The user took the display over partway: how many characters went in.
    Typed(usize),
    /// All the text went out, but the field shows this, without some of it.
    Dropped(String),
    /// All the text went out, but the field stopped answering accessibility
    /// before the text could be read back.
    Unverified,
    /// The target's app came to the front partway through text, where its
    /// focused window may be the user's: how many characters went in
    /// before (#110).
    Fronted(usize),
    /// macOS couldn't make the next character's key events: how many
    /// characters went in before.
    Unbuilt(usize),
    /// No window to send it to.
    Nowhere,
}

/// Keys refused because the app's focused window, which every key posted
/// to the app reaches, is off the Agent Displays (#120, #696).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refused {
    pub app: String,
    /// Classification of the focused window reported by Accessibility.
    pub window: agent_screen_model::key_window::RefusedWindow,
}

pub(crate) use agent_screen_model::typing::typed_text;

/// Whether an element's input may still go out, asked on the input thread
/// after every wait. It keeps its own reason when it says no.
pub(crate) type Admit = Box<dyn Fn() -> bool + Send>;

/// The one window, by the window that hosts it, that every press of a click
/// or drag may reach.
#[derive(Clone, Debug)]
pub(crate) struct Only {
    pub host: u32,
    /// Set once a press was held back, as it would have reached another.
    pub missed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// What came of `Forwarder::click_in`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Clicked {
    /// The window clicked; None when nothing was sent.
    pub hit: Option<WindowTarget>,
    /// A takeover stopped clicks still to go.
    pub stopped: bool,
    /// A click checked for the user's focus sent nothing: the user's
    /// window of the app of this window, the one hosting the point, had
    /// focus as it was about to go out.
    pub front_took: Option<WindowTarget>,
    /// A press was held back: the window there was no longer the element's
    /// the click is bound to, `Admit` said no, or the pop-up moved.
    pub moved: bool,
    /// A press of a click aimed at a pop-up was held back: the pop-up was
    /// no longer where it was (`open_menu::press_reaches`).
    pub closed: bool,
}

impl Clicked {
    /// How the click ended (`click_end`), once a takeover is ruled out.
    pub(crate) fn end(&self) -> ClickEnd {
        click_end(self.hit.is_some(), self.front_took.is_some(), self.moved)
    }
}

/// How far typing a closed pop-up button's item title went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PopupTyped {
    /// Every character went out.
    Typed,
    /// The user took over after this many characters.
    Stopped(usize),
    /// The button's window is no longer on the display: nothing typed.
    Gone,
    /// Its app's key window is off the Agent Displays, maybe the user's:
    /// nothing typed. `take_refused` says which.
    Refused,
    /// The button didn't become its app's focused element: nothing typed.
    Unfocused,
    /// The keys held a space, which is never typed: nothing typed.
    Spaced,
    /// Another display had the app's turn: nothing typed. `take_busy`
    /// says which.
    Busy,
    /// Another window of the app took key focus, or the button's window
    /// left the display, after this many characters.
    Interrupted(usize),
    /// Its app came to the front since the call began, where its keys may
    /// reach the user's window, or macOS couldn't say whether it had, after
    /// this many characters.
    Regate(usize),
    /// macOS couldn't make the next character's key events: stopped after
    /// this many characters.
    Unbuilt(usize),
    /// The next key would have come so long after the last that the app's
    /// search might have ended, and a space then presses the button and
    /// opens its menu: stopped after this many characters.
    Slow(usize),
}

/// Whether window `id` is on one of Agent Screen's displays: an agent's,
/// never the user's to hand focus back to.
pub(crate) fn on_agent_display(id: u32) -> bool {
    super::windows::find(id).is_some_and(|w| on_agent_display_at(w.bounds))
}

/// Whether a window with global `bounds` is on one of Agent Screen's
/// displays.
pub(crate) fn on_agent_display_at(bounds: Rect) -> bool {
    super::cg::active_displays()
        .into_iter()
        .filter(|&d| super::cg::is_agent_screen(d))
        .any(|d| super::cg::display_bounds(d).contains(bounds.mid()))
}

/// A press aimed at a pop-up found it gone: nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PopupClosed;

/// Test hook (`debugPressDelay`): how long a click aimed at a pop-up
/// waits on the input thread before its first press, in milliseconds, so a
/// script can close the pop-up between the click's first look and the
/// press. 0 is none.
static PRESS_DELAY_MS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn set_press_delay_for_tests(ms: u64) {
    PRESS_DELAY_MS.store(ms, Ordering::Relaxed);
}

/// What a `real_input` click hits on a display: either a display window
/// directly (levels 0..=8, sheets and hosted panels included) or an open
/// pop-up menu (level 101) owned by an app on that display (#205).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RealClickHit {
    pub window: WindowTarget,
    pub window_frame: Rect,
    pub menu: Option<(WindowTarget, Rect)>,
    pub ax_pid: i32,
}

/// Whether keys posted to app `pid` now stay off the user's screens: its
/// focused window, as Accessibility names it, is on an Agent Display.
/// Without a known focused window the keys may reach one of the user's,
/// as one on another Space or minimized, which the window list misses.
pub(crate) fn keys_stay_on_agent_displays(pid: i32) -> bool {
    super::ax::focused_window_id(pid).is_some_and(on_agent_display)
}

/// A key chord through the public API, for apps that need no focus
/// handshake: a running app's New Window shortcut.
pub(crate) fn post_key_to_pid(pid: i32, chord: KeyChord) {
    for down in [true, false] {
        if let Some(event) = CGEvent::new_keyboard_event(None, chord.code, down) {
            CGEvent::set_flags(Some(&event), flags(chord.modifiers));
            stamp_time(&event);
            super::ime::note_posted();
            CGEvent::post_to_pid(pid, Some(&event));
        }
    }
}

static SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVATIONS: AtomicU64 = AtomicU64::new(0);
static FRONT: AtomicI32 = AtomicI32::new(0);
static PREVIOUS: AtomicI32 = AtomicI32::new(0);

/// Read both applications and their activation count from one publication.
pub(crate) fn activation_snapshot() -> (Option<i32>, i32, u64) {
    loop {
        let seq = SEQ.load(Ordering::SeqCst);
        if seq.is_multiple_of(2) {
            let current = FRONT.load(Ordering::SeqCst);
            let previous = PREVIOUS.load(Ordering::SeqCst);
            let count = ACTIVATIONS.load(Ordering::SeqCst);
            if SEQ.load(Ordering::SeqCst) == seq {
                return ((current != 0).then_some(current), previous, count);
            }
        }
        std::hint::spin_loop();
    }
}

pub(crate) fn note_activation(front: Option<i32>) {
    let own = crate::num::own_pid();
    // Viewer presses and workspace notifications can both publish activations.
    loop {
        let seq = SEQ.load(Ordering::SeqCst);
        if seq.is_multiple_of(2)
            && SEQ
                .compare_exchange_weak(seq, seq.wrapping_add(1), Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            break;
        }
        std::hint::spin_loop();
    }
    let previous = FRONT.load(Ordering::SeqCst);
    if front == Some(own) && previous == own {
        SEQ.fetch_add(1, Ordering::SeqCst);
        return;
    }
    FRONT.store(front.unwrap_or(0), Ordering::SeqCst);
    PREVIOUS.store(previous, Ordering::SeqCst);
    let n = ACTIVATIONS.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    SEQ.fetch_add(1, Ordering::SeqCst);
    crate::mac::activation_hold::note_activation();
    tracing::debug!("input: front app changed ({n}): {front:?}");
}

/// WindowServer's front process, -1 if it can't say.
pub(crate) fn server_front() -> i32 {
    // SAFETY: takes no arguments; the native side only reads WindowServer's front process.
    unsafe { SSFrontPid() }
}

/// Ask WindowServer to make Agent Screen its front process with its window
/// number `window`, key already, as the key window: the front hold's start.
/// Nothing counts Agent Screen as the front app yet: the hold does once
/// `server_front` confirms it.
pub(crate) fn take_front(window: u32) -> bool {
    // SAFETY: a plain window number in; the native side checks SkyLight's symbols and the window before acting on it.
    unsafe { SSMakeSelfFront(window) }
}

/// Make `pid` WindowServer's front process with its window `window` key,
/// as the user's click on that window would: the front hold's hand-back.
pub(crate) fn give_front(pid: i32, window: u32) -> bool {
    give_front_if(pid, window, || true)
}

/// Like `give_front`, calling `catch::note_ours` BEFORE checking `allowed()`
/// so mutex contention never delays `SSSetFrontProcess` past a hold budget.
pub(crate) fn give_front_if(pid: i32, window: u32, allowed: impl FnOnce() -> bool) -> bool {
    super::catch::note_ours(pid);
    if !allowed() {
        return false;
    }
    // SAFETY: plain integers in; the native side checks SkyLight's symbols and the process before acting on them.
    unsafe { SSSetFrontProcess(pid, window) }
}

/// Make `window` app `pid`'s key window, as a click on it would, without
/// a click: a give-back of the front after another app activated itself
/// leaves the app front with no key window (`SSMakeKeyWindow`).
pub(crate) fn make_key_window(pid: i32, window: u32) -> bool {
    // SAFETY: plain integers in; the native side checks SkyLight's symbols and the process before posting.
    unsafe { SSMakeKeyWindow(pid, window) }
}

pub(crate) fn is_front(pid: i32) -> bool {
    FRONT.load(Ordering::Acquire) == pid
}

/// Tri-state live frontmost result for `(target, host)` from WindowServer (#696).
///
/// `Unknown` means a target/host PSN lookup, front-process query, or PSN
/// comparison failed; callers must fail closed instead of treating it as
/// background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrontState {
    Background,
    Front,
    Unknown,
}

impl FrontState {
    pub(super) const fn from_native(code: i32) -> Self {
        match code {
            0 => Self::Background,
            1 => Self::Front,
            _ => Self::Unknown,
        }
    }

    pub(super) const fn is_background(self) -> bool {
        matches!(self, Self::Background)
    }

    pub(super) const fn blocks_background(self) -> bool {
        !self.is_background()
    }
}

/// Merge the local activation cache with WindowServer's live front state.
///
/// `Unknown` always stays `Unknown` (fail closed), and a cached-front reading
/// never downgrades to `Background`.
pub(super) const fn combine_front_state(cached_front: bool, live: FrontState) -> FrontState {
    match live {
        FrontState::Unknown => FrontState::Unknown,
        FrontState::Front => FrontState::Front,
        FrontState::Background if cached_front => FrontState::Front,
        FrontState::Background => FrontState::Background,
    }
}

/// Fast local activation-cache check for whether `target` or `host` is
/// frontmost (zero WindowServer IPC; safe under the global App Turn mutex).
pub(super) fn app_or_host_front_cached(target: WindowTarget, host: WindowTarget) -> bool {
    is_front(target.pid) || (host.pid != target.pid && is_front(host.pid))
}

/// Live WindowServer PSN-first tri-state check for whether `target` or `host`
/// is frontmost (must only run outside the global App Turn mutex, #696).
/// `target`'s window is its own process's, or 0 when that isn't known.
pub(super) fn app_or_host_front_live(target: WindowTarget, host: WindowTarget) -> FrontState {
    // SAFETY: plain integers in; the native side resolves target and host PSNs
    // first, then reads WindowServer's front process and compares PSNs.
    FrontState::from_native(unsafe { SSIsFrontForHost(target.pid, host.pid, target.window_id) })
}

/// Combined activation-cache and live WindowServer frontmost state for
/// `(target, host)`, failing closed when live PSN or front queries fail (#696).
pub(super) fn app_or_host_front_state(target: WindowTarget, host: WindowTarget) -> FrontState {
    combine_front_state(
        app_or_host_front_cached(target, host),
        app_or_host_front_live(target, host),
    )
}

/// The front app as the last activation named it, without asking.
pub(crate) fn front() -> Option<i32> {
    Some(FRONT.load(Ordering::Acquire)).filter(|&pid| pid != 0)
}

/// How many app activations macOS has reported so far.
pub(crate) fn activations() -> u64 {
    ACTIVATIONS.load(Ordering::Acquire)
}
