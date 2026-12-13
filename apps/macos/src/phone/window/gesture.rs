//! Touch gestures as left-mouse and trackpad-scroll events on a phone's
//! macOS window. Points are global screen points computed against
//! `window_bounds`, the window's bounds when the caller looked it up.

use super::super::ScrollPhase;
use super::guard::{Routed, focus_window};
use super::post::{
    Poster, alloc_click_group, begin_click_group, current_click_group, end_click_group,
    fresh_routing_bounds, resolve_scroll_bounds,
};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::phone::ScrollDirection;
use objc2_core_graphics::CGEventType;
use std::thread;
use std::time::Duration;

/// Real-time pointer down for direct Viewer mouse forwarding.
pub(super) fn pointer_down(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    click_count: i64,
) -> Result<(), String> {
    focus_window(target, Routed::Pointer)?;
    let post = Poster::fresh(target, window_bounds);
    let group = begin_click_group(target, post.resolved());
    post.mouse(CGEventType::MouseMoved, at, 0, None)?;
    post.mouse(
        CGEventType::LeftMouseDown,
        at,
        click_count.max(1),
        Some(group),
    )
}

/// Real-time pointer drag for direct Viewer mouse forwarding.
pub(super) fn pointer_drag(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
) -> Result<(), String> {
    let (group, resolved) =
        current_click_group(target, || fresh_routing_bounds(target, window_bounds));
    Poster::new(target, window_bounds, resolved).mouse(
        CGEventType::LeftMouseDragged,
        at,
        1,
        Some(group),
    )
}

/// Real-time pointer up for direct Viewer mouse forwarding.
pub(super) fn pointer_up(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    click_count: i64,
) -> Result<(), String> {
    let (group, resolved) = end_click_group(target, || fresh_routing_bounds(target, window_bounds));
    Poster::new(target, window_bounds, resolved).mouse(
        CGEventType::LeftMouseUp,
        at,
        click_count.max(1),
        Some(group),
    )
}

/// Move to `at` and press, hold for `hold`, then release, as click
/// `click_state` of a fresh click group.
fn press(post: &Poster, at: (f64, f64), click_state: i64, hold: Duration) -> Result<(), String> {
    let group = alloc_click_group();
    post.mouse(CGEventType::LeftMouseDown, at, click_state, Some(group))?;
    thread::sleep(hold);
    post.mouse(CGEventType::LeftMouseUp, at, click_state, Some(group))
}

pub(super) fn tap(target: WindowTarget, window_bounds: Rect, at: (f64, f64)) -> Result<(), String> {
    focus_window(target, Routed::Pointer)?;
    let post = Poster::fresh(target, window_bounds);
    post.mouse(CGEventType::MouseMoved, at, 0, None)?;
    press(&post, at, 1, Duration::from_millis(28))
}

pub(super) fn double_tap(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
) -> Result<(), String> {
    focus_window(target, Routed::Pointer)?;
    let post = Poster::fresh(target, window_bounds);
    post.mouse(CGEventType::MouseMoved, at, 0, None)?;
    press(&post, at, 1, Duration::from_millis(24))?;
    thread::sleep(Duration::from_millis(40));
    press(&post, at, 2, Duration::from_millis(24))
}

pub(super) fn long_press(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    duration_ms: u64,
) -> Result<(), String> {
    focus_window(target, Routed::Pointer)?;
    let post = Poster::fresh(target, window_bounds);
    post.mouse(CGEventType::MouseMoved, at, 0, None)?;
    let hold = Duration::from_millis(duration_ms.clamp(300, 5000));
    press(&post, at, 1, hold)
}

pub(super) fn swipe(
    target: WindowTarget,
    window_bounds: Rect,
    from: (f64, f64),
    to: (f64, f64),
    duration_ms: u64,
) -> Result<(), String> {
    focus_window(target, Routed::Pointer)?;
    let post = Poster::fresh(target, window_bounds);
    let group = alloc_click_group();
    post.mouse(CGEventType::MouseMoved, from, 0, None)?;
    post.mouse(CGEventType::LeftMouseDown, from, 1, Some(group))?;
    let steps = u32::try_from((duration_ms / 16).clamp(8, 36)).unwrap_or(36);
    let step_delay = Duration::from_millis((duration_ms / u64::from(steps)).max(8));
    for i in 1..=steps {
        let t = f64::from(i) / f64::from(steps);
        let pt = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        post.mouse(CGEventType::LeftMouseDragged, pt, 1, Some(group))?;
        thread::sleep(step_delay);
    }
    post.mouse(CGEventType::LeftMouseUp, to, 1, Some(group))
}

/// Send a single continuous trackpad scroll event directly to `target` at `at`.
/// Positive `dy` scrolls content down (finger swipe down / reveal content above);
/// negative `dy` scrolls content up (reveal content below).
pub(super) fn scroll_wheel(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    (dx, dy): (f64, f64),
    phase: ScrollPhase,
) -> Result<(), String> {
    focus_window(target, Routed::Pointer)?;
    let resolved = resolve_scroll_bounds(target, phase, || {
        fresh_routing_bounds(target, window_bounds)
    });
    Poster::new(target, window_bounds, resolved).scroll(at, dx, dy, phase)
}

/// Perform a smooth phased trackpad scroll burst (`Began -> Changed × N -> Ended`).
///
/// On macOS iPhone Mirroring, continuous scroll-wheel events scroll lists and
/// switch Home Screen pages cleanly without ever clicking or grabbing app icons
/// (unlike `LeftMouseDragged`).
pub(super) fn scroll_burst(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    direction: ScrollDirection,
    amount: u32,
) -> Result<(), String> {
    let amount = amount.clamp(1, 15);
    let steps = (amount * 2).clamp(6, 22);
    let total_px = 120.0 + f64::from(amount) * 42.0;
    let step_px = total_px / f64::from(steps);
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
    focus_window(target, Routed::Pointer)?;
    let post = Poster::fresh(target, window_bounds);
    post.mouse(CGEventType::MouseMoved, at, 0, None)?;
    post.scroll(at, dx * 0.4, dy * 0.4, ScrollPhase::Began)?;
    thread::sleep(Duration::from_millis(10));
    for _ in 0..steps {
        post.scroll(at, dx, dy, ScrollPhase::Changed)?;
        thread::sleep(Duration::from_millis(10));
    }
    post.scroll(at, 0.0, 0.0, ScrollPhase::Ended)
}
