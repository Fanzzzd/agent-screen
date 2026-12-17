use super::{SSEventSetIntegerField, SSEventSetWindowLocation, SSPostEventToPid};
use crate::mac::{cg, click_diagnostics as diagnostics};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::scroll::wheel_steps;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventType, CGScrollEventUnit,
};
use std::time::Duration;

/// Fields WindowServer and Chromium use to route an event to a window that
/// is neither key nor under the real cursor.
pub(super) fn stamp_routing(
    event: &CGEvent,
    at: (f64, f64),
    target: WindowTarget,
) -> (Option<Rect>, (f64, f64)) {
    stamp_routing_using(
        at,
        target,
        |_| cg::routing_window_bounds(target),
        |field, value| {
            // SAFETY: `event` is a live CGEvent borrowed for this call; the field and value are plain integers, and the native side checks SkyLight's symbols.
            unsafe {
                SSEventSetIntegerField(event, field, value);
            }
        },
        |local| {
            // SAFETY: `event` is a live CGEvent borrowed for this call, and the point is passed by value; the native side checks SkyLight's symbols.
            unsafe {
                SSEventSetWindowLocation(event, CGPoint::new(local.0, local.1));
            }
        },
    )
}

pub(super) fn stamp_routing_using(
    at: (f64, f64),
    target: WindowTarget,
    lookup: impl FnOnce(u32) -> Option<Rect>,
    mut field: impl FnMut(u32, i64),
    location: impl FnOnce((f64, f64)),
) -> (Option<Rect>, (f64, f64)) {
    let bounds = lookup(target.window_id);
    let local = diagnostics::local_point(at, bounds);
    let window = i64::from(target.window_id);
    field(40, i64::from(target.pid)); // target pid
    field(51, window); // window number
    field(91, window); // window under pointer
    field(92, window); // window under pointer that can handle it
    location(local);
    (bounds, local)
}

/// Post an event to `pid` in this display's turn at it (ADR 0030): an
/// event refused the turn is dropped.
pub(super) fn deliver(event: &CGEvent, pid: i32, authenticate: bool) -> bool {
    deliver_if(event, pid, authenticate, || true)
}

/// The permission check also runs during a wait for another display.
pub(super) fn deliver_if(
    event: &CGEvent,
    pid: i32,
    authenticate: bool,
    allowed: impl Fn() -> bool,
) -> bool {
    let kind = CGEvent::r#type(Some(event));
    let what = match kind {
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged => What::Keys,
        // A hover or a wheel tick moves no key focus: it only waits out
        // a loan, which moves the user's own pointer.
        CGEventType::MouseMoved | CGEventType::ScrollWheel => {
            return crate::mac::app_turn::pass(pid, &allowed)
                && post_now_if(event, pid, authenticate, allowed);
        }
        _ => What::Pointer,
    };
    if !crate::mac::app_turn::take_while(pid, what, &allowed) {
        tracing::debug!("input: no turn for pid {pid}, event dropped");
        return false;
    }
    post_now_if(event, pid, authenticate, allowed)
}

/// `deliver` with the process's turn already taken.
pub(super) fn post_now(event: &CGEvent, pid: i32, authenticate: bool) {
    post_now_if(event, pid, authenticate, || true);
}

/// Window lookups in `note_input` can wait. Recheck a cancellable
/// press after them, immediately before posting the event.
pub(super) fn post_now_if(
    event: &CGEvent,
    pid: i32,
    authenticate: bool,
    allowed: impl FnOnce() -> bool,
) -> bool {
    prepare_post(event, pid);
    if !allowed() {
        return false;
    }
    send_event(event, pid, authenticate);
    true
}

fn activation_press(kind: CGEventType) -> bool {
    matches!(
        kind,
        CGEventType::KeyDown
            | CGEventType::LeftMouseDown
            | CGEventType::RightMouseDown
            | CGEventType::OtherMouseDown
    )
}

fn prepare_post(event: &CGEvent, pid: i32) {
    crate::mac::ime::note_posted();
    // A key or click may make the app activate itself (#466); a hover
    // doesn't.
    let kind = CGEvent::r#type(Some(event));
    if kind != CGEventType::MouseMoved {
        crate::mac::launch_front::note_input(pid, activation_press(kind));
    }
    // A press may open a menu, which takes the user's keys while it is
    // open (`menu_guard`).
    if matches!(
        kind,
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown
    ) {
        crate::mac::menu_guard::after_input(pid);
    }
}

/// Wait for the App Turn and do all window lookups before taking Pointer Turn.
pub(super) fn viewer_post(
    event: &CGEvent,
    target: WindowTarget,
    post: agent_screen_model::viewer_gesture::Post,
) -> bool {
    // A drag step already has the turn for the whole interpolation.
    if post.phase == agent_screen_model::viewer_press::Phase::Up
        && !crate::mac::app_turn::take(target.pid, What::Pointer)
    {
        crate::mac::real_input::release_log::refused(post.token, "app_turn_denied");
        return false;
    }
    prepare_post(event, target.pid);
    crate::mac::real_input::post_viewer(post, target, CGEvent::location(Some(event)), || {
        send_event(event, target.pid, false);
    })
}

fn send_event(event: &CGEvent, pid: i32, authenticate: bool) {
    stamp_time(event);
    // SAFETY: `event` is a live CGEvent borrowed for the call; the pid and flag are
    // plain values, and the native side checks SkyLight's symbols and the process.
    if !unsafe { SSPostEventToPid(pid, event, authenticate) } {
        CGEvent::post_to_pid(pid, Some(event));
    }
}

/// Give an event the time it is sent, as hardware input has. A new event's
/// time is 0, and Chromium checks that input is newer than the page: a click
/// that changes the URL then kills the page's renderer. AppKit reads an
/// event with a time at the window location `stamp_routing` sets.
pub(super) fn stamp_time(event: &CGEvent) {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
    }
    // Nanoseconds of uptime, which AppKit reads as the event's time.
    // SAFETY: `CLOCK_UPTIME_RAW` is a valid clock id, and the call takes no pointers; it returns 0 only if the clock id were invalid.
    let now = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
    CGEvent::set_timestamp(Some(event), now);
}

/// Construct scroll metadata without posting it or reading any app state.
pub(super) fn scroll_event(
    source: Option<&CGEventSource>,
    at: (f64, f64),
    delta: (f64, f64),
    continuous: bool,
    phase: i64,
    momentum: i64,
    flags: CGEventFlags,
) -> Option<CFRetained<CGEvent>> {
    let units = if continuous {
        CGScrollEventUnit::Pixel
    } else {
        CGScrollEventUnit::Line
    };
    let event = CGEvent::new_scroll_wheel_event2(
        source,
        units,
        2,
        wheel_steps(delta.1),
        wheel_steps(delta.0),
        0,
    )?;
    let e = Some(&*event);
    CGEvent::set_location(e, CGPoint::new(at.0, at.1));
    CGEvent::set_flags(e, flags);
    CGEvent::set_integer_value_field(
        e,
        CGEventField::ScrollWheelEventIsContinuous,
        i64::from(continuous),
    );
    CGEvent::set_integer_value_field(e, CGEventField::ScrollWheelEventScrollPhase, phase);
    CGEvent::set_integer_value_field(e, CGEventField::ScrollWheelEventMomentumPhase, momentum);
    if continuous {
        CGEvent::set_double_value_field(e, CGEventField::ScrollWheelEventPointDeltaAxis1, delta.1);
        CGEvent::set_double_value_field(e, CGEventField::ScrollWheelEventPointDeltaAxis2, delta.0);
    }
    Some(event)
}

pub(super) const WHEEL_GAP: Duration = Duration::from_millis(12);

#[test]
fn only_presses_arm_the_activation_hold() {
    use CGEventType as T;
    for kind in [
        T::KeyDown,
        T::LeftMouseDown,
        T::RightMouseDown,
        T::OtherMouseDown,
    ] {
        assert!(activation_press(kind));
    }
    for kind in [
        T::KeyUp,
        T::FlagsChanged,
        T::LeftMouseUp,
        T::RightMouseUp,
        T::OtherMouseUp,
        T::LeftMouseDragged,
        T::RightMouseDragged,
        T::OtherMouseDragged,
        T::ScrollWheel,
        T::MouseMoved,
    ] {
        assert!(!activation_press(kind));
    }
}
