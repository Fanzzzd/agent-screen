//! The HID tap: the move that enters, motion while on, and the leave.
//! Keys pass untouched; the Takeover's watch hears of them (`heard`).

use super::effects::{Applied, apply, end_locked, note_leave, point_json};
use super::heard::{activity, heard, note_key};
use super::os::{OWN_TAG, Os};
use super::{PendingInput, Picture, Seen, Shared, WAKE, locked, shared};
use crate::model::Rect;
use agent_screen_model::passthrough::{
    self as rules, Effect, Geometry, Input, Leave, Point, State,
};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use serde_json::json;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The tap, to enable it again after macOS disables it.
struct Tap(CFRetained<CFMachPort>);

// SAFETY: a mach port is a kernel object; enabling the tap and asking whether it is enabled work from any thread.
unsafe impl Send for Tap {}

// SAFETY: same as `Send`: the port is only enabled or queried, and the kernel serializes that.
unsafe impl Sync for Tap {}

static TAP: OnceLock<Tap> = OnceLock::new();

pub(super) fn tap_on() -> bool {
    TAP.get().is_some_and(|t| CGEvent::tap_is_enabled(&t.0))
}

/// Make the tap on its own thread, at the head, so it sees each mouse
/// event before the private press and the cursor guard. Returns once the
/// tap is made or could not be.
pub(super) fn install() {
    let kinds = [
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
        CGEventType::ScrollWheel,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];
    let mask = kinds.iter().fold(0, |mask, kind| mask | (1_u64 << kind.0));
    let (ready, made) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("passthrough".into())
        .spawn(move || {
            // SAFETY: `seen` matches the tap callback signature and takes no context, so the null context is never read.
            let Some(tap) = (unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::HIDEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(seen),
                    std::ptr::null_mut(),
                )
            }) else {
                tracing::warn!("passthrough: no event tap");
                return;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                return;
            };
            // SAFETY: `kCFRunLoopDefaultMode` is a CoreFoundation constant, valid for the whole process.
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            CGEvent::tap_enable(&tap, true);
            if TAP.set(Tap(tap)).is_err() {
                return;
            }
            tracing::info!("passthrough: on");
            crate::mac::ready::registered(crate::mac::ready::PASSTHROUGH, &ready);
            CFRunLoop::run();
        });
    match spawned {
        Ok(_) => crate::mac::ready::wait(&made, "passthrough"),
        Err(error) => tracing::warn!("passthrough: no tap thread: {error}"),
    }
}

pub(super) fn disabled(os: &mut impl Os, s: &mut Shared) {
    end_locked(os, s, Leave::TapDisabled);
}

unsafe extern "C-unwind" fn seen(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _context: *mut std::ffi::c_void,
) -> *mut CGEvent {
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        tracing::warn!("passthrough: tap disabled ({kind:?}); enabling it again");
        locked(|s, os| disabled(os, s));
        if let Some(tap) = TAP.get() {
            CGEvent::tap_enable(&tap.0, true);
        }
        return event.as_ptr();
    }
    // SAFETY: CoreGraphics hands the callback a non-null pointer to an event that stays alive and unaliased for the duration of the callback.
    let cg = unsafe { event.as_ref() };
    let tag = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    if tag == OWN_TAG || crate::mac::real_input::is_agent_screen_tag(tag) {
        return event.as_ptr();
    }
    let tapped = Instant::now();
    if matches!(
        kind,
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged
    ) {
        // Only a report: no turn, so typing never waits on a loan's start.
        note_key(tapped);
        return event.as_ptr();
    }
    let input = entry_input(kind);
    let (state, picture, _pending) = reserve_pointer(&shared(), kind, input);
    if let State::On { drawn, .. } = state {
        // Read outside both locks, even when the main thread hasn't
        // published a move yet. Never send a stale hidden cursor point.
        let frame = picture
            .filter(|_| input.is_some())
            .map(|p| (p, obstruction(p.window, drawn)));
        locked(|s, os| {
            if let Some((old, hit)) = frame {
                check_target(os, s, old, hit);
            }
            if !s.state.is_on() {
                os.set_location(cg, drawn);
                return;
            }
            match s.geometry() {
                Some(g) => {
                    let effects = on_event(os, s, kind, cg, &g, tapped);
                    apply(os, s, &effects, Some(cg), tapped);
                }
                None => end_locked(os, s, Leave::ViewerCollapsed),
            }
        });
        return event.as_ptr();
    }
    match picture.and_then(|old| off_event(kind, cg, tapped, old, input)) {
        Some(true) => std::ptr::null_mut(),
        Some(false) | None => event.as_ptr(),
    }
}

/// Reserve the pictured display on the first read, including while Off.
/// The caller holds this through frame lookup, delivery and report queuing.
pub(super) fn reserve_pointer(
    s: &Shared,
    kind: CGEventType,
    input: Option<Input>,
) -> (State, Option<Picture>, Option<PendingInput>) {
    let picture = match s.state {
        State::On { .. } => s.viewer.picture(),
        State::Off if kind == CGEventType::MouseMoved || input.is_some() => {
            s.viewer.candidate(input)
        }
        State::Off => None,
    };
    let display = s.state.display().or_else(|| picture.map(|p| p.display));
    (
        s.state,
        picture,
        display.map(|id| PendingInput::begin(Some(id))),
    )
}

pub(super) fn check_target(
    os: &mut impl Os,
    s: &mut Shared,
    old: Picture,
    hit: Result<Rect, &str>,
) {
    if !s.viewer.holder().operable()
        || s.viewer
            .picture()
            .is_none_or(|p| p.window != old.window || p.display != old.display)
    {
        end_locked(os, s, Leave::NotOperable);
        return;
    }
    match hit {
        Ok(frame) => super::publish::refresh_bounds(os, s, old, Some(frame), false),
        Err(_) => end_locked(os, s, Leave::NotOperable),
    }
}

fn entry_input(kind: CGEventType) -> Option<Input> {
    use CGEventType as T;
    match kind {
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown => Some(Input::Press),
        T::ScrollWheel => Some(Input::Scroll),
        _ => None,
    }
}

/// One snapshot supplies both the frame and hit test. WindowServer runs
/// outside the pointer turn and the shared lock.
fn obstruction(window: u32, at: Point) -> Result<Rect, &'static str> {
    match crate::mac::cg::viewer_window(window, Some((at.x, at.y))) {
        None => Err("Viewer not on screen"),
        Some((_, _, true)) => Err("menu open"),
        Some((_, true, _)) => Err("window covers the picture"),
        Some((frame, false, false)) => Ok(frame),
    }
}

fn input_name(input: Option<Input>) -> &'static str {
    match input {
        None => "hover",
        Some(Input::Press) => "press",
        Some(Input::Scroll) => "scroll",
    }
}

/// Say why an event that could enter didn't: every press and scroll, and
/// a move at most once a second.
fn declined(s: &mut Shared, input: Option<Input>, at: Point, why: &str) {
    if input.is_none() {
        if s.declined_noted
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        s.declined_noted = Some(Instant::now());
    }
    s.stats.last_decline = Some(json!({
        "by": input_name(input), "pointer": point_json(at), "why": why,
    }));
    tracing::debug!(
        "passthrough: a {} at {at:?} stays off: {why}",
        input_name(input)
    );
}

/// The first snapshot reserves this display. Admission below rejects
/// changes during the query and uses the frame returned with the hit.
fn off_event(
    kind: CGEventType,
    cg: &CGEvent,
    tapped: Instant,
    picture: Picture,
    input: Option<Input>,
) -> Option<bool> {
    let at = CGEvent::location(Some(cg));
    let at = Point::new(at.x, at.y);
    let frame = obstruction(picture.window, at)
        .map_err(|why| declined(&mut shared(), input, at, why))
        .ok()?;
    if !frame.contains((at.x, at.y)) {
        return None;
    }
    let entry = Entry {
        input,
        at,
        picture,
        frame,
        held: crate::mac::real_input::user_button_down(),
        locked: crate::mac::cg::screen_locked(),
    };
    locked(|s, os| try_enter(os, s, &entry, kind, cg, tapped))
}

/// An event that may enter, with what was read outside the lock.
pub(super) struct Entry {
    pub(super) input: Option<Input>,
    pub(super) at: Point,
    /// Snapshot before the lookup and frame from the same list as its overlays.
    pub(super) picture: Picture,
    pub(super) frame: Rect,
    pub(super) held: bool,
    pub(super) locked: bool,
}

/// While Off, with the turn held and the lock taken: enter, unless an
/// Input Loan or a Keyboard Borrow holds the pointer or the keyboard now,
/// both read under the turn. Whether to swallow the original;
/// None lets it go on untouched.
pub(super) fn try_enter(
    os: &mut impl Os,
    s: &mut Shared,
    e: &Entry,
    kind: CGEventType,
    cg: &CGEvent,
    tapped: Instant,
) -> Option<bool> {
    if s.state.is_on() || s.needs_recovery() || s.viewer.picture() != Some(e.picture) {
        return None;
    }
    super::publish::refresh_bounds(os, s, e.picture, Some(e.frame), false);
    let g = s.geometry()?;
    let holder = s.viewer.holder();
    if e.input == Some(Input::Scroll) && !scroll_moves(cg) {
        return None;
    }
    let seen = Seen {
        held: e.held,
        grant: os.loan(),
        borrow: os.borrowing(),
        locked: e.locked,
    };
    let c = rules::Conditions {
        display: e.picture.display,
        holder,
        seen,
    };
    let mut next = s.state;
    let decided = match e.input {
        None => next.enter(e.at, &g, &c),
        Some(input) => next.input(input, e.at, &g, &c),
    };
    let effects = match decided {
        Ok(effects) => effects,
        Err(refusal) => {
            declined(s, e.input, e.at, &format!("{refusal:?}"));
            return None;
        }
    };
    let copy = if e.input.is_some() {
        let Some(copy) = os.copy_event(cg) else {
            declined(s, e.input, e.at, "could not copy the entering event");
            return None;
        };
        Some(copy)
    } else {
        None
    };
    s.state = next;
    s.reporter.leave();
    let event = copy.as_deref().unwrap_or(cg);
    if apply(os, s, &effects, Some(event), tapped) == Applied::EntryFailed {
        declined(s, e.input, e.at, "macOS refused the cursor transition");
        return None;
    }
    note_enter(s, holder, e.input, e.at, &g);
    if let Some(activity) = activity(kind, cg) {
        heard(os, s, activity, tapped);
    }
    Some(e.input.is_some())
}

pub(super) fn scroll_moves(cg: &CGEvent) -> bool {
    use CGEventField as F;
    // The CG phase corresponding to NSEventPhase::MayBegin (viewer_input).
    const MAY_BEGIN: i64 = 128;
    let phase = CGEvent::integer_value_field(Some(cg), F::ScrollWheelEventScrollPhase);
    phase & MAY_BEGIN == 0
        && [
            F::ScrollWheelEventPointDeltaAxis1,
            F::ScrollWheelEventPointDeltaAxis2,
            F::ScrollWheelEventDeltaAxis1,
            F::ScrollWheelEventDeltaAxis2,
            F::ScrollWheelEventFixedPtDeltaAxis1,
            F::ScrollWheelEventFixedPtDeltaAxis2,
        ]
        .iter()
        .any(|&field| CGEvent::double_value_field(Some(cg), field) != 0.0)
}

fn note_enter(
    s: &mut Shared,
    holder: rules::Holder,
    input: Option<Input>,
    at: Point,
    g: &Geometry,
) {
    s.stats.enters += 1;
    s.stats.awaiting_enter_layer = true;
    s.stats.enter_layer = None;
    s.stats.last_enter = Some(json!({
        "pointer": [at.x, at.y],
        "holder": format!("{holder:?}"),
        "by": input_name(input),
        "displayPoint": point_json(rules::map(at, g)),
    }));
    tracing::info!(
        "passthrough: on display {:?} by {} at {at:?}",
        s.state.display(),
        input_name(input)
    );
    WAKE.notify_all();
}

/// While On: motion moves `drawn`; presses, releases and scrolls go to
/// the display point. The Takeover's watch hears each first, a release
/// before the leave it may cause.
pub(super) fn on_event(
    os: &mut impl Os,
    s: &mut Shared,
    kind: CGEventType,
    cg: &CGEvent,
    g: &Geometry,
    tapped: Instant,
) -> Vec<Effect> {
    use CGEventType as T;
    let State::On { drawn, display } = s.state else {
        return Vec::new();
    };
    if entry_input(kind).is_some() && !rules::on_picture(drawn, g.picture) {
        end_locked(os, s, Leave::ViewerCollapsed);
        return vec![Effect::SetEventLocation(drawn)];
    }
    if let Some(activity) = activity(kind, cg) {
        if matches!(activity, agent_screen_model::passthrough::Activity::Down(_)) {
            s.display_point = Some(rules::map(drawn, g));
        }
        heard(os, s, activity, tapped);
    }
    match kind {
        T::MouseMoved | T::LeftMouseDragged | T::RightMouseDragged | T::OtherMouseDragged => {
            let delta = delta_of(s, cg, drawn, g);
            let held = s.reporter.held() || kind != T::MouseMoved;
            let effects = s.state.motion(delta, held, g);
            if s.state.is_on() {
                s.stats.delta.0 += delta.x;
                s.stats.delta.1 += delta.y;
            } else {
                let after = Point::new(drawn.x + delta.x, drawn.y + delta.y);
                note_leave(os, s, Leave::Exited, display, after, &effects);
            }
            effects
        }
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown | T::ScrollWheel => {
            let at = rules::map(drawn, g);
            vec![Effect::SetEventLocation(at), Effect::WarpTo(at)]
        }
        T::LeftMouseUp | T::RightMouseUp | T::OtherMouseUp => {
            let mut effects = vec![Effect::SetEventLocation(rules::map(drawn, g))];
            if s.reporter.held() {
                return effects;
            }
            let released = s.state.release(g);
            if !s.state.is_on() {
                note_leave(os, s, Leave::Exited, display, drawn, &released);
            }
            effects.extend(released);
            effects
        }
        _ => Vec::new(),
    }
}

/// The event's motion. The mouse's own events carry it as a delta, which
/// already holds the user's speed and acceleration: the hidden cursor
/// stays on the display, where their location is. An event another
/// process posted at a place on the user's screen, as a script or a
/// remote control does, means that place: its delta is the distance from
/// `drawn`.
fn delta_of(s: &mut Shared, cg: &CGEvent, drawn: Point, g: &Geometry) -> Point {
    let poster = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUnixProcessID);
    let at = CGEvent::location(Some(cg));
    if poster != 0 && !g.display.contains((at.x, at.y)) {
        s.stats.absolute_events += 1;
        return Point::new(at.x - drawn.x, at.y - drawn.y);
    }
    s.stats.delta_events += 1;
    Point::new(
        CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaX),
        CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaY),
    )
}
