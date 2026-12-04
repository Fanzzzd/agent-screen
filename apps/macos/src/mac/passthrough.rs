//! Viewer Passthrough, the spike (ADR 0029), behind
//! `AGENTSCREEN_PROTO_PASSTHROUGH=1`. Off by default: without the flag
//! nothing here runs, and the Viewer forwards input as `viewer_input` does.
//!
//! While the user's pointer is over the Viewer's picture of a display they
//! may operate, the real pointer is on that display at the matching point.
//! `agent_screen_model::passthrough` decides; this module interprets its
//! effects:
//!
//! - a HID event tap on its own thread, inserted after the private press's
//!   so it runs first, moves `drawn` by each event's delta and stamps the
//!   event with the display point;
//! - the warp, associate, hide and show calls;
//! - the cursor layer, a click-through panel above the Viewer that draws
//!   the system cursor's own image at `drawn`, on the main thread;
//! - a watch that ends Passthrough when its conditions go while no event
//!   comes (Input Grant, lock, the Viewer moving under a drag).
//!
//! The main thread publishes where the picture is and who holds each
//! display; the tap reads them under one lock. Every leave, forced or not,
//! goes through the model's `end`, so the pointer comes back the same way.

use crate::model::Rect;
use agent_screen_model::passthrough::{
    self as rules, Conditions, Effect, Geometry, Holder, Input, Leave, Point, State,
};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::{Condvar, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Marks the presses and scrolls this module posts, so its own tap and the
/// private press let them through.
const OWN_TAG: i64 = 0x4153_5054;

/// How often the watch checks the conditions while Passthrough is on.
const WATCH_EVERY: Duration = Duration::from_millis(50);

/// How often a Takeover's watch hears of motion while Passthrough is on.
const REPORT_EVERY: Duration = Duration::from_millis(100);

/// How old the picture's window bounds may be when a move could enter.
/// The Viewer moves without a repaint, as its open animation's last steps
/// do, and the picture published at the last paint is then stale.
const FRAME_EVERY: Duration = Duration::from_millis(100);

/// How long after a leave the cursor guard leaves the pointer alone: it
/// may read the cursor on the display just before the leave's warp lands.
const LEAVE_SETTLES: Duration = Duration::from_millis(500);

/// Whether the spike runs: `AGENTSCREEN_PROTO_PASSTHROUGH=1` at launch.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("AGENTSCREEN_PROTO_PASSTHROUGH").as_deref() == Ok("1"))
}

/// Where the Viewer shows a display, as the main thread last saw it.
#[derive(Clone, Copy, Debug)]
struct Picture {
    window: u32,
    /// The Viewer window's bounds in global top-left points.
    frame: Rect,
    /// The picture in points from the window's top-left corner.
    content: [f64; 4],
    display: u32,
    /// A sheet covers the picture, or input is off for want of a grant.
    blocked: bool,
}

impl Picture {
    fn rect(&self) -> Rect {
        Rect::new(
            self.frame.x + self.content[0],
            self.frame.y + self.content[1],
            self.content[2],
            self.content[3],
        )
    }
}

/// One display, as the shell's observer of Core publishes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// Live, Takeover, Manual or Review: Blocked comes from the picture.
    pub holder: Holder,
    pub keyboard_borrow: bool,
}

#[derive(Default)]
struct Stats {
    enters: u64,
    leaves: Vec<Value>,
    last_enter: Option<Value>,
    /// The hot spot the layer drew right after the last enter.
    enter_layer: Option<Point>,
    awaiting_enter_layer: bool,
    /// Sum of the deltas the tap applied, since the last reset.
    delta: (f64, f64),
    delta_events: u64,
    absolute_events: u64,
    /// Where `drawn` and the display point were at the last reset.
    since: Option<(Point, Point)>,
    latency_ms: Vec<f64>,
    seed_changes: u64,
    /// The display points the tap set, their extremes since the reset.
    display_min: Option<Point>,
    display_max: Option<Point>,
}

struct Shared {
    picture: Option<Picture>,
    displays: HashMap<u32, Shown>,
    state: State,
    /// The holder when Passthrough came on, and whether a Takeover has
    /// shown since: a live display enters before Core starts its Takeover.
    entered: Option<Holder>,
    saw_takeover: bool,
    hidden: bool,
    disassociated: bool,
    display_point: Option<Point>,
    reported: Option<Instant>,
    /// When the picture's window bounds were last read.
    frame_read: Option<Instant>,
    /// When and where the last leave put the pointer back: the cursor
    /// guard leaves that alone for `LEAVE_SETTLES`.
    last_leave: Option<(Instant, Point)>,
    /// When a move that could enter was last declined in the log.
    declined_noted: Option<Instant>,
    stats: Stats,
}

static SHARED: LazyLock<Mutex<Shared>> = LazyLock::new(|| {
    Mutex::new(Shared {
        picture: None,
        displays: HashMap::new(),
        state: State::Off,
        entered: None,
        saw_takeover: false,
        hidden: false,
        disassociated: false,
        display_point: None,
        reported: None,
        frame_read: None,
        last_leave: None,
        declined_noted: None,
        stats: Stats::default(),
    })
});

/// Wakes the watch when Passthrough comes on.
static WAKE: Condvar = Condvar::new();

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

/// The tap, to enable it again after macOS disables it.
struct Tap(objc2_core_foundation::CFRetained<objc2_core_foundation::CFMachPort>);
// A mach port is a kernel object; enabling the tap works from any thread.
unsafe impl Send for Tap {}
unsafe impl Sync for Tap {}
static TAP: OnceLock<Tap> = OnceLock::new();

fn tap_on() -> bool {
    TAP.get().is_some_and(|t| CGEvent::tap_is_enabled(&t.0))
}

impl Shared {
    fn geometry(&self) -> Option<Geometry> {
        let picture = self.picture?;
        Some(Geometry {
            picture: picture.rect(),
            display: super::cg::display_bounds(picture.display),
        })
    }

    /// The geometry an end uses: the last one known, even with no picture.
    fn last_geometry(&self) -> Geometry {
        self.geometry().unwrap_or(Geometry {
            picture: Rect::new(0.0, 0.0, 0.0, 0.0),
            display: Rect::new(0.0, 0.0, 0.0, 0.0),
        })
    }

    fn holder(&self) -> Holder {
        let Some(picture) = self.picture else {
            return Holder::Blocked;
        };
        if picture.blocked {
            return Holder::Blocked;
        }
        self.displays
            .get(&picture.display)
            .map_or(Holder::Blocked, |d| d.holder)
    }

    fn conditions(&self, button_held: bool) -> Option<Conditions> {
        let picture = self.picture?;
        Some(Conditions {
            display: picture.display,
            holder: self.holder(),
            input_grant: super::real_input::in_use(),
            keyboard_borrow: self
                .displays
                .get(&picture.display)
                .is_some_and(|d| d.keyboard_borrow),
            button_held,
            // The watch ends Passthrough on a lock; the tap reads it only
            // on the move that would enter, where it costs one call.
            screen_locked: false,
        })
    }
}

/// Install the tap and the watch, once Accessibility is on, after the
/// private press's tap so this one runs first. Nothing without the flag.
pub fn install() {
    use objc2_core_foundation::{CFMachPort, CFRunLoop, kCFRunLoopDefaultMode};
    use objc2_core_graphics::{CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement};
    if !enabled() {
        return;
    }
    log::info!("passthrough: spike on (AGENTSCREEN_PROTO_PASSTHROUGH)");
    background_cursor();
    // A warp holds back local mouse events for 0.25 s by default.
    #[allow(deprecated)]
    let _ = objc2_core_graphics::CGSetLocalEventsSuppressionInterval(0.0);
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
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            CGEvent::tap_enable(&tap, true);
            let _ = TAP.set(Tap(tap));
            CFRunLoop::run();
        });
    if let Err(error) = spawned {
        log::warn!("passthrough: no tap thread: {error}");
    }
    let _ = std::thread::Builder::new()
        .name("passthrough-watch".into())
        .spawn(watch);
}

/// Let this app hide the cursor while another app is in front:
/// `CGDisplayHideCursor` alone works only for the front app.
fn background_cursor() {
    type MainConnection = unsafe extern "C" fn() -> i32;
    type SetProperty = unsafe extern "C" fn(
        i32,
        i32,
        *const objc2_core_foundation::CFString,
        *const objc2_core_foundation::CFType,
    ) -> i32;
    unsafe {
        let path = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
        let lib = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
        if lib.is_null() {
            return;
        }
        let main = libc::dlsym(lib, c"SLSMainConnectionID".as_ptr());
        let set = libc::dlsym(lib, c"SLSSetConnectionProperty".as_ptr());
        if main.is_null() || set.is_null() {
            log::warn!("passthrough: no SLSSetConnectionProperty; the cursor may not hide");
            return;
        }
        let main: MainConnection = std::mem::transmute(main);
        let set: SetProperty = std::mem::transmute(set);
        let connection = main();
        let key = objc2_core_foundation::CFString::from_static_str("SetsCursorInBackground");
        let yes = objc2_core_foundation::CFBoolean::new(true);
        let error = set(
            connection,
            connection,
            &*key as *const _,
            (yes as &objc2_core_foundation::CFType) as *const _,
        );
        if error != 0 {
            log::warn!("passthrough: SetsCursorInBackground failed ({error})");
        }
    }
}

// MARK: The tap

unsafe extern "C-unwind" fn seen(
    _proxy: objc2_core_graphics::CGEventTapProxy,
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
    let cg = unsafe { event.as_ref() };
    let tag = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    if tag == OWN_TAG || tag == super::real_input::TAG {
        return event.as_ptr();
    }
    let tapped = Instant::now();
    refresh_frame(kind);
    let mut s = shared();
    let Some(g) = s.geometry() else {
        if s.state.is_on() {
            end_locked(&mut s, Leave::ViewerCollapsed);
        }
        return event.as_ptr();
    };
    let (effects, swallow) = if s.state.is_on() {
        (on_event(&mut s, kind, cg, &g), false)
    } else {
        match off_event(&mut s, kind, cg, &g) {
            Some(decided) => decided,
            None => return event.as_ptr(),
        }
    };
    apply(&mut s, &effects, Some(cg), tapped);
    if s.state.is_on() {
        report(&mut s, kind);
    }
    if swallow {
        std::ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

/// Read the Viewer window's bounds again while Off, for a press or scroll
/// at once and for a move at most every `FRAME_EVERY`: the picture the
/// main thread published at its last paint is stale once the Viewer moved
/// without repainting, and a press on the real picture then went by.
/// Outside the lock: the window list call asks WindowServer.
fn refresh_frame(kind: CGEventType) {
    use CGEventType as T;
    let entry = matches!(
        kind,
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown | T::ScrollWheel
    );
    if !entry && kind != T::MouseMoved {
        return;
    }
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
    let bounds = super::cg::window_bounds(window);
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
    let me = std::process::id() as i32;
    let Some((_, above)) = super::cg::over(window) else {
        return Some("the Viewer's window is not on screen".into());
    };
    for w in above {
        if w.pid == me && w.layer >= super::native::BORDER_LEVEL as i64 {
            continue;
        }
        if w.alpha <= 0.0 {
            continue;
        }
        let menu =
            w.layer == super::native::LEVEL_POP_UP_MENU as i64 && !w.on_agent_screen && w.pid != me;
        let covers = w.bounds.contains((at.x, at.y));
        if menu || covers {
            return Some(format!(
                "{} {} (pid {}, window {}, layer {}, {:?})",
                if menu {
                    "a menu is open:"
                } else {
                    "a window covers it:"
                },
                w.owner,
                w.pid,
                w.id,
                w.layer,
                w.bounds
            ));
        }
    }
    None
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
    let by = match input {
        None => "hover",
        Some(Input::Press) => "press",
        Some(Input::Scroll) => "scroll",
    };
    log::debug!("passthrough: a {by} at {at:?} stays off: {why}");
}

/// While Off: the move that enters, or the press or scroll that enters a
/// live display. None lets the event go on untouched.
fn off_event(
    s: &mut Shared,
    kind: CGEventType,
    cg: &CGEvent,
    g: &Geometry,
) -> Option<(Vec<Effect>, bool)> {
    use CGEventType as T;
    let at = CGEvent::location(Some(cg));
    let at = Point::new(at.x, at.y);
    let input = match kind {
        T::MouseMoved => None,
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown => Some(Input::Press),
        T::ScrollWheel => Some(Input::Scroll),
        _ => return None,
    };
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
    let picture = s.picture?;
    let holder = s.holder();
    // Hover never enters a live display; a refused holder never enters:
    // skip the window list call for both.
    if input.is_none() && holder == Holder::Live {
        return None;
    }
    if !holder.operable() {
        declined(s, input, at, &format!("the display is {holder:?}"));
        return None;
    }
    if let Some(why) = obstruction(picture.window, at) {
        declined(s, input, at, &why);
        return None;
    }
    // Another button already down: the observer runs after this tap, so
    // this press isn't counted yet.
    let mut c = s.conditions(super::real_input::user_button_down())?;
    c.screen_locked = super::cg::screen_locked();
    let decided = match input {
        None => s.state.enter(at, g, &c),
        Some(input) => s.state.input(input, at, g, &c),
    };
    match decided {
        Ok(effects) => {
            s.entered = Some(holder);
            s.saw_takeover = holder == Holder::Takeover;
            s.stats.enters += 1;
            s.stats.awaiting_enter_layer = true;
            s.stats.enter_layer = None;
            s.stats.last_enter = Some(json!({
                "pointer": [at.x, at.y],
                "holder": format!("{holder:?}"),
                "by": match input {
                    None => "hover",
                    Some(Input::Press) => "press",
                    Some(Input::Scroll) => "scroll",
                },
                "displayPoint": point_json(rules::map(at, g)),
            }));
            log::info!(
                "passthrough: on display {} by {:?} at {at:?}",
                picture.display,
                input
            );
            WAKE.notify_all();
            Some((effects, input.is_some()))
        }
        Err(refusal) => {
            log::debug!("passthrough: refused: {refusal:?}");
            None
        }
    }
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
                note_leave(s, Leave::Exited, drawn_after(drawn, delta), &effects);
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

fn drawn_after(drawn: Point, delta: Point) -> Point {
    Point::new(drawn.x + delta.x, drawn.y + delta.y)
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
    if !edge && s.reported.is_some_and(|at| now - at < REPORT_EVERY) {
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
    dispatch2::DispatchQueue::main().exec_async(move || {
        super::native::send(super::native::Native::ViewerInput { display, held });
    });
}

// MARK: Effects

/// Interpret the model's effects in order. `event` is the tapped event,
/// None for a forced end, which has no event to stamp.
fn apply(s: &mut Shared, effects: &[Effect], event: Option<&CGEvent>, tapped: Instant) {
    let mut warped = None;
    for effect in effects {
        match *effect {
            Effect::Disassociate => {
                super::real_input::associate_mouse(false);
                s.disassociated = true;
            }
            Effect::Reassociate => {
                super::real_input::associate_mouse(true);
                s.disassociated = false;
                // Associating again puts the cursor on whole points: a
                // forced end, with no tapped event to carry the place on,
                // left it up to 2 device px off `drawn`. A move posted
                // there lands on the fraction, as a tapped move does.
                if event.is_none()
                    && let Some(p) = warped
                {
                    post_move(p);
                }
            }
            Effect::HideSystemCursor => {
                if !s.hidden {
                    let _ = objc2_core_graphics::CGDisplayHideCursor(super::cg::main_display());
                    s.hidden = true;
                }
            }
            Effect::ShowSystemCursor => {
                if s.hidden {
                    let _ = objc2_core_graphics::CGDisplayShowCursor(super::cg::main_display());
                    s.hidden = false;
                }
            }
            Effect::StartTakeover(display) => {
                dispatch2::DispatchQueue::main().exec_async(move || {
                    super::native::send(super::native::Native::ScreenTouched { display });
                });
            }
            Effect::SetEventLocation(p) => {
                if let Some(event) = event {
                    CGEvent::set_location(Some(event), CGPoint::new(p.x, p.y));
                }
            }
            Effect::WarpTo(p) => {
                warped = Some(p);
                let _ = objc2_core_graphics::CGWarpMouseCursorPosition(CGPoint::new(p.x, p.y));
                if s.state.is_on() {
                    s.display_point = Some(p);
                    note_display_point(&mut s.stats, p);
                } else {
                    s.display_point = None;
                }
            }
            Effect::DrawCursor(p) => layer::schedule(Some(p), tapped),
            Effect::ClearDrawnCursor => layer::schedule(None, tapped),
            Effect::Deliver(_, p) => {
                if let Some(event) = event
                    && let Some(copy) = CGEvent::new_copy(Some(event))
                {
                    CGEvent::set_location(Some(&copy), CGPoint::new(p.x, p.y));
                    CGEvent::set_integer_value_field(
                        Some(&copy),
                        CGEventField::EventSourceUserData,
                        OWN_TAG,
                    );
                    CGEvent::post(
                        objc2_core_graphics::CGEventTapLocation::HIDEventTap,
                        Some(&copy),
                    );
                }
            }
        }
    }
}

/// A mouse move at `p`, marked as this module's, so the taps let it by.
fn post_move(p: Point) {
    let Some(event) = CGEvent::new_mouse_event(
        None,
        CGEventType::MouseMoved,
        CGPoint::new(p.x, p.y),
        objc2_core_graphics::CGMouseButton::Left,
    ) else {
        return;
    };
    CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, OWN_TAG);
    CGEvent::post(
        objc2_core_graphics::CGEventTapLocation::HIDEventTap,
        Some(&event),
    );
}

fn note_display_point(stats: &mut Stats, p: Point) {
    let min = stats.display_min.get_or_insert(p);
    min.x = min.x.min(p.x);
    min.y = min.y.min(p.y);
    let max = stats.display_max.get_or_insert(p);
    max.x = max.x.max(p.x);
    max.y = max.y.max(p.y);
}

fn note_leave(s: &mut Shared, why: Leave, drawn: Point, effects: &[Effect]) {
    let warp = effects.iter().find_map(|e| match e {
        Effect::WarpTo(p) => Some(*p),
        _ => None,
    });
    let leave = json!({
        "why": format!("{why:?}"),
        "drawn": point_json(drawn),
        "warp": warp.map(point_json),
        "ms": super::activity::now_ms(),
    });
    log::info!("passthrough: off ({why:?}) at {warp:?}");
    s.last_leave = Some((Instant::now(), warp.unwrap_or(drawn)));
    s.stats.leaves.push(leave);
    if s.stats.leaves.len() > 32 {
        s.stats.leaves.remove(0);
    }
    s.entered = None;
    s.saw_takeover = false;
}

/// The one exit path for a forced end, with the lock held.
fn end_locked(s: &mut Shared, why: Leave) {
    let State::On { drawn, .. } = s.state else {
        return;
    };
    let g = s.last_geometry();
    let effects = s.state.end(why, &g);
    note_leave(s, why, drawn, &effects);
    apply(s, &effects, None, Instant::now());
}

/// End Passthrough for `why`, from any thread: `debugPassthrough end`
/// stands in for a lock or an Input Grant, which a test can't cause.
pub fn end(why: &str) -> Result<(), String> {
    let why = match why {
        "lock" => Leave::ScreenLocked,
        "grant" => Leave::InputGrant,
        "borrow" => Leave::KeyboardBorrow,
        "collapse" => Leave::ViewerCollapsed,
        other => {
            return Err(format!(
                "no forced end {other:?}: lock, grant, borrow or collapse"
            ));
        }
    };
    end_locked(&mut shared(), why);
    Ok(())
}

/// What the cursor guard does with the cursor at `at` on an Agent Display.
pub enum Guard {
    /// Passthrough holds the pointer there on purpose: leave it, and keep
    /// the last good place.
    Hold,
    /// A leave just put the pointer back at this point, and the guard may
    /// have read it before the warp landed: leave it, and take this as the
    /// last good place, never the place from before Passthrough came on.
    Left(Point),
}

/// The cursor guard asks before it pulls the cursor off an Agent Display.
pub fn guard(at: (f64, f64)) -> Option<Guard> {
    if !enabled() {
        return None;
    }
    let s = shared();
    if let Some(display) = s.state.display()
        && super::cg::display_bounds(display).contains(at)
    {
        return Some(Guard::Hold);
    }
    match s.last_leave {
        Some((when, back)) if when.elapsed() < LEAVE_SETTLES => Some(Guard::Left(back)),
        _ => None,
    }
}

/// The user is working on a display through the Viewer: Passthrough is
/// on, or went off moments ago. An app they clicked there comes to the
/// front by their own click, and needs no reminder of where it is.
pub fn user_is_there() -> bool {
    if !enabled() {
        return false;
    }
    let s = shared();
    s.state.is_on()
        || s.last_leave
            .is_some_and(|(when, _)| when.elapsed() < Duration::from_secs(2))
}

// MARK: What the main thread publishes

thread_local! {
    /// The Viewer's NSWindow, for `debug_resize`.
    static VIEWER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The Viewer shows `display` in `content` of `window` (an NSWindow), or
/// nothing. Called on the main thread on every paint and display change.
pub fn publish_picture(
    window: Option<&objc2_app_kit::NSWindow>,
    content: Option<[f64; 4]>,
    display: Option<u32>,
    blocked: bool,
) {
    if !enabled() {
        return;
    }
    if let Some(window) = window {
        VIEWER.with(|v| v.set(window as *const _ as usize));
    }
    let picture = match (window, content, display) {
        (Some(window), Some(content), Some(display)) => {
            let f = window.frame();
            let top = super::native::primary_height() - (f.origin.y + f.size.height);
            Some(Picture {
                window: window.windowNumber() as u32,
                frame: Rect::new(f.origin.x, top, f.size.width, f.size.height),
                content,
                display,
                blocked,
            })
        }
        _ => None,
    };
    let mut s = shared();
    s.frame_read = Some(Instant::now());
    if s.state.is_on() {
        let on = s.state.display();
        let held = super::real_input::user_button_down();
        let moved = s.picture.zip(picture).is_some_and(|(a, b)| {
            let (a, b) = (a.rect(), b.rect());
            (a.x, a.y, a.width, a.height) != (b.x, b.y, b.width, b.height)
        });
        let why = match picture {
            None => Some(Leave::ViewerCollapsed),
            Some(p) if Some(p.display) != on => Some(Leave::ViewerSwitched),
            Some(p) if p.blocked => Some(Leave::NotOperable),
            // A release must not land off a picture that moved under the
            // drag (the model's `release`).
            Some(_) if moved && held => Some(Leave::ViewerCollapsed),
            _ => None,
        };
        if let Some(why) = why {
            // The leave warps by the picture the drag was on.
            end_locked(&mut s, why);
        }
    }
    s.picture = picture;
}

/// Who holds each Agent Display, from the shell's observer of Core.
pub fn publish_displays(displays: HashMap<u32, Shown>) {
    if !enabled() {
        return;
    }
    let mut s = shared();
    if let Some(on) = s.state.display() {
        let now = displays.get(&on).copied();
        if now.is_some_and(|d| d.holder == Holder::Takeover) {
            s.saw_takeover = true;
        }
        let why = match now {
            None => Some(Leave::DisplayEnded),
            Some(d) if d.holder == Holder::Review && s.entered != Some(Holder::Review) => {
                Some(Leave::DisplayEnded)
            }
            Some(d) if d.keyboard_borrow => Some(Leave::KeyboardBorrow),
            Some(d) if d.holder == Holder::Live && s.saw_takeover => Some(Leave::TakeoverEnded),
            _ => None,
        };
        if let Some(why) = why {
            end_locked(&mut s, why);
        }
    }
    s.displays = displays;
}

/// The Takeover of `display` ended: the user's pointer leaves a display an
/// agent works on again.
pub fn takeover_ended(display: u32) {
    if !enabled() {
        return;
    }
    let mut s = shared();
    if s.state.display() == Some(display) {
        end_locked(&mut s, Leave::TakeoverEnded);
    }
}

// MARK: The watch

/// Ends Passthrough when a condition goes while no event comes, and keeps
/// the picture's place current when the Viewer moves without a repaint.
/// Sleeps while Off.
fn watch() {
    loop {
        let window = {
            let mut s = shared();
            while !s.state.is_on() {
                s = WAKE.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            s.picture.map(|p| p.window)
        };
        std::thread::sleep(WATCH_EVERY);
        let bounds = window.and_then(super::cg::window_bounds);
        let locked = super::cg::screen_locked();
        let grant = super::real_input::in_use();
        let mut s = shared();
        if !s.state.is_on() {
            continue;
        }
        if grant {
            end_locked(&mut s, Leave::InputGrant);
            continue;
        }
        if locked {
            end_locked(&mut s, Leave::ScreenLocked);
            continue;
        }
        if let (Some(bounds), Some(picture)) = (bounds, s.picture.as_mut()) {
            let moved = (bounds.x, bounds.y) != (picture.frame.x, picture.frame.y);
            picture.frame = Rect::new(
                bounds.x,
                bounds.y,
                picture.frame.width,
                picture.frame.height,
            );
            if moved && super::real_input::user_button_down() {
                end_locked(&mut s, Leave::ViewerCollapsed);
            }
        }
    }
}

// MARK: The cursor layer

mod layer {
    use super::Point;
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSBackingStoreType, NSColor, NSCursor, NSImageView, NSPanel, NSWindowCollectionBehavior,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use std::cell::RefCell;
    use std::sync::Mutex;
    use std::time::Instant;

    /// Above the Red Glow and the Input Bar, so `cg::above` never takes
    /// it for a window over the picture.
    const LEVEL: isize = super::super::native::BORDER_LEVEL + 10;

    struct Slot {
        at: Option<Point>,
        tapped: Option<Instant>,
        pending: bool,
    }

    static SLOT: Mutex<Slot> = Mutex::new(Slot {
        at: None,
        tapped: None,
        pending: false,
    });

    struct Layer {
        panel: Retained<NSPanel>,
        view: Retained<NSImageView>,
        seed: Option<i32>,
        read_at: Option<Instant>,
        hot: NSPoint,
        size: NSSize,
    }

    thread_local! {
        static LAYER: RefCell<Option<Layer>> = const { RefCell::new(None) };
    }

    /// What the layer last drew: the hot spot in global top-left points,
    /// the hot spot in the image, the image's size, the backing scale.
    #[derive(Clone, Copy, Default)]
    pub struct Drawn {
        pub at: Option<Point>,
        pub hot: (f64, f64),
        pub size: (f64, f64),
        pub scale: f64,
    }

    pub static DRAWN: Mutex<Drawn> = Mutex::new(Drawn {
        at: None,
        hot: (0.0, 0.0),
        size: (0.0, 0.0),
        scale: 0.0,
    });

    /// Draw at `at` (None: stop drawing) from any thread. Moves coalesce:
    /// the main thread draws the latest.
    pub fn schedule(at: Option<Point>, tapped: Instant) {
        let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        slot.at = at;
        slot.tapped = Some(tapped);
        if slot.pending {
            return;
        }
        slot.pending = true;
        dispatch2::DispatchQueue::main().exec_async(run);
    }

    fn run() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let (at, tapped) = {
            let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
            slot.pending = false;
            (slot.at, slot.tapped.take())
        };
        draw(at, mtm);
        if let (Some(_), Some(tapped)) = (at, tapped) {
            let ms = tapped.elapsed().as_secs_f64() * 1000.0;
            let mut s = super::shared();
            let latency = &mut s.stats.latency_ms;
            latency.push(ms);
            if latency.len() > 4096 {
                latency.remove(0);
            }
            if s.stats.awaiting_enter_layer {
                s.stats.awaiting_enter_layer = false;
                s.stats.enter_layer = DRAWN.lock().ok().and_then(|d| d.at);
            }
        }
    }

    /// Draw the system cursor's image with its hot spot at `at`, or hide.
    pub fn draw(at: Option<Point>, mtm: MainThreadMarker) {
        LAYER.with(|l| {
            let mut l = l.borrow_mut();
            let Some(at) = at else {
                if let Some(layer) = l.as_ref() {
                    layer.panel.orderOut(None);
                }
                if let Ok(mut d) = DRAWN.lock() {
                    d.at = None;
                }
                return;
            };
            let layer = l.get_or_insert_with(|| build(mtm));
            refresh_image(layer);
            let scale = layer.panel.backingScaleFactor().max(1.0);
            // The hot spot on a device pixel.
            let snap = |v: f64| (v * scale).round() / scale;
            let left = snap(at.x - layer.hot.x);
            let top = snap(at.y - layer.hot.y);
            let cocoa_y = super::super::native::primary_height() - top - layer.size.height;
            layer
                .panel
                .setFrame_display(NSRect::new(NSPoint::new(left, cocoa_y), layer.size), false);
            if !layer.panel.isVisible() {
                layer.panel.orderFrontRegardless();
            }
            if let Ok(mut d) = DRAWN.lock() {
                *d = Drawn {
                    at: Some(Point::new(left + layer.hot.x, top + layer.hot.y)),
                    hot: (layer.hot.x, layer.hot.y),
                    size: (layer.size.width, layer.size.height),
                    scale,
                };
            }
        });
    }

    fn build(mtm: MainThreadMarker) -> Layer {
        let size = NSSize::new(32.0, 32.0);
        let frame = NSRect::new(NSPoint::ZERO, size);
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        panel.setLevel(LEVEL);
        panel.setHidesOnDeactivate(false);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setIgnoresMouseEvents(true);
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let view = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
        panel.setContentView(Some(&view));
        Layer {
            panel,
            view,
            seed: None,
            read_at: None,
            hot: NSPoint::ZERO,
            size,
        }
    }

    /// The cursor's seed, which WindowServer changes with the cursor's
    /// image. None when SkyLight has no such call: the image is read again
    /// every 100 ms instead.
    fn seed() -> Option<i32> {
        type Seed = unsafe extern "C" fn() -> i32;
        static CALL: std::sync::OnceLock<Option<Seed>> = std::sync::OnceLock::new();
        let call = CALL.get_or_init(|| unsafe {
            let path = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
            let lib = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
            if lib.is_null() {
                return None;
            }
            let f = libc::dlsym(lib, c"SLSCurrentCursorSeed".as_ptr());
            (!f.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, Seed>(f))
        });
        call.map(|f| unsafe { f() })
    }

    fn refresh_image(layer: &mut Layer) {
        let seed = seed();
        let stale = match seed {
            Some(seed) => layer.seed != Some(seed),
            None => layer
                .read_at
                .is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(100)),
        };
        if !stale {
            return;
        }
        if layer.seed.is_some() {
            super::shared().stats.seed_changes += 1;
        }
        layer.seed = seed;
        layer.read_at = Some(Instant::now());
        // The system-wide cursor, which the app under the hidden pointer
        // sets; `currentCursor` is only this app's.
        #[allow(deprecated)]
        let cursor = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
        let image = cursor.image();
        let size = image.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        layer.view.setFrame(NSRect::new(NSPoint::ZERO, size));
        layer.view.setImage(Some(&image));
        layer.hot = cursor.hotSpot();
        layer.size = size;
    }
}

/// `debugShow passthrough-cursor`: draw the cursor layer at `at`, global
/// top-left points, for `ms`, with Passthrough off.
pub fn preview_cursor(at: (f64, f64), ms: u64) {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    layer::draw(Some(Point::new(at.0, at.1)), mtm);
    super::native::main_after(Duration::from_millis(ms), move || {
        if !shared().state.is_on()
            && let Some(mtm) = objc2::MainThreadMarker::new()
        {
            layer::draw(None, mtm);
        }
    });
}

// MARK: Tests

fn point_json(p: Point) -> Value {
    json!([p.x, p.y])
}

fn rect_json(r: Rect) -> Value {
    json!([r.x, r.y, r.width, r.height])
}

/// `debugPassthrough`: the state, what the layer drew, and the measures
/// since the last `reset`.
pub fn debug(action: Option<&str>) -> Value {
    let mut s = shared();
    if action == Some("reset") {
        let since = match s.state {
            State::On { drawn, .. } => s.display_point.map(|d| (drawn, d)),
            State::Off => None,
        };
        s.stats = Stats {
            enters: s.stats.enters,
            since,
            ..Stats::default()
        };
    }
    let g = s.geometry();
    let drawn = match s.state {
        State::On { drawn, .. } => Some(drawn),
        State::Off => None,
    };
    let layer = layer::DRAWN.lock().map(|d| *d).unwrap_or_default();
    let mut latency = s.stats.latency_ms.clone();
    latency.sort_by(f64::total_cmp);
    let pick = |q: f64| {
        (!latency.is_empty()).then(|| latency[((latency.len() - 1) as f64 * q).round() as usize])
    };
    let displays: Vec<Value> = super::cg::active_displays()
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "bounds": rect_json(super::cg::display_bounds(id)),
                "closet": super::cg::is_closet(id),
                "agent": super::cg::is_agent_screen(id),
                "ours": s.displays.contains_key(&id),
            })
        })
        .collect();
    #[allow(deprecated)]
    let visible = objc2_core_graphics::CGCursorIsVisible();
    json!({
        "enabled": enabled(),
        "tap": tap_on(),
        "state": if s.state.is_on() { "on" } else { "off" },
        "display": s.state.display(),
        "holder": format!("{:?}", s.holder()),
        "drawn": drawn.map(point_json),
        "displayPoint": s.display_point.map(point_json),
        "picture": g.map(|g| rect_json(g.picture)),
        "displayBounds": g.map(|g| rect_json(g.display)),
        "hidden": s.hidden,
        "disassociated": s.disassociated,
        "enters": s.stats.enters,
        "lastEnter": s.stats.last_enter,
        "enterLayer": s.stats.enter_layer.map(point_json),
        "leaves": s.stats.leaves,
        "layer": {
            "at": layer.at.map(point_json),
            "hot": [layer.hot.0, layer.hot.1],
            "size": [layer.size.0, layer.size.1],
            "scale": layer.scale,
            "seedChanges": s.stats.seed_changes,
        },
        "delta": [s.stats.delta.0, s.stats.delta.1],
        "deltaEvents": s.stats.delta_events,
        "absoluteEvents": s.stats.absolute_events,
        "since": s.stats.since.map(|(d, p)| json!({ "drawn": point_json(d), "displayPoint": point_json(p) })),
        "displayMin": s.stats.display_min.map(point_json),
        "displayMax": s.stats.display_max.map(point_json),
        "latencyMs": {
            "count": latency.len(),
            "p50": pick(0.5),
            "p95": pick(0.95),
            "max": latency.last(),
        },
        "displays": displays,
        "cursorVisible": visible,
    })
}

/// `debugPassthrough resize`: the Viewer's size, its top-left corner kept,
/// for the speed measure at several picture scales.
pub fn debug_resize(width: f64, height: f64) -> Result<(), String> {
    let window = VIEWER.with(|v| v.get());
    if window == 0 {
        return Err("the Viewer has no window yet".into());
    }
    let window = unsafe { &*(window as *const objc2_app_kit::NSWindow) };
    let f = window.frame();
    let top = f.origin.y + f.size.height;
    // After the GPUI update this runs in: a GPUI window resized inside one
    // never hears of it, and kept laying the picture out at its old size.
    super::native::set_frame_later(
        window,
        objc2_foundation::NSRect::new(
            objc2_foundation::NSPoint::new(f.origin.x, top - height),
            objc2_foundation::NSSize::new(width, height),
        ),
    );
    Ok(())
}
