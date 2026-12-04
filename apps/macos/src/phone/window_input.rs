//! Background SkyLight input targeting a specific macOS window (used by
//! macOS iPhone Mirroring and Xcode iOS Simulator) without moving the user's
//! cursor or stealing their front application.

use crate::mac::ax;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::phone::ScrollDirection;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
    CGMouseButton, CGScrollEventUnit,
};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn SSPostEventToPid(pid: i32, event: &CGEvent, authenticate: bool) -> bool;
    fn SSEventSetWindowLocation(event: &CGEvent, point: CGPoint) -> bool;
    fn SSEventSetIntegerField(event: &CGEvent, field: u32, value: i64) -> bool;
    fn SSFocusWithoutRaise(pid: i32, window: u32) -> bool;
}

/// Phase of a continuous trackpad scroll gesture, matching AppKit / CoreGraphics
/// `CGScrollPhase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollPhase {
    None = 0,
    Began = 1,
    Changed = 2,
    Ended = 4,
}

/// The last window focused for phone input: pid, window id, when, and the
/// activation count then.
type LastFocus = Option<(i32, u32, Instant, u64)>;

fn last_focus() -> &'static Mutex<LastFocus> {
    static FOCUS: OnceLock<Mutex<LastFocus>> = OnceLock::new();
    FOCUS.get_or_init(|| Mutex::new(None))
}

/// Map phone screenshot coordinates `(x, y)` into global macOS screen points
/// inside `content_bounds`.
pub fn phone_to_window_point(
    coord: (f64, f64),
    screen_size: (u32, u32),
    content_bounds: Rect,
) -> (f64, f64) {
    let sw = screen_size.0.max(1) as f64;
    let sh = screen_size.1.max(1) as f64;
    let u = (coord.0 / sw).clamp(0.0, 1.0);
    let v = (coord.1 / sh).clamp(0.0, 1.0);
    (
        content_bounds.x + u * content_bounds.width,
        content_bounds.y + v * content_bounds.height,
    )
}

const FRONT_APP: &str = "the phone's window belongs to the app that is in front on the user's screen, so input would reach the user's window; wait until the user switches to another app, then retry";
const OTHER_WINDOW_FOCUSED: &str = "another window of the phone's app has key focus, so input would reach or take the user's window; ask the user to click the phone's window once, or close the other window, then retry";

thread_local! {
    /// Set while the input on this thread is the user's own, from the
    /// phone's Viewer (`as_user`).
    static USER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with its input to phone windows counted as the user's: their
/// click or key in the phone's Viewer. The phone's app being in front on
/// their screen is then no reason to refuse it, as the input is theirs and
/// goes to the phone's own window. The user had iPhone Mirroring in front
/// after opening it, and every Viewer button did nothing.
pub fn as_user<T>(f: impl FnOnce() -> T) -> T {
    USER.with(|u| u.set(true));
    let out = f();
    USER.with(|u| u.set(false));
    out
}

/// Whether the phone's app in front on the user's screen refuses this
/// input: an agent's, not the user's own (`as_user`).
fn front_refuses(pid: i32) -> bool {
    !USER.with(std::cell::Cell::get) && crate::mac::input::is_front(pid)
}

/// Refuse input that would reach the user rather than the phone's window
/// (ADR 0001): iPhone Mirroring and Simulator.app windows sit on the user's
/// screen, so their app may be the one the user is using, or another of its
/// windows (a second Simulator device) may hold its key focus. The user's
/// own input from the Viewer may go to an app in front (`as_user`), never
/// to another of its windows.
fn ensure_background(target: WindowTarget) -> Result<(), String> {
    if front_refuses(target.pid) {
        return Err(FRONT_APP.into());
    }
    if let Some(focused) = ax::focused_window_id(target.pid)
        && focused != target.window_id
    {
        return Err(OTHER_WINDOW_FOCUSED.into());
    }
    Ok(())
}

/// The check input to `target` passes first, for a test phone standing in
/// for a window-backed one.
pub fn guard(target: WindowTarget) -> Result<(), String> {
    ensure_background(target)
}

/// Ask SkyLight to route background events to `target` without raising it,
/// after [`ensure_background`] says the input stays off the user's windows.
/// Pointer input skips the focus lookup and the 24 ms settle pause when we
/// focused this window within 400 ms, so rapid Viewer clicks, drags and
/// trackpad scrolls stay zero-latency; keys are checked every time, since
/// they go to the app's key window whatever window number they carry.
fn focus_window(target: WindowTarget, keys: bool) -> Result<(), String> {
    let now = Instant::now();
    let mut last = last_focus().lock().unwrap_or_else(|e| e.into_inner());
    // An activation in between (the user switched apps or windows) voids
    // the shortcut: the focus lookup runs again.
    let activations = crate::mac::input::activations();
    let recent = last.is_some_and(|(p, w, at, seen)| {
        p == target.pid
            && w == target.window_id
            && seen == activations
            && now.duration_since(at) < Duration::from_millis(400)
    });
    if recent && !keys && !crate::mac::input::is_front(target.pid) {
        // The target app is in the background, so its focused window cannot
        // change without activating it (which increments `activations` and
        // voids `recent`).
    } else {
        ensure_background(target)?;
    }
    *last = Some((target.pid, target.window_id, now, activations));
    drop(last);
    if !recent && unsafe { SSFocusWithoutRaise(target.pid, target.window_id) } {
        thread::sleep(Duration::from_millis(24));
    }
    Ok(())
}

fn stamp_and_post(
    event: &CGEvent,
    global_pt: (f64, f64),
    window_bounds: Rect,
    target: WindowTarget,
    authenticate: bool,
) {
    let local = (global_pt.0 - window_bounds.x, global_pt.1 - window_bounds.y);
    let window = target.window_id as i64;
    unsafe {
        SSEventSetIntegerField(event, 40, target.pid as i64);
        SSEventSetIntegerField(event, 51, window);
        SSEventSetIntegerField(event, 91, window);
        SSEventSetIntegerField(event, 92, window);
        SSEventSetWindowLocation(event, CGPoint::new(local.0, local.1));
        if !SSPostEventToPid(target.pid, event, authenticate) {
            CGEvent::post_to_pid(target.pid, Some(event));
        }
    }
}

fn post_mouse(
    target: WindowTarget,
    window_bounds: Rect,
    kind: CGEventType,
    at: (f64, f64),
    click_state: i64,
) -> Result<(), String> {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let event = CGEvent::new_mouse_event(
        source.as_deref(),
        kind,
        CGPoint::new(at.0, at.1),
        CGMouseButton::Left,
    )
    .ok_or("could not create CGEvent")?;
    unsafe {
        SSEventSetIntegerField(&event, 1, click_state);
        SSEventSetIntegerField(&event, 3, CGMouseButton::Left.0 as i64);
    }
    stamp_and_post(&event, at, window_bounds, target, false);
    Ok(())
}

/// Real-time pointer down for direct Viewer mouse forwarding.
pub fn pointer_down(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    click_count: i64,
) -> Result<(), String> {
    focus_window(target, false)?;
    post_mouse(target, window_bounds, CGEventType::MouseMoved, at, 0)?;
    post_mouse(
        target,
        window_bounds,
        CGEventType::LeftMouseDown,
        at,
        click_count.max(1),
    )
}

/// Real-time pointer drag for direct Viewer mouse forwarding.
pub fn pointer_drag(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
) -> Result<(), String> {
    post_mouse(target, window_bounds, CGEventType::LeftMouseDragged, at, 1)
}

/// Real-time pointer up for direct Viewer mouse forwarding.
pub fn pointer_up(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    click_count: i64,
) -> Result<(), String> {
    post_mouse(
        target,
        window_bounds,
        CGEventType::LeftMouseUp,
        at,
        click_count.max(1),
    )
}

pub fn tap(target: WindowTarget, window_bounds: Rect, at: (f64, f64)) -> Result<(), String> {
    focus_window(target, false)?;
    post_mouse(target, window_bounds, CGEventType::MouseMoved, at, 0)?;
    post_mouse(target, window_bounds, CGEventType::LeftMouseDown, at, 1)?;
    thread::sleep(Duration::from_millis(28));
    post_mouse(target, window_bounds, CGEventType::LeftMouseUp, at, 1)?;
    Ok(())
}

pub fn double_tap(target: WindowTarget, window_bounds: Rect, at: (f64, f64)) -> Result<(), String> {
    focus_window(target, false)?;
    post_mouse(target, window_bounds, CGEventType::MouseMoved, at, 0)?;
    post_mouse(target, window_bounds, CGEventType::LeftMouseDown, at, 1)?;
    thread::sleep(Duration::from_millis(24));
    post_mouse(target, window_bounds, CGEventType::LeftMouseUp, at, 1)?;
    thread::sleep(Duration::from_millis(40));
    post_mouse(target, window_bounds, CGEventType::LeftMouseDown, at, 2)?;
    thread::sleep(Duration::from_millis(24));
    post_mouse(target, window_bounds, CGEventType::LeftMouseUp, at, 2)?;
    Ok(())
}

pub fn long_press(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    duration_ms: u64,
) -> Result<(), String> {
    focus_window(target, false)?;
    post_mouse(target, window_bounds, CGEventType::MouseMoved, at, 0)?;
    post_mouse(target, window_bounds, CGEventType::LeftMouseDown, at, 1)?;
    thread::sleep(Duration::from_millis(duration_ms.clamp(300, 5000)));
    post_mouse(target, window_bounds, CGEventType::LeftMouseUp, at, 1)?;
    Ok(())
}

pub fn swipe(
    target: WindowTarget,
    window_bounds: Rect,
    from: (f64, f64),
    to: (f64, f64),
    duration_ms: u64,
) -> Result<(), String> {
    focus_window(target, false)?;
    post_mouse(target, window_bounds, CGEventType::MouseMoved, from, 0)?;
    post_mouse(target, window_bounds, CGEventType::LeftMouseDown, from, 1)?;
    let steps = ((duration_ms / 16).clamp(8, 36)) as usize;
    let step_delay = Duration::from_millis((duration_ms / steps as u64).max(8));
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let pt = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        post_mouse(target, window_bounds, CGEventType::LeftMouseDragged, pt, 1)?;
        thread::sleep(step_delay);
    }
    post_mouse(target, window_bounds, CGEventType::LeftMouseUp, to, 1)?;
    Ok(())
}

/// Send a single continuous trackpad scroll event directly to `target` at `at`.
/// Positive `dy` scrolls content down (finger swipe down / reveal content above);
/// negative `dy` scrolls content up (reveal content below).
pub fn scroll_wheel(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    dx: f64,
    dy: f64,
    phase: ScrollPhase,
) -> Result<(), String> {
    focus_window(target, false)?;
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let ix = dx.round() as i32;
    let iy = dy.round() as i32;
    let event =
        CGEvent::new_scroll_wheel_event2(source.as_deref(), CGScrollEventUnit::Pixel, 2, iy, ix, 0)
            .ok_or("could not create scroll CGEvent")?;
    CGEvent::set_location(Some(&event), CGPoint::new(at.0, at.1));
    CGEvent::set_integer_value_field(Some(&event), CGEventField::ScrollWheelEventIsContinuous, 1);
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::ScrollWheelEventPointDeltaAxis1,
        iy as i64,
    );
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::ScrollWheelEventPointDeltaAxis2,
        ix as i64,
    );
    CGEvent::set_double_value_field(
        Some(&event),
        CGEventField::ScrollWheelEventFixedPtDeltaAxis1,
        dy,
    );
    CGEvent::set_double_value_field(
        Some(&event),
        CGEventField::ScrollWheelEventFixedPtDeltaAxis2,
        dx,
    );
    if phase != ScrollPhase::None {
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::ScrollWheelEventScrollPhase,
            phase as i64,
        );
    }
    stamp_and_post(&event, at, window_bounds, target, false);
    Ok(())
}

/// Perform a smooth phased trackpad scroll burst (`Began -> Changed × N -> Ended`).
///
/// On macOS iPhone Mirroring, continuous scroll-wheel events scroll lists and
/// switch Home Screen pages cleanly without ever clicking or grabbing app icons
/// (unlike `LeftMouseDragged`).
pub fn scroll_burst(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    direction: ScrollDirection,
    amount: u32,
) -> Result<(), String> {
    let steps = (amount.clamp(1, 15) * 2).clamp(6, 22) as usize;
    let total_px = 120.0 + (amount.clamp(1, 15) as f64) * 42.0;
    let step_px = total_px / steps as f64;
    let (dx, dy) = match direction {
        // ScrollDown = view lower content (two-finger swipe up -> negative Y delta).
        ScrollDirection::Down => (0.0, -step_px),
        // ScrollUp = view higher content (two-finger swipe down -> positive Y delta).
        ScrollDirection::Up => (0.0, step_px),
        // ScrollRight = view content to the right (two-finger swipe left -> negative X delta).
        ScrollDirection::Right => (-step_px, 0.0),
        // ScrollLeft = view content to the left (two-finger swipe right -> positive X delta).
        ScrollDirection::Left => (step_px, 0.0),
    };
    focus_window(target, false)?;
    post_mouse(target, window_bounds, CGEventType::MouseMoved, at, 0)?;
    scroll_wheel(
        target,
        window_bounds,
        at,
        dx * 0.4,
        dy * 0.4,
        ScrollPhase::Began,
    )?;
    thread::sleep(Duration::from_millis(10));
    for _ in 0..steps {
        scroll_wheel(target, window_bounds, at, dx, dy, ScrollPhase::Changed)?;
        thread::sleep(Duration::from_millis(10));
    }
    scroll_wheel(target, window_bounds, at, 0.0, 0.0, ScrollPhase::Ended)?;
    Ok(())
}

/// Invoke an app's menu item matching `cmd_char` (e.g. `"1"`, `"2"`, `"3"`) and
/// `cmd_modifiers` (`0` = ⌘ only) via Accessibility `AXPress`.
///
/// Works completely in the background without stealing focus and works across
/// all macOS UI languages (since it matches the shortcut key, not localized text).
pub fn press_menu_shortcut(target: WindowTarget, cmd_char: &str, cmd_modifiers: i64) -> bool {
    // A menu command acts on the app's key window: guard both front-app
    // ownership and focused-window identity so neither agent input nor a
    // Viewer click can fire a menu command on another window of the app.
    if ensure_background(target).is_err() {
        return false;
    }
    let app = ax::application(target.pid);
    let Some(menu_bar) = ax::element_attribute(&app, "AXMenuBar") else {
        return false;
    };
    for bar_item in ax::elements_attribute(&menu_bar, "AXChildren") {
        for menu in ax::elements_attribute(&bar_item, "AXChildren") {
            if press_matching_item_in_menu(&menu, cmd_char, cmd_modifiers, 0) {
                return true;
            }
        }
    }
    false
}

fn press_matching_item_in_menu(
    menu: &objc2_application_services::AXUIElement,
    cmd_char: &str,
    cmd_modifiers: i64,
    depth: usize,
) -> bool {
    if depth > 2 {
        return false;
    }
    for item in ax::elements_attribute(menu, "AXChildren") {
        if let Some(ch) = ax::string_attribute(&item, "AXMenuItemCmdChar")
            && ch.eq_ignore_ascii_case(cmd_char)
        {
            let mods = ax::attribute(&item, "AXMenuItemCmdModifiers")
                .and_then(|v| {
                    v.downcast_ref::<objc2_core_foundation::CFNumber>()
                        .and_then(|n| n.as_i64())
                })
                .unwrap_or(0);
            if mods == cmd_modifiers {
                return ax::try_action(&item, "AXPress");
            }
        }
        // Recurse into submenus if present.
        for sub in ax::elements_attribute(&item, "AXChildren") {
            if press_matching_item_in_menu(&sub, cmd_char, cmd_modifiers, depth + 1) {
                return true;
            }
        }
    }
    false
}

pub fn key_chord(
    target: WindowTarget,
    window_bounds: Rect,
    keycode: u16,
    flags: CGEventFlags,
) -> Result<(), String> {
    focus_window(target, true)?;
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let down = CGEvent::new_keyboard_event(source.as_deref(), keycode, true)
        .ok_or("could not create key-down CGEvent")?;
    CGEvent::set_flags(Some(&down), flags);
    stamp_and_post(&down, window_bounds.mid(), window_bounds, target, true);
    thread::sleep(Duration::from_millis(20));
    let up = CGEvent::new_keyboard_event(source.as_deref(), keycode, false)
        .ok_or("could not create key-up CGEvent")?;
    CGEvent::set_flags(Some(&up), flags);
    stamp_and_post(&up, window_bounds.mid(), window_bounds, target, true);
    Ok(())
}

pub fn type_text(target: WindowTarget, window_bounds: Rect, text: &str) -> Result<(), String> {
    focus_window(target, true)?;
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let center = window_bounds.mid();
    for ch in text.chars() {
        // The user may bring the phone's app to the front mid-string.
        if front_refuses(target.pid) {
            return Err(FRONT_APP.into());
        }
        if ch == '\n' {
            key_chord(target, window_bounds, 36, CGEventFlags::empty())?;
            continue;
        }
        let mut utf16 = [0u16; 2];
        let slice = ch.encode_utf16(&mut utf16);
        let down = CGEvent::new_keyboard_event(source.as_deref(), 0, true)
            .ok_or("could not create text CGEvent")?;
        unsafe {
            CGEvent::keyboard_set_unicode_string(Some(&down), slice.len() as _, slice.as_ptr());
        }
        stamp_and_post(&down, center, window_bounds, target, true);
        let up = CGEvent::new_keyboard_event(source.as_deref(), 0, false)
            .ok_or("could not create text-up CGEvent")?;
        unsafe {
            CGEvent::keyboard_set_unicode_string(Some(&up), slice.len() as _, slice.as_ptr());
        }
        stamp_and_post(&up, center, window_bounds, target, true);
        thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}
