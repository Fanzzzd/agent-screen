//! The Input Queue's executor (ADR 0013): one complete drag, click or
//! menu item with the user's own pointer, during an Input Grant the user
//! allowed. Events go to the HID system, so the pointer really moves and
//! the session's button really reads down, as Chromium needs. Each event
//! carries `TAG`, which tells it from the user's own input: while armed,
//! any untagged mouse or key event is the user taking control back.

mod buttons;
mod direct;
mod gestures;
mod menu;
mod observer;
mod restore;
pub(crate) use menu::pick_menu_item;
pub(crate) use observer::{
    ObserverToken, cached_observer_tapped_idle, debug_down, debug_is_down, debug_observer_timeout,
    note_user_input, note_user_touch, observer_enabled, observer_tapped_idle, observer_token,
    recover_observer, user_event_at, user_input_seq, watch, watching,
};
pub(crate) use observer::{check_tap_health, last_seen_idle, tap_checks, tidy_tapped_idle};

pub(crate) use buttons::{
    clear_held_user_buttons, held_user_buttons, replayed_user_buttons, user_button_down,
    user_buttons_event,
};
#[cfg(test)]
pub(crate) use observer::{noted_here, observer_user_idle, user_event};

#[cfg(test)]
pub(crate) use buttons::user_buttons;
pub(crate) use direct::{
    direct_click, direct_drag, direct_hold_key, direct_key, direct_move, direct_scroll, direct_type,
};
pub(crate) use gestures::{click_at, drag};
pub(crate) use restore::{
    Saved, come_forward, cursor_location, debug_forward, restore, restore_by_mode, save,
    still_front,
};

#[cfg(test)]
mod tests;

use self::buttons::buttons;
use self::observer::{ARMED, TOUCHED};
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton,
};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

/// Keyboard Borrow and a real-input loan use the same session input and
/// cannot overlap, even if their target processes differ.
pub(crate) static SESSION_INPUT: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// "ASQ!" in the event's source user data.
pub(crate) const TAG: i64 = 0x4153_5121;

/// Whether `EventSourceUserData` marks an event Agent Screen itself posted
/// or replayed (`real_input::TAG`, `key_hold::TAG`, `armed_hold::TAG`, or
/// the move Viewer Passthrough posts to put the cursor back,
/// `passthrough::MOVE_TAG`). The press Passthrough reposts for the user
/// carries its own tag, not one of these: it is the user's input.
pub(crate) fn is_agent_screen_tag(mark: i64) -> bool {
    mark == TAG
        || super::key_hold::is_replay(mark)
        || mark == super::armed_hold::TAG
        || mark == super::passthrough::MOVE_TAG
}

/// The app a loan is pressing in, 0 for none. The guard that gives the
/// front back to the user's app and the reminder leave it alone.
static HOLDING: AtomicI32 = AtomicI32::new(0);

/// Whether a YOLO loan currently holds the mouse detached from the cursor.
static DETACHED: AtomicBool = AtomicBool::new(false);

/// Serializes pointer-ownership transitions (arming a grant, holding a loan,
/// detaching the mouse for YOLO) against cursor-guard pull-backs so the guard
/// can never warp an active loan's cursor or reattach a YOLO loan's mouse.
static POINTER_OWNERSHIP: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWarpMouseCursorPosition(point: CGPoint) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    fn CGEventSourceButtonState(state: CGEventSourceStateID, button: u32) -> bool;
    fn CGEventSourceFlagsState(state: CGEventSourceStateID) -> CGEventFlags;
}

/// Watch for the user's own input from now on, or stop. Either clears a
/// touch from an earlier grant.
pub(crate) fn arm(on: bool) {
    let turn = pointer_turn();
    arm_locked(&turn, on);
}

/// The background focus query can take long enough for the pointer to
/// move. Sample the visible cursor again at the actual mode handoff.
pub(crate) fn arm_by_mode(mut saved: Saved) -> Saved {
    let turn = pointer_turn();
    saved.pointer = super::passthrough::user_pointer(|| cursor_location().unwrap_or(saved.pointer));
    arm_locked(&turn, true);
    saved
}

fn arm_locked(turn: &PointerTurn, on: bool) {
    if on {
        // The grant takes the pointer: the user's leaves the display
        // first, in the same turn, so Passthrough can't enter between
        // (ADR 0029).
        super::passthrough::grant_starts(turn);
    }
    TOUCHED.store(false, Ordering::SeqCst);
    ARMED.store(on, Ordering::SeqCst);
}

pub(crate) fn armed() -> bool {
    ARMED.load(Ordering::SeqCst)
}

/// The user touched the mouse or keyboard while armed.
pub(crate) fn touched() -> bool {
    TOUCHED.load(Ordering::SeqCst) || !watching()
}

/// Whether the executor may move or detach the pointer now: during a grant it
/// watches, while a loan presses, or while a YOLO loan holds the mouse
/// detached.
pub(crate) fn in_use() -> bool {
    armed() || HOLDING.load(Ordering::SeqCst) != 0 || DETACHED.load(Ordering::SeqCst)
}

/// Pointer ownership, held. Viewer Passthrough (ADR 0029) checks for an
/// Input Loan and enters, and changes the mouse's association, under it;
/// arming a grant, holding a loan and detaching for YOLO end Passthrough
/// under it before they take the pointer. So no loan starts between
/// Passthrough's check and its warp.
pub(crate) struct PointerTurn {
    _held: parking_lot::MutexGuard<'static, ()>,
}

pub(crate) fn pointer_turn() -> PointerTurn {
    PointerTurn {
        _held: POINTER_OWNERSHIP.lock(),
    }
}

/// What became of Passthrough's call to attach or detach the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Associated {
    Done,
    /// WindowServer refused.
    Failed,
    /// A YOLO loan holds the mouse detached, and attaches it at its end.
    LoanHolds,
}

impl PointerTurn {
    /// An Input Loan owns the pointer: an armed grant, a loan pressing, or
    /// a YOLO loan's detached mouse.
    #[expect(
        clippy::unused_self,
        reason = "the turn proves the read happens under pointer ownership"
    )]
    pub(crate) fn loan(&self) -> bool {
        in_use()
    }

    /// Viewer Passthrough detaches the mouse from the cursor while the
    /// user's pointer is on a display through the Viewer, or attaches it
    /// again. Unlike `associate_mouse` it marks no loan, so `in_use` stays
    /// false, and it never attaches a mouse a YOLO loan holds detached.
    #[expect(
        clippy::unused_self,
        reason = "the turn proves the call happens under pointer ownership"
    )]
    pub(crate) fn associate(&self, connected: bool) -> Associated {
        if connected && DETACHED.load(Ordering::SeqCst) {
            return Associated::LoanHolds;
        }
        // SAFETY: a plain bool in; the call only attaches or detaches the cursor from the mouse, under `POINTER_OWNERSHIP`, which the turn holds.
        if unsafe { CGAssociateMouseAndMouseCursorPosition(connected) } == 0 {
            Associated::Done
        } else {
            Associated::Failed
        }
    }
}

/// Run `f` while pointer ownership cannot transition into an Input Loan
/// (armed grant, holding loan, or detached YOLO mouse). Returns `None` if an
/// Input Loan already owns the pointer.
pub(crate) fn with_cursor_guard_turn<R>(f: impl FnOnce() -> R) -> Option<R> {
    let _guard = POINTER_OWNERSHIP.lock();
    if in_use() {
        return None;
    }
    Some(f())
}

/// Non-blocking counterpart to `with_cursor_guard_turn` for the HID event tap:
/// returns `None` immediately on lock contention or while an Input Loan owns
/// the pointer.
pub(crate) fn try_cursor_guard_turn<R>(f: impl FnOnce() -> R) -> Option<R> {
    let _guard = POINTER_OWNERSHIP.try_lock()?;
    if in_use() {
        return None;
    }
    Some(f())
}

pub(crate) fn holding(pid: i32) -> bool {
    pid != 0 && HOLDING.load(Ordering::SeqCst) == pid
}

/// An event this module posted.
pub(crate) fn is_ours(event: &NSEvent) -> bool {
    event.CGEvent().is_some_and(|e| {
        CGEvent::integer_value_field(Some(&e), CGEventField::EventSourceUserData) == TAG
    })
}

/// Detach the mouse from the cursor for a YOLO loan, so the user's hand
/// can't bend a drag's path, or attach it again (ADR 0025). Whether
/// WindowServer took it.
pub(crate) fn associate_mouse(connected: bool) -> bool {
    let turn = pointer_turn();
    if !connected {
        super::passthrough::grant_starts(&turn);
    }
    // SAFETY: a plain bool in; the call only attaches or detaches the cursor from the mouse, under `POINTER_OWNERSHIP`.
    let ok = unsafe { CGAssociateMouseAndMouseCursorPosition(connected) == 0 };
    if ok {
        DETACHED.store(!connected, Ordering::SeqCst);
    } else if connected {
        DETACHED.store(false, Ordering::SeqCst);
    }
    ok
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Done,
    /// Nothing was pressed.
    Refused(&'static str),
    /// Stopped partway; the button the loan pressed was let go.
    Stopped(&'static str),
}

impl Outcome {
    fn fail(started: bool, why: &'static str) -> Self {
        if started {
            Self::Stopped(why)
        } else {
            Self::Refused(why)
        }
    }

    fn interrupted(started: bool) -> Self {
        Self::fail(
            started,
            if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            },
        )
    }
}

fn begin_session() -> Result<
    (
        parking_lot::MutexGuard<'static, ()>,
        CFRetained<CGEventSource>,
    ),
    Outcome,
> {
    let Some(session) = SESSION_INPUT.try_lock() else {
        return Err(Outcome::Refused(
            "another operation holds the session's keyboard or pointer",
        ));
    };
    if let Some(why) = inputs_busy() {
        return Err(Outcome::Refused(why));
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Err(Outcome::Refused(
            "the input event source could not be created",
        ));
    };
    Ok((session, source))
}

fn begin_poster(
    flags: CGEventFlags,
) -> Result<(parking_lot::MutexGuard<'static, ()>, Poster), Outcome> {
    let (session, source) = begin_session()?;
    Ok((
        session,
        Poster {
            source: Some(source),
            flags,
        },
    ))
}

struct Poster {
    source: Option<CFRetained<CGEventSource>>,
    flags: CGEventFlags,
}

impl Poster {
    fn event(&self, kind: CGEventType, at: (f64, f64)) -> Option<CFRetained<CGEvent>> {
        self.mouse(kind, at, CGMouseButton::Left, 1)
    }

    /// A mouse event of `button`; a press or release carries click state
    /// `state`, 2 for the second press of a double click.
    fn mouse(
        &self,
        kind: CGEventType,
        at: (f64, f64),
        button: CGMouseButton,
        state: i64,
    ) -> Option<CFRetained<CGEvent>> {
        let event = CGEvent::new_mouse_event(
            self.source.as_deref(),
            kind,
            CGPoint::new(at.0, at.1),
            button,
        )?;
        CGEvent::set_flags(Some(&event), self.flags);
        CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
        if matches!(
            kind,
            CGEventType::LeftMouseDown
                | CGEventType::LeftMouseUp
                | CGEventType::RightMouseDown
                | CGEventType::RightMouseUp
                | CGEventType::OtherMouseDown
                | CGEventType::OtherMouseUp
        ) {
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::MouseEventClickState,
                state,
            );
        }
        Some(event)
    }

    fn post(&self, kind: CGEventType, at: (f64, f64)) -> bool {
        Self::send(self.event(kind, at))
    }

    fn send(event: Option<CFRetained<CGEvent>>) -> bool {
        let Some(event) = event else {
            return false;
        };
        super::ime::note_posted();
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        true
    }
}

/// Allocate the release before pressing, and keep it armed through unwinds.
/// A physical button the user just pressed is theirs to release. Always posts
/// at the last verified `self.at` (never at an unverified live cursor that
/// may have moved over a Protected App).
struct Release {
    event: CFRetained<CGEvent>,
    at: (f64, f64),
    pressed: bool,
    /// The button's bit in `USER_DOWN`.
    button: u8,
}

impl Drop for Release {
    fn drop(&mut self) {
        if self.pressed && buttons().should_release_synthetic(self.button) {
            CGEvent::set_location(Some(&self.event), CGPoint::new(self.at.0, self.at.1));
            super::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.event));
        }
    }
}

/// While a loan works in an app: the guard that gives the front back to
/// the user's app, and the one that keeps the cursor off Agent Displays,
/// leave it alone until this drops.
struct Holding;

impl Holding {
    fn new(pid: i32) -> Self {
        let turn = pointer_turn();
        super::passthrough::grant_starts(&turn);
        HOLDING.store(pid, Ordering::SeqCst);
        Self
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        let _guard = POINTER_OWNERSHIP.lock();
        HOLDING.store(0, Ordering::SeqCst);
    }
}

fn secure_blocked() -> bool {
    !crate::autonomy::unrestricted() && super::ime::secure_input()
}

/// Input the user holds, or secure input: a loan may not start.
fn inputs_busy() -> Option<&'static str> {
    if secure_blocked() {
        return Some("secure input is on, as for a password field");
    }
    let held = user_button_down()
        || (0..3).any(|button| {
            // SAFETY: plain enum and integer arguments; the call only reads the session's button state.
            unsafe { CGEventSourceButtonState(CGEventSourceStateID::CombinedSessionState, button) }
        })
        // SAFETY: a plain enum argument; the call only reads the session's modifier flags.
        || unsafe { CGEventSourceFlagsState(CGEventSourceStateID::CombinedSessionState) }.0
            & (CGEventFlags::MaskShift
                | CGEventFlags::MaskControl
                | CGEventFlags::MaskAlternate
                | CGEventFlags::MaskCommand)
                .0
            != 0;
    held.then_some("a mouse button or modifier is already held")
}

/// The pace of a drag with the user's pointer, after its window came
/// forward. The pointer rests on the press point for a frame, so the app
/// there sees it arrive before the press.
const HOVER: Duration = Duration::from_millis(16);

/// The button stays down this long before the first move: apps that read
/// the session's button state, as Chromium does, see it held.
const PRESS_HOLD: Duration = Duration::from_millis(30);

/// Between two moves: about two moves per frame, which the app coalesces.
const STEP_GAP: Duration = Duration::from_millis(8);

/// After the release, before the loan ends and anything else may move the
/// front app, so the drop reaches its window first.
const AFTER_RELEASE: Duration = Duration::from_millis(40);

/// How long a drag between windows waits, once past the drag threshold,
/// for the source to start its system drag session. The session follows
/// the real pointer, so moves made before it starts carry nothing.
const SESSION_WAIT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DragPhase {
    Start,
    Step,
    Release,
}

fn press_escape(poster: &Poster, src_pid: i32, can_escape: &impl Fn() -> bool) {
    let may_press = || {
        !touched()
            && !secure_blocked()
            && can_escape()
            && crate::mac::app::frontmost_pid() == Some(src_pid)
            && crate::mac::input::server_front() == src_pid
    };
    if !may_press() {
        return;
    }
    let esc_down = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, true);
    let esc_up = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, false);
    if let (Some(esc_down), Some(esc_up)) = (esc_down, esc_up)
        && may_press()
    {
        for esc in [&esc_down, &esc_up] {
            CGEvent::set_integer_value_field(Some(esc), CGEventField::EventSourceUserData, TAG);
            crate::mac::ime::note_posted();
            CGEvent::post_to_pid(src_pid, Some(esc));
        }
    }
}

fn step_count(distance: f64, per_step: f64, min: u32, max: u32) -> u32 {
    let raw = (distance / per_step).ceil();
    if raw.is_nan() {
        return min;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to min..=max, both of which fit, just before the cast"
    )]
    let steps = raw.clamp(f64::from(min), f64::from(max)) as u32;
    steps
}
