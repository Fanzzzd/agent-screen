//! The HID tap: the move that enters, motion while on, and the leave.

use super::effects::{apply, end_locked, note_leave, point_json};
use super::{OWN_TAG, Shared, WAKE, shared};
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

/// How often a Takeover's watch hears of motion while Passthrough is on.
const REPORT_EVERY: Duration = Duration::from_millis(100);

/// How old the picture's window bounds may be when a move could enter.
/// The Viewer moves without a repaint, as its open animation's last steps
/// do, and the picture published at the last paint is then stale.
const FRAME_EVERY: Duration = Duration::from_millis(100);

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
/// event before the private press and the cursor guard.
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
    ];
    let mask = kinds.iter().fold(0, |mask, kind| mask | (1_u64 << kind.0));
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
                log::warn!("passthrough: no event tap");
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
            log::info!("passthrough: on");
            CFRunLoop::run();
        });
    if let Err(error) = spawned {
        log::warn!("passthrough: no tap thread: {error}");
    }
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
        log::warn!("passthrough: tap disabled ({kind:?}); enabling it again");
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
    let mut s = shared();
    let swallow = if s.state.is_on() {
        match s.geometry() {
            Some(g) => {
                let effects = on_event(&mut s, kind, cg, &g);
                finish(&mut s, kind, &effects, cg, tapped);
            }
            None => end_locked(&mut s, Leave::ViewerCollapsed),
        }
        false
    } else {
        drop(s);
        match off_event(kind, cg, tapped) {
            Some(swallow) => swallow,
            None => return event.as_ptr(),
        }
    };
    if swallow {
        std::ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

/// Apply what was decided, and tell the Takeover's watch while on.
fn finish(s: &mut Shared, kind: CGEventType, effects: &[Effect], cg: &CGEvent, tapped: Instant) {
    apply(s, effects, Some(cg), tapped);
    if s.state.is_on() {
        report(s, kind);
    }
}

/// Read the Viewer window's bounds again while Off, for a press or scroll
/// at once and for a move at most every `FRAME_EVERY`: the picture the
/// main thread published at its last paint is stale once the Viewer moved
/// without repainting, and a press on the real picture then went by.
/// Outside the lock: the window list call asks WindowServer.
fn refresh_frame(entry: bool) {
    let window = {
        let s = shared();
        if s.state.is_on() {
            return;
        }
        let Some(picture) = s.picture else {
            return;
        };
        if !entry && s.frame_read.is_some_and(|t| t.elapsed() < FRAME_EVERY) {
            return;
        }
        picture.window
    };
    let bounds = crate::mac::cg::window_bounds(window);
    let mut s = shared();
    s.frame_read = Some(Instant::now());
    if let (Some(bounds), Some(picture)) = (bounds, s.picture.as_mut())
        && picture.window == window
    {
        picture.frame = bounds;
    }
}

/// What keeps a press or move on the picture from entering: a window over
/// the point, or an open menu, which closes on a press anywhere and takes
/// it. Agent Screen's own windows at the Red Glow's level and above let
/// clicks through; its own panels at the pop-up menu level (Peek, the
/// cards) are no menu, and keep the press only where they cover it.
fn obstruction(window: u32, at: Point) -> Option<String> {
    let me = crate::num::own_pid();
    let Some((_, above)) = crate::mac::cg::over(window) else {
        return Some("the Viewer's window is not on screen".into());
    };
    for w in above {
        if w.pid == me && w.layer >= crate::mac::native::BORDER_LEVEL as i64 {
            continue;
        }
        if w.alpha <= 0.0 {
            continue;
        }
        let menu = w.layer == crate::mac::native::LEVEL_POP_UP_MENU as i64
            && !w.on_agent_screen
            && w.pid != me;
        let covers = w.bounds.contains((at.x, at.y));
        if menu || covers {
            let what = if menu {
                "a menu is open:"
            } else {
                "a window covers it:"
            };
            return Some(format!(
                "{what} {} (pid {}, window {}, layer {}, {:?})",
                w.owner, w.pid, w.id, w.layer, w.bounds
            ));
        }
    }
    None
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
    log::debug!(
        "passthrough: a {} at {at:?} stays off: {why}",
        input_name(input)
    );
}

/// While Off, under the lock: whether the event could enter at all, and
/// the Viewer's window to look above if so.
fn candidate(s: &mut Shared, input: Option<Input>, at: Point) -> Option<u32> {
    let g = s.geometry()?;
    if !rules::on_picture(at, g.picture) {
        // A press near the picture that misses it says where the picture
        // was taken to be, in case it was stale.
        let p = g.picture;
        let near = Rect::new(p.x - 300.0, p.y - 300.0, p.width + 600.0, p.height + 600.0);
        if input == Some(Input::Press) && near.contains((at.x, at.y)) {
            declined(s, input, at, &format!("not on the picture {p:?}"));
        }
        return None;
    }
    if super::VIEWER_MENU.load(std::sync::atomic::Ordering::SeqCst) {
        declined(s, input, at, "the Viewer's Give menu is open");
        return None;
    }
    let holder = s.holder();
    // Hover never enters a live display; a refused holder never enters:
    // skip the window list call for both.
    if input.is_none() && holder == rules::Holder::Live {
        return None;
    }
    if !holder.operable() {
        declined(s, input, at, &format!("the display is {holder:?}"));
        return None;
    }
    s.picture.map(|p| p.window)
}

/// While Off: the move that enters, or the press or scroll that enters a
/// live display: whether to swallow the original. None lets the
/// event go on untouched. The window list, lock and button reads happen
/// outside the lock, so the main thread never waits on WindowServer.
fn off_event(kind: CGEventType, cg: &CGEvent, tapped: Instant) -> Option<bool> {
    use CGEventType as T;
    let input = match kind {
        T::MouseMoved => None,
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown => Some(Input::Press),
        T::ScrollWheel => Some(Input::Scroll),
        _ => return None,
    };
    refresh_frame(input.is_some());
    let at = CGEvent::location(Some(cg));
    let at = Point::new(at.x, at.y);
    let window = candidate(&mut shared(), input, at)?;
    if let Some(why) = obstruction(window, at) {
        declined(&mut shared(), input, at, &why);
        return None;
    }
    // Another button already down: the observer runs after this tap, so
    // this press isn't counted yet.
    let held = crate::mac::real_input::user_button_down();
    let grant = crate::mac::real_input::in_use();
    let locked = crate::mac::cg::screen_locked();
    let mut s = shared();
    if s.state.is_on() || s.picture.map(|p| p.window) != Some(window) {
        return None;
    }
    let g = s.geometry()?;
    let holder = s.holder();
    let mut c = s.conditions(held, grant)?;
    c.screen_locked = locked;
    let decided = match input {
        None => s.state.enter(at, &g, &c),
        Some(input) => s.state.input(input, at, &g, &c),
    };
    let effects = match decided {
        Ok(effects) => effects,
        Err(refusal) => {
            log::debug!("passthrough: refused: {refusal:?}");
            return None;
        }
    };
    note_enter(&mut s, holder, input, at, &g);
    finish(&mut s, kind, &effects, cg, tapped);
    Some(input.is_some())
}

fn note_enter(
    s: &mut Shared,
    holder: rules::Holder,
    input: Option<Input>,
    at: Point,
    g: &Geometry,
) {
    s.entered = Some(holder);
    s.saw_takeover = holder == rules::Holder::Takeover;
    s.stats.enters += 1;
    s.stats.awaiting_enter_layer = true;
    s.stats.enter_layer = None;
    s.stats.last_enter = Some(json!({
        "pointer": [at.x, at.y],
        "holder": format!("{holder:?}"),
        "by": input_name(input),
        "displayPoint": point_json(rules::map(at, g)),
    }));
    log::info!(
        "passthrough: on display {:?} by {} at {at:?}",
        s.state.display(),
        input_name(input)
    );
    WAKE.notify_all();
}

/// While On: motion moves `drawn`; presses, releases and scrolls go to
/// the display point.
fn on_event(s: &mut Shared, kind: CGEventType, cg: &CGEvent, g: &Geometry) -> Vec<Effect> {
    use CGEventType as T;
    let State::On { drawn, .. } = s.state else {
        return Vec::new();
    };
    match kind {
        T::MouseMoved | T::LeftMouseDragged | T::RightMouseDragged | T::OtherMouseDragged => {
            let delta = delta_of(s, cg, drawn, g);
            let held = kind != T::MouseMoved;
            let effects = s.state.motion(delta, held, g);
            if s.state.is_on() {
                s.stats.delta.0 += delta.x;
                s.stats.delta.1 += delta.y;
            } else {
                let after = Point::new(drawn.x + delta.x, drawn.y + delta.y);
                note_leave(s, Leave::Exited, after, &effects);
            }
            effects
        }
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown | T::ScrollWheel => {
            let at = rules::map(drawn, g);
            vec![Effect::SetEventLocation(at), Effect::WarpTo(at)]
        }
        T::LeftMouseUp | T::RightMouseUp | T::OtherMouseUp => {
            let mut effects = vec![Effect::SetEventLocation(rules::map(drawn, g))];
            let released = s.state.release(g);
            if !s.state.is_on() {
                note_leave(s, Leave::Exited, drawn, &released);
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

/// A Takeover's watch hears of input while Passthrough is on, at most
/// every `REPORT_EVERY`, and at once for a press or release.
fn report(s: &mut Shared, kind: CGEventType) {
    use CGEventType as T;
    let Some(display) = s.state.display() else {
        return;
    };
    let edge = matches!(
        kind,
        T::LeftMouseDown
            | T::LeftMouseUp
            | T::RightMouseDown
            | T::RightMouseUp
            | T::OtherMouseDown
            | T::OtherMouseUp
    );
    let now = Instant::now();
    if !edge
        && s.reported
            .is_some_and(|at| now.saturating_duration_since(at) < REPORT_EVERY)
    {
        return;
    }
    s.reported = Some(now);
    let held = matches!(
        kind,
        T::LeftMouseDown
            | T::RightMouseDown
            | T::OtherMouseDown
            | T::LeftMouseDragged
            | T::RightMouseDragged
            | T::OtherMouseDragged
    );
    crate::mac::native::main_async(move || {
        crate::mac::native::send(crate::mac::native::Native::ViewerInput { display, held });
    });
}
