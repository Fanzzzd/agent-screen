//! The Input Queue's executor (ADR 0013): one complete drag, click or
//! menu item with the user's own pointer, during an Input Grant the user
//! allowed. Events go to the HID system, so the pointer really moves and
//! the session's button really reads down, as Chromium needs. Each event
//! carries `TAG`, which tells it from the user's own input: while armed,
//! any untagged mouse or key event is the user taking control back.

mod abort;
mod buttons;
mod direct;
mod gestures;
mod menu;
pub(crate) mod observer;
mod portal_return;
mod restore;
pub(super) mod returning;
pub(crate) use menu::{pick_menu_item, set_menu_wait_for_tests};
pub(crate) use observer::{
    ObserverToken, UserStill, cached_observer_tapped_idle, debug_down, debug_is_down,
    debug_observer_timeout, note_user_activity, note_user_input, observer_enabled,
    observer_tapped_idle, observer_token, recover_observer, user_event_at, user_input_seq, watch,
    watching,
};
pub(crate) use observer::{check_tap_health, last_seen_idle, tap_checks, tidy_tapped_idle};
pub(crate) use portal_return::{remap_after_exit, session_pause};

pub(crate) use buttons::{
    button_down_except, button_slot_change, clear_held_user_buttons, delivered_button_down,
    delivered_buttons_mask, user_button_down, user_buttons_event,
};
pub(crate) use direct::{
    direct_click, direct_drag, direct_hold_key, direct_key, direct_move, direct_scroll, direct_type,
};
pub(crate) use gestures::{Checks, click_at, drag};
#[cfg(test)]
pub(crate) use observer::{activity_here, noted_here};
#[cfg(test)]
pub(crate) use observer::{observer_user_idle, user_event};
pub(crate) use restore::{
    Saved, come_forward, cursor_location, debug_forward, restore, restore_by_mode, save,
    still_front,
};

pub(crate) use returning::hand_back;

#[cfg(test)]
mod tests;

use self::buttons::buttons;
mod turn;
use agent_screen_model::pointer_turn::Session;
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton,
};
use std::time::Duration;
pub(crate) use turn::*;

/// "ASQ!" in the event's source user data.
pub(crate) const TAG: i64 = 0x4153_5121;

/// Whether `EventSourceUserData` marks an event Agent Screen itself posted or replayed.
pub(crate) fn is_agent_screen_tag(mark: i64) -> bool {
    super::activation_hold::is_replay(mark) || mark == TAG || super::key_hold::is_replay(mark)
}

/// An event this module posted.
pub(crate) fn is_ours(event: &NSEvent) -> bool {
    event.CGEvent().is_some_and(|e| {
        CGEvent::integer_value_field(Some(&e), CGEventField::EventSourceUserData) == TAG
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Done,
    /// Nothing was pressed.
    Refused(&'static str),
    /// Stopped after some input went out. Safety checks may suppress release.
    Stopped(&'static str),
}

impl Outcome {
    /// Why it failed, if it did, and whether any input went out.
    pub(crate) fn receipt(&self) -> (Option<&'static str>, bool) {
        match self {
            Self::Done => (None, true),
            Self::Stopped(why) => (Some(why), true),
            Self::Refused(why) => (Some(why), false),
        }
    }

    fn fail(started: bool, why: &'static str) -> Self {
        if started {
            Self::Stopped(why)
        } else {
            Self::Refused(why)
        }
    }

    fn interrupted(started: bool) -> Self {
        Self::fail(started, interruption().unwrap_or("the approval ended"))
    }
}

fn begin_session(loan: Option<i32>) -> Result<(SessionTurn, CFRetained<CGEventSource>), Outcome> {
    let Some(session) = session(Session::Input { loan }) else {
        return Err(Outcome::Refused(
            "another operation holds the session's keyboard or pointer",
        ));
    };
    if let Some(why) = wait_for_inputs_free() {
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
    loan: Option<i32>,
    flags: CGEventFlags,
    gate: super::armed_hold::LoanGate<'_>,
) -> Result<(SessionTurn, Poster<'_>), Outcome> {
    let (session, source) = begin_session(loan)?;
    Ok((
        session,
        Poster {
            source: Some(source),
            flags,
            gate,
        },
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostError {
    Create,
    Cancelled,
}

impl PostError {
    fn reason(self, create_err: &'static str) -> &'static str {
        match self {
            Self::Create => create_err,
            Self::Cancelled => "the loan was cancelled",
        }
    }

    fn outcome(self, started: bool, create_err: &'static str) -> Outcome {
        Outcome::fail(started, self.reason(create_err))
    }
}

/// Prepare pre-post idle BEFORE acquiring `armed_hold::POST_GATE`, then
/// atomically verify `gate` and post `event` so Stop/timeout can never race
/// between authorization and `CGEvent::post`.
fn post_gated_event(gate: super::armed_hold::LoanGate<'_>, event: &CGEvent) -> bool {
    post_in(event, |send| gate.post(send))
}

/// Post `event` through `gated`, one of the gate's posts.
fn post_in(event: &CGEvent, gated: impl FnOnce(&dyn Fn()) -> bool) -> bool {
    let idle = super::ime::prepare_post_idle();
    let posted = gated(&|| {
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
    });
    if posted {
        super::ime::commit_posted(idle);
    }
    posted
}

struct Poster<'a> {
    source: Option<CFRetained<CGEventSource>>,
    flags: CGEventFlags,
    gate: super::armed_hold::LoanGate<'a>,
}

impl Poster<'_> {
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

    fn post_gated(&self, kind: CGEventType, at: (f64, f64)) -> Result<(), PostError> {
        self.send_gated(self.event(kind, at))
    }

    fn send_gated(&self, event: Option<CFRetained<CGEvent>>) -> Result<(), PostError> {
        let Some(event) = event else {
            return Err(PostError::Create);
        };
        if !post_gated_event(self.gate, &event) {
            return Err(PostError::Cancelled);
        }
        Ok(())
    }
}

/// Allocate the release before pressing, and keep it armed through unwinds,
/// which post it at the last verified `self.at`, never at an unverified live
/// cursor that may have moved over a Protected App. A physical button the
/// user just pressed is theirs to release.
struct Release {
    event: CFRetained<CGEvent>,
    at: (f64, f64),
    pressed: bool,
    /// The button's bit in `USER_DOWN`.
    button: u8,
}

impl Release {
    /// Post the release at `at` through `gated`, which has the last word
    /// after everything that may block. True too when the button is the
    /// user's to release.
    fn post(&self, at: (f64, f64), gated: impl FnOnce(&dyn Fn()) -> bool) -> bool {
        let due = || buttons().should_release_synthetic(self.button);
        CGEvent::set_location(Some(&self.event), CGPoint::new(at.0, at.1));
        post_in(&self.event, |send| due() && gated(send)) || !due()
    }

    /// End a press that ran its course, while `gate` still lets the loan's
    /// input out.
    fn finish(&mut self, gate: super::armed_hold::LoanGate<'_>) -> Result<(), &'static str> {
        if !self.post(self.at, |send| gate.post(send)) {
            return Err(interruption().unwrap_or("the approval ended before the release"));
        }
        self.pressed = false;
        Ok(())
    }

    fn abort_to_source(
        &mut self,
        source: Option<i32>,
        from: (f64, f64),
        allowed: impl FnOnce() -> bool,
    ) {
        self.pressed = false;
        dispatch_abort(
            source,
            secure_blocked(),
            allowed,
            self.button,
            buttons,
            |pid| {
                CGEvent::set_location(Some(&self.event), CGPoint::new(from.0, from.1));
                CGEvent::set_integer_value_field(
                    Some(&self.event),
                    CGEventField::EventSourceUserData,
                    TAG,
                );
                super::ime::note_posted();
                CGEvent::post_to_pid(pid, Some(&self.event));
            },
        );
    }
}

fn dispatch_abort(
    source: Option<i32>,
    secure: bool,
    allowed: impl FnOnce() -> bool,
    button: u8,
    current: impl FnOnce() -> agent_screen_model::key_hold::UserButtons,
    post: impl FnOnce(i32),
) {
    if let Some(pid) = source
        && pid > 0
        && !secure
        && allowed()
        && current().should_release_synthetic(button)
    {
        post(pid);
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        if self.pressed {
            self.post(self.at, |send| {
                send();
                true
            });
        }
    }
}

fn secure_blocked() -> bool {
    !crate::autonomy::unrestricted() && super::ime::secure_input()
}

const ALREADY_HELD: &str = "a mouse button or modifier is already held";

fn wait_for_inputs_free() -> Option<&'static str> {
    let emg = super::armed_hold::emergency_seq();
    let mut why = inputs_busy()?;
    if why != ALREADY_HELD {
        return Some(why);
    }
    let deadline = std::time::Instant::now()
        + Duration::from_millis(agent_screen_model::input_lock::BUSY_WAIT_MS);
    let poll = Duration::from_millis(agent_screen_model::input_lock::BUSY_POLL_MS);
    while std::time::Instant::now() < deadline {
        if super::armed_hold::emergency_seq() != emg {
            return Some("the loan was cancelled");
        }
        if touched() {
            return Some(interruption().unwrap_or("the approval ended"));
        }
        std::thread::sleep(poll);
        if super::armed_hold::emergency_seq() != emg {
            return Some("the loan was cancelled");
        }
        match inputs_busy() {
            None => return None,
            Some(next) if next != ALREADY_HELD => return Some(next),
            Some(next) => why = next,
        }
    }
    Some(why)
}

/// Input the user holds, or secure input: a loan may not start.
fn inputs_busy() -> Option<&'static str> {
    if secure_blocked() {
        return Some("secure input is on, as for a password field");
    }
    let button_down = if super::armed_hold::locked() {
        delivered_button_down()
    } else {
        user_button_down()
    };
    let held = button_down
        || (0..3).any(|button| {
            CGEventSource::button_state(
                CGEventSourceStateID::CombinedSessionState,
                CGMouseButton(button),
            )
        })
        || CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).intersects(
            CGEventFlags::MaskShift
                | CGEventFlags::MaskControl
                | CGEventFlags::MaskAlternate
                | CGEventFlags::MaskCommand,
        );
    held.then_some(ALREADY_HELD)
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

fn press_escape(poster: &Poster<'_>, src_pid: i32, can_escape: &impl Fn() -> bool) {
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
