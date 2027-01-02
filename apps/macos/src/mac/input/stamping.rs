use super::{SSEventSetIntegerField, SSEventSetWindowLocation, SSPostEventToPid};
use crate::keychord::KeyChord;
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::scroll::wheel_steps;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventType, CGScrollEventUnit,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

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
    let local = local_point(at, bounds);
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
    deliver_guarded(event, pid, authenticate, &allowed, &allowed)
}

/// Post an event to `pid` in this display's turn at it (ADR 0030) with
/// separated wait and pre-post guards: `wait_allowed` runs under the global
/// App Turn mutex and must only check fast local flags, while `post_allowed`
/// runs after the mutex is released and after `prepare_post`, immediately
/// before posting the event (#696).
pub(super) fn deliver_guarded(
    event: &CGEvent,
    pid: i32,
    authenticate: bool,
    wait_allowed: impl Fn() -> bool,
    post_allowed: impl FnOnce() -> bool,
) -> bool {
    let kind = CGEvent::r#type(Some(event));
    let what = match kind {
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged => What::Keys,
        // A hover or a wheel tick moves no key focus: it only waits out
        // a loan, which moves the user's own pointer.
        CGEventType::MouseMoved | CGEventType::ScrollWheel => {
            return crate::mac::app_turn::pass(pid, &wait_allowed)
                && post_now_if(event, pid, authenticate, post_allowed);
        }
        _ => What::Pointer,
    };
    if !crate::mac::app_turn::take_while(pid, what, &wait_allowed) {
        tracing::debug!("input: no turn for pid {pid}, event dropped");
        return false;
    }
    post_now_if(event, pid, authenticate, post_allowed)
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

/// When the last key went to each process.
static KEYS_SENT: LazyLock<Mutex<HashMap<i32, Instant>>> = LazyLock::new(Mutex::default);

/// When Agent Screen last sent `pid` a key, if within `window`.
pub(super) fn key_sent_within(pid: i32, window: Duration) -> Option<Instant> {
    let sent = KEYS_SENT.lock().get(&pid).copied()?;
    (sent.elapsed() < window).then_some(sent)
}

fn send_event(event: &CGEvent, pid: i32, authenticate: bool) {
    stamp_time(event);
    if CGEvent::r#type(Some(event)) == CGEventType::KeyDown {
        let now = Instant::now();
        let mut sent = KEYS_SENT.lock();
        sent.retain(|_, at| now.duration_since(*at) < Duration::from_secs(60));
        sent.insert(pid, now);
    }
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

/// An ANSI keyboard type. A key event carries the Mac's keyboard type, and
/// apps translate the key code through the layout for that type: on a JIS
/// type the ANSI `]` key types `[` and `[` types `@`.
const ANSI_KEYBOARD: i64 = 40;

/// Build a keyboard event without posting it or reading any app state.
pub(super) fn key_event(
    source: Option<&CGEventSource>,
    code: u16,
    down: bool,
    flags: CGEventFlags,
    ansi: bool,
) -> Option<CFRetained<CGEvent>> {
    let event = CGEvent::new_keyboard_event(source, code, down)?;
    CGEvent::set_flags(Some(&event), flags);
    if ansi {
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::KeyboardEventKeyboardType,
            ANSI_KEYBOARD,
        );
    }
    Some(event)
}

/// Build paired `(down, up)` keyboard events for `character`, no modifiers.
/// `AppKit`'s type-ahead reads the key code, other views the text.
pub(super) fn letter_key_events(
    source: Option<&CGEventSource>,
    character: char,
) -> Option<(CFRetained<CGEvent>, CFRetained<CGEvent>)> {
    let code = character
        .is_ascii_alphanumeric()
        .then(|| KeyChord::parse(&character.to_string()).ok())
        .flatten()
        .map_or(0, |chord| chord.code);
    text_key_events(source, character, code)
}

/// Build paired `(down, up)` Unicode keyboard events with keycode 0 and no
/// modifiers.
pub(super) fn unicode_key_events(
    source: Option<&CGEventSource>,
    character: char,
) -> Option<(CFRetained<CGEvent>, CFRetained<CGEvent>)> {
    text_key_events(source, character, 0)
}

fn text_key_events(
    source: Option<&CGEventSource>,
    character: char,
    code: u16,
) -> Option<(CFRetained<CGEvent>, CFRetained<CGEvent>)> {
    let mut units = [0u16; 2];
    let units = character.encode_utf16(&mut units);
    let build = |down| {
        let event = CGEvent::new_keyboard_event(source, code, down)?;
        CGEvent::set_flags(Some(&event), CGEventFlags::empty());
        // SAFETY: `units` is a live buffer of exactly `units.len()` UTF-16 code
        // units, which CoreGraphics copies into the event before returning.
        unsafe {
            CGEvent::keyboard_set_unicode_string(Some(&event), units.len() as _, units.as_ptr());
        }
        Some(event)
    };
    Some((build(true)?, build(false)?))
}

/// Build paired `(down, up)` keyboard events for one character: newlines and
/// tabs use the Return (36) and Tab (48) key codes so they submit and move
/// between fields; everything else is Unicode text with no modifiers.
pub(super) fn character_events(
    source: Option<&CGEventSource>,
    character: char,
) -> Option<(CFRetained<CGEvent>, CFRetained<CGEvent>)> {
    match character {
        '\n' | '\r' => Some((
            key_event(source, 36, true, CGEventFlags::empty(), false)?,
            key_event(source, 36, false, CGEventFlags::empty(), false)?,
        )),
        '\t' => Some((
            key_event(source, 48, true, CGEventFlags::empty(), false)?,
            key_event(source, 48, false, CGEventFlags::empty(), false)?,
        )),
        _ => unicode_key_events(source, character),
    }
}

/// How soon after another a typed space may count as a double space.
/// `AppKit` pairs spaces less than 0.4 s apart.
const DOUBLE_SPACE: Duration = Duration::from_millis(500);

/// The modifiers for a space typed into a Chromium text field, `since` the
/// last one. While a page is busy, macOS takes that space and one typed a
/// word earlier for a double space: it writes ". " for the earlier one and
/// drops this one. It never does so for a space with Option, which Chromium
/// types as a plain space.
pub(super) fn space_flags(since: Option<Duration>) -> CGEventFlags {
    if since.is_some_and(|since| since < DOUBLE_SPACE) {
        CGEventFlags::MaskAlternate
    } else {
        CGEventFlags::empty()
    }
}

#[test]
fn only_a_space_soon_after_another_has_option() {
    let after = |ms| space_flags(Some(Duration::from_millis(ms)));
    assert_eq!(space_flags(None), CGEventFlags::empty());
    assert_eq!(after(5), CGEventFlags::MaskAlternate);
    assert_eq!(after(400), CGEventFlags::MaskAlternate);
    assert_eq!(after(500), CGEventFlags::empty());
}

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

pub(super) fn local_point(at: (f64, f64), bounds: Option<Rect>) -> (f64, f64) {
    bounds.map_or(at, |b| (at.0 - b.x, at.1 - b.y))
}
