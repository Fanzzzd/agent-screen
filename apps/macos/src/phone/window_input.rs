//! Background SkyLight input targeting a specific macOS window (used by
//! macOS iPhone Mirroring and Xcode iOS Simulator) without moving the user's
//! cursor or stealing their front application.

use super::WarnThrottle;
use crate::mac::ax;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::phone::ScrollDirection;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
    CGMouseButton, CGScrollEventUnit,
};
use std::collections::HashMap;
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

    /// Per-thread cached HID `CGEventSource` so pointer, scroll, and keyboard
    /// forwarding avoid allocating a fresh event source on every packet.
    static EVENT_SOURCE: std::cell::RefCell<Option<CFRetained<CGEventSource>>> =
        const { std::cell::RefCell::new(None) };
}

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}

fn cached_event_source() -> Option<CFRetained<CGEventSource>> {
    EVENT_SOURCE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
            if source.is_none() {
                warn_throttle().warn(
                    "cg-event-source",
                    "window_input: CGEventSource::new(HIDSystemState) returned None; synthetic events will use default source",
                );
            } else {
                warn_throttle().clear("cg-event-source");
            }
            *borrow = source;
        }
        borrow.clone()
    })
}

/// Run `f` with its input to phone windows counted as the user's: their
/// click or key in the phone's Viewer. The phone's app being in front on
/// their screen is then no reason to refuse it, as the input is theirs and
/// goes to the phone's own window. The user had iPhone Mirroring in front
/// after opening it, and every Viewer button did nothing.
pub fn as_user<T>(f: impl FnOnce() -> T) -> T {
    struct ResetUser(bool);
    impl Drop for ResetUser {
        fn drop(&mut self) {
            USER.with(|u| u.set(self.0));
        }
    }
    let prev = USER.with(|u| u.replace(true));
    let _guard = ResetUser(prev);
    f()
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

/// Whether `focus_window` may skip the synchronous AX `focused_window_id`
/// check for pointer/scroll input: allowed when we verified this exact window
/// within 400 ms with no app activation in between AND either the app is in
/// the background or the input is the user's own Viewer input (`as_user`).
fn can_skip_focus_check(recent: bool, keys: bool, as_user: bool, is_front: bool) -> bool {
    recent && !keys && (as_user || !is_front)
}

/// Ask SkyLight to route background events to `target` without raising it,
/// after [`ensure_background`] says the input stays off the user's windows.
/// Pointer input skips the focus lookup and the 45 ms settle pause when we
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
    let is_user = USER.with(std::cell::Cell::get);
    let is_front = crate::mac::input::is_front(target.pid);
    if can_skip_focus_check(recent, keys, is_user, is_front) {
        // Either the target app is in the background (so its focused window
        // cannot change without incrementing `activations`) or this is a
        // continuous user-driven Viewer pointer/scroll stream already verified
        // within 400 ms.
    } else {
        ensure_background(target)?;
    }
    if recent {
        *last = Some((target.pid, target.window_id, now, activations));
        return Ok(());
    }
    drop(last);
    let focused = unsafe { SSFocusWithoutRaise(target.pid, target.window_id) };
    if focused {
        warn_throttle().clear(&format!("focus:{}:{}", target.pid, target.window_id));
        *last_focus().lock().unwrap_or_else(|e| e.into_inner()) =
            Some((target.pid, target.window_id, now, activations));
        thread::sleep(Duration::from_millis(45));
    } else if is_front {
        // Expected by design: `SSFocusWithoutRaise` intentionally leaves the
        // front app alone (e.g. `as_user` clicking into a front Mirroring window).
        *last_focus().lock().unwrap_or_else(|e| e.into_inner()) =
            Some((target.pid, target.window_id, now, activations));
    } else {
        warn_throttle().warn(
            &format!("focus:{}:{}", target.pid, target.window_id),
            &format!(
                "window_input: SSFocusWithoutRaise returned false for background pid={} window={}",
                target.pid, target.window_id
            ),
        );
    }
    Ok(())
}

/// Give every synthetic phone window event a real monotonic uptime timestamp
/// (as `mac::input::stamp_time` does). A zero timestamp makes macOS AppKit /
/// `ScreenContinuity` drop clicks or miscompute touch duration and scroll velocity.
fn stamp_time(event: &CGEvent) {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
    }
    let now = unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) };
    CGEvent::set_timestamp(Some(event), now);
}

/// Tracks monotonic click-group IDs (field 58) and per-gesture routing bounds
/// so every Down/Drag/Up of one gesture shares a single group ID and avoids
/// per-tick `CGWindowListCopyWindowInfo` IPC.
#[derive(Default)]
struct ClickGroups {
    next: i64,
    active: HashMap<(i32, u32), (i64, Rect)>,
}

impl ClickGroups {
    fn alloc(&mut self) -> i64 {
        if self.next <= 0 {
            self.next = 1;
        }
        let g = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        g
    }

    fn begin(&mut self, target: WindowTarget, resolved_bounds: Rect) -> i64 {
        let g = self.alloc();
        self.active
            .insert((target.pid, target.window_id), (g, resolved_bounds));
        g
    }

    fn current_or_begin(
        &mut self,
        target: WindowTarget,
        resolve_bounds: impl FnOnce() -> Rect,
    ) -> (i64, Rect) {
        let key = (target.pid, target.window_id);
        if let Some(&entry) = self.active.get(&key) {
            entry
        } else {
            let b = resolve_bounds();
            let g = self.begin(target, b);
            (g, b)
        }
    }

    #[cfg(test)]
    fn end(&mut self, target: WindowTarget, resolve_bounds: impl FnOnce() -> Rect) -> (i64, Rect) {
        self.active
            .remove(&(target.pid, target.window_id))
            .unwrap_or_else(|| (self.alloc(), resolve_bounds()))
    }
}

fn click_groups() -> &'static Mutex<ClickGroups> {
    static GROUPS: OnceLock<Mutex<ClickGroups>> = OnceLock::new();
    GROUPS.get_or_init(|| Mutex::new(ClickGroups::default()))
}

fn alloc_click_group() -> i64 {
    click_groups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .alloc()
}

fn begin_click_group(target: WindowTarget, resolved_bounds: Rect) -> i64 {
    click_groups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin(target, resolved_bounds)
}

fn current_click_group(target: WindowTarget, resolve_bounds: impl FnOnce() -> Rect) -> (i64, Rect) {
    let key = (target.pid, target.window_id);
    {
        let g = click_groups().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&entry) = g.active.get(&key) {
            return entry;
        }
    }
    let fresh = resolve_bounds();
    click_groups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .current_or_begin(target, || fresh)
}

fn end_click_group(target: WindowTarget, resolve_bounds: impl FnOnce() -> Rect) -> (i64, Rect) {
    let popped = click_groups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active
        .remove(&(target.pid, target.window_id));
    if let Some(entry) = popped {
        return entry;
    }
    let fresh = resolve_bounds();
    let g = alloc_click_group();
    (g, fresh)
}

/// Caches resolved window routing bounds across continuous trackpad scroll
/// phases (`Began -> Changed* -> Ended`) so 120 Hz scroll streams query
/// `CGWindowListCopyWindowInfo` once per gesture instead of every tick.
#[derive(Default)]
struct ScrollBoundsCache {
    active: HashMap<(i32, u32), Rect>,
}

impl ScrollBoundsCache {
    #[cfg(test)]
    fn resolve(
        &mut self,
        target: WindowTarget,
        phase: ScrollPhase,
        resolve_bounds: impl FnOnce() -> Rect,
    ) -> Rect {
        let key = (target.pid, target.window_id);
        match phase {
            ScrollPhase::Began => {
                let b = resolve_bounds();
                self.active.insert(key, b);
                b
            }
            ScrollPhase::Changed => {
                if let Some(&b) = self.active.get(&key) {
                    b
                } else {
                    resolve_bounds()
                }
            }
            ScrollPhase::Ended => self.active.remove(&key).unwrap_or_else(resolve_bounds),
            ScrollPhase::None => {
                self.active.remove(&key);
                resolve_bounds()
            }
        }
    }
}

fn resolve_scroll_bounds(
    target: WindowTarget,
    phase: ScrollPhase,
    resolve_bounds: impl FnOnce() -> Rect,
) -> Rect {
    static CACHE: OnceLock<Mutex<ScrollBoundsCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(ScrollBoundsCache::default()));
    let key = (target.pid, target.window_id);
    match phase {
        ScrollPhase::Began => {
            let fresh = resolve_bounds();
            cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active
                .insert(key, fresh);
            fresh
        }
        ScrollPhase::Changed => {
            if let Some(&cached) = cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active
                .get(&key)
            {
                return cached;
            }
            resolve_bounds()
        }
        ScrollPhase::Ended => cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .remove(&key)
            .unwrap_or_else(resolve_bounds),
        ScrollPhase::None => {
            cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active
                .remove(&key);
            resolve_bounds()
        }
    }
}

fn fresh_routing_bounds(target: WindowTarget, fallback: Rect) -> Rect {
    let key = format!("routing-bounds:{}:{}", target.pid, target.window_id);
    match crate::mac::cg::routing_window_bounds(target) {
        Some(bounds) => {
            warn_throttle().clear(&key);
            bounds
        }
        None => {
            warn_throttle().warn(
                &key,
                &format!(
                    "window_input: routing_window_bounds returned None for pid={} window={}; falling back to snapshot bounds {:?}",
                    target.pid, target.window_id, fallback
                ),
            );
            fallback
        }
    }
}

/// Convert a global point computed against `snapshot_bounds` into a
/// window-local offset.
fn to_local_point(global_at: (f64, f64), snapshot_bounds: Rect) -> (f64, f64) {
    (
        global_at.0 - snapshot_bounds.x,
        global_at.1 - snapshot_bounds.y,
    )
}

/// Derive both global and window-local coordinates from a window-local offset
/// and ONE fresh `routing_window_bounds` lookup so moving the window never
/// shifts or desyncs global vs local coordinates.
fn resolve_event_points(local: (f64, f64), fresh_bounds: Rect) -> ((f64, f64), (f64, f64)) {
    let global = (fresh_bounds.x + local.0, fresh_bounds.y + local.1);
    (global, local)
}

fn stamp_and_post_with_bounds(
    event: &CGEvent,
    local_pt: (f64, f64),
    resolved_bounds: Rect,
    target: WindowTarget,
    authenticate: bool,
) {
    let (global, local) = resolve_event_points(local_pt, resolved_bounds);
    CGEvent::set_location(Some(event), CGPoint::new(global.0, global.1));
    let window = target.window_id as i64;
    stamp_time(event);
    unsafe {
        let mut field_ok = true;
        field_ok &= SSEventSetIntegerField(event, 40, target.pid as i64);
        field_ok &= SSEventSetIntegerField(event, 51, window);
        field_ok &= SSEventSetIntegerField(event, 91, window);
        field_ok &= SSEventSetIntegerField(event, 92, window);
        let loc_ok = SSEventSetWindowLocation(event, CGPoint::new(local.0, local.1));
        if !field_ok || !loc_ok {
            warn_throttle().warn(
                "skylight-stamp",
                &format!(
                    "window_input: SkyLight event stamping failed (fields_ok={field_ok}, window_loc_ok={loc_ok}) for pid={} window={}",
                    target.pid, target.window_id
                ),
            );
        }
        if !SSPostEventToPid(target.pid, event, authenticate) {
            warn_throttle().warn(
                "skylight-post",
                &format!(
                    "window_input: SkyLight SSPostEventToPid unavailable for pid={} window={}; falling back to CGEvent::post_to_pid",
                    target.pid, target.window_id
                ),
            );
            CGEvent::post_to_pid(target.pid, Some(event));
        }
    }
}

fn build_mouse_event(
    source: Option<&CGEventSource>,
    kind: CGEventType,
    at: (f64, f64),
    click_state: i64,
    click_group: Option<i64>,
) -> Result<CFRetained<CGEvent>, String> {
    let event =
        CGEvent::new_mouse_event(source, kind, CGPoint::new(at.0, at.1), CGMouseButton::Left)
            .ok_or("could not create CGEvent")?;
    // Clear inherited live HID modifiers (Cmd/Ctrl/Option/Shift) so holding a
    // shortcut on the Mac never corrupts background phone input.
    CGEvent::set_flags(Some(&event), CGEventFlags::empty());
    unsafe {
        let mut ok = true;
        ok &= SSEventSetIntegerField(&event, 1, click_state);
        ok &= SSEventSetIntegerField(&event, 3, CGMouseButton::Left.0 as i64);
        ok &= SSEventSetIntegerField(&event, 7, 3);
        if let Some(group) = click_group {
            ok &= SSEventSetIntegerField(&event, 58, group);
        }
        if !ok {
            warn_throttle().warn(
                "skylight-mouse-fields",
                "window_input: SkyLight SSEventSetIntegerField unavailable while building mouse event",
            );
        }
    }
    Ok(event)
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
fn post_mouse_with_bounds(
    source: Option<&CGEventSource>,
    target: WindowTarget,
    snapshot_bounds: Rect,
    resolved_bounds: Rect,
    kind: CGEventType,
    at: (f64, f64),
    click_state: i64,
    click_group: Option<i64>,
) -> Result<(), String> {
    let local = to_local_point(at, snapshot_bounds);
    let event = build_mouse_event(source, kind, at, click_state, click_group)?;
    stamp_and_post_with_bounds(&event, local, resolved_bounds, target, false);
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
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    let group = begin_click_group(target, resolved);
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::MouseMoved,
        at,
        0,
        None,
    )?;
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseDown,
        at,
        click_count.max(1),
        Some(group),
    )
}

/// Real-time pointer drag for direct Viewer mouse forwarding.
pub fn pointer_drag(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
) -> Result<(), String> {
    let source = cached_event_source();
    let (group, resolved) =
        current_click_group(target, || fresh_routing_bounds(target, window_bounds));
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseDragged,
        at,
        1,
        Some(group),
    )
}

/// Real-time pointer up for direct Viewer mouse forwarding.
pub fn pointer_up(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    click_count: i64,
) -> Result<(), String> {
    let source = cached_event_source();
    let (group, resolved) = end_click_group(target, || fresh_routing_bounds(target, window_bounds));
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseUp,
        at,
        click_count.max(1),
        Some(group),
    )
}

pub fn tap(target: WindowTarget, window_bounds: Rect, at: (f64, f64)) -> Result<(), String> {
    focus_window(target, false)?;
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    let group = alloc_click_group();
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::MouseMoved,
        at,
        0,
        None,
    )?;
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseDown,
        at,
        1,
        Some(group),
    )?;
    thread::sleep(Duration::from_millis(28));
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseUp,
        at,
        1,
        Some(group),
    )?;
    Ok(())
}

pub fn double_tap(target: WindowTarget, window_bounds: Rect, at: (f64, f64)) -> Result<(), String> {
    focus_window(target, false)?;
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    let first = alloc_click_group();
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::MouseMoved,
        at,
        0,
        None,
    )?;
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseDown,
        at,
        1,
        Some(first),
    )?;
    thread::sleep(Duration::from_millis(24));
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseUp,
        at,
        1,
        Some(first),
    )?;
    thread::sleep(Duration::from_millis(40));
    let second = alloc_click_group();
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseDown,
        at,
        2,
        Some(second),
    )?;
    thread::sleep(Duration::from_millis(24));
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseUp,
        at,
        2,
        Some(second),
    )?;
    Ok(())
}

pub fn long_press(
    target: WindowTarget,
    window_bounds: Rect,
    at: (f64, f64),
    duration_ms: u64,
) -> Result<(), String> {
    focus_window(target, false)?;
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    let group = alloc_click_group();
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::MouseMoved,
        at,
        0,
        None,
    )?;
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseDown,
        at,
        1,
        Some(group),
    )?;
    thread::sleep(Duration::from_millis(duration_ms.clamp(300, 5000)));
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseUp,
        at,
        1,
        Some(group),
    )?;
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
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    let group = alloc_click_group();
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::MouseMoved,
        from,
        0,
        None,
    )?;
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseDown,
        from,
        1,
        Some(group),
    )?;
    let steps = ((duration_ms / 16).clamp(8, 36)) as usize;
    let step_delay = Duration::from_millis((duration_ms / steps as u64).max(8));
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let pt = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        post_mouse_with_bounds(
            source.as_deref(),
            target,
            window_bounds,
            resolved,
            CGEventType::LeftMouseDragged,
            pt,
            1,
            Some(group),
        )?;
        thread::sleep(step_delay);
    }
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::LeftMouseUp,
        to,
        1,
        Some(group),
    )?;
    Ok(())
}

fn build_scroll_event(
    source: Option<&CGEventSource>,
    at: (f64, f64),
    dx: f64,
    dy: f64,
    phase: ScrollPhase,
) -> Result<CFRetained<CGEvent>, String> {
    let ix = dx.round() as i32;
    let iy = dy.round() as i32;
    let event = CGEvent::new_scroll_wheel_event2(source, CGScrollEventUnit::Pixel, 2, iy, ix, 0)
        .ok_or("could not create scroll CGEvent")?;
    CGEvent::set_flags(Some(&event), CGEventFlags::empty());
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
    Ok(event)
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
fn scroll_wheel_with_bounds(
    source: Option<&CGEventSource>,
    target: WindowTarget,
    snapshot_bounds: Rect,
    resolved_bounds: Rect,
    at: (f64, f64),
    dx: f64,
    dy: f64,
    phase: ScrollPhase,
) -> Result<(), String> {
    let local = to_local_point(at, snapshot_bounds);
    let event = build_scroll_event(source, at, dx, dy, phase)?;
    stamp_and_post_with_bounds(&event, local, resolved_bounds, target, false);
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
    let source = cached_event_source();
    let resolved = resolve_scroll_bounds(target, phase, || {
        fresh_routing_bounds(target, window_bounds)
    });
    scroll_wheel_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        at,
        dx,
        dy,
        phase,
    )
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
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    post_mouse_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        CGEventType::MouseMoved,
        at,
        0,
        None,
    )?;
    scroll_wheel_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        at,
        dx * 0.4,
        dy * 0.4,
        ScrollPhase::Began,
    )?;
    thread::sleep(Duration::from_millis(10));
    for _ in 0..steps {
        scroll_wheel_with_bounds(
            source.as_deref(),
            target,
            window_bounds,
            resolved,
            at,
            dx,
            dy,
            ScrollPhase::Changed,
        )?;
        thread::sleep(Duration::from_millis(10));
    }
    scroll_wheel_with_bounds(
        source.as_deref(),
        target,
        window_bounds,
        resolved,
        at,
        0.0,
        0.0,
        ScrollPhase::Ended,
    )?;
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
    if let Err(reason) = ensure_background(target) {
        log::debug!(
            "window_input: menu shortcut Cmd+{cmd_char} blocked for pid={} window={}: {reason}",
            target.pid,
            target.window_id
        );
        return false;
    }
    let app = ax::application(target.pid);
    let Some(menu_bar) = ax::element_attribute(&app, "AXMenuBar") else {
        log::warn!(
            "window_input: AXMenuBar unavailable for pid={} (Cmd+{cmd_char}); falling back to key_chord",
            target.pid
        );
        return false;
    };
    let mut matched_but_failed = false;
    for bar_item in ax::elements_attribute(&menu_bar, "AXChildren") {
        for menu in ax::elements_attribute(&bar_item, "AXChildren") {
            match press_matching_item_in_menu(&menu, cmd_char, cmd_modifiers, 0) {
                MenuPressOutcome::Pressed => return true,
                MenuPressOutcome::PressFailed => matched_but_failed = true,
                MenuPressOutcome::NotFound => {}
            }
        }
    }
    if matched_but_failed {
        log::warn!(
            "window_input: AXPress failed on menu shortcut Cmd+{cmd_char} (mods={cmd_modifiers}) for pid={}; falling back to key_chord",
            target.pid
        );
    } else {
        log::warn!(
            "window_input: menu shortcut Cmd+{cmd_char} (mods={cmd_modifiers}) not found in AXMenuBar for pid={}; falling back to key_chord",
            target.pid
        );
    }
    false
}

enum MenuPressOutcome {
    Pressed,
    PressFailed,
    NotFound,
}

fn press_matching_item_in_menu(
    menu: &objc2_application_services::AXUIElement,
    cmd_char: &str,
    cmd_modifiers: i64,
    depth: usize,
) -> MenuPressOutcome {
    if depth > 2 {
        return MenuPressOutcome::NotFound;
    }
    let mut press_failed = false;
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
                if ax::try_action(&item, "AXPress") {
                    return MenuPressOutcome::Pressed;
                }
                press_failed = true;
            }
        }
        // Recurse into submenus if present.
        for sub in ax::elements_attribute(&item, "AXChildren") {
            match press_matching_item_in_menu(&sub, cmd_char, cmd_modifiers, depth + 1) {
                MenuPressOutcome::Pressed => return MenuPressOutcome::Pressed,
                MenuPressOutcome::PressFailed => press_failed = true,
                MenuPressOutcome::NotFound => {}
            }
        }
    }
    if press_failed {
        MenuPressOutcome::PressFailed
    } else {
        MenuPressOutcome::NotFound
    }
}

fn post_key_chord_inline(
    source: Option<&CGEventSource>,
    target: WindowTarget,
    local_center: (f64, f64),
    resolved_bounds: Rect,
    keycode: u16,
    flags: CGEventFlags,
    hold: Duration,
) -> Result<(), String> {
    let down = CGEvent::new_keyboard_event(source, keycode, true)
        .ok_or("could not create key-down CGEvent")?;
    CGEvent::set_flags(Some(&down), flags);
    stamp_and_post_with_bounds(&down, local_center, resolved_bounds, target, true);
    if !hold.is_zero() {
        thread::sleep(hold);
    }
    let up = CGEvent::new_keyboard_event(source, keycode, false)
        .ok_or("could not create key-up CGEvent")?;
    CGEvent::set_flags(Some(&up), flags);
    stamp_and_post_with_bounds(&up, local_center, resolved_bounds, target, true);
    Ok(())
}

pub fn key_chord(
    target: WindowTarget,
    window_bounds: Rect,
    keycode: u16,
    flags: CGEventFlags,
) -> Result<(), String> {
    focus_window(target, true)?;
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    let local_center = to_local_point(window_bounds.mid(), window_bounds);
    post_key_chord_inline(
        source.as_deref(),
        target,
        local_center,
        resolved,
        keycode,
        flags,
        Duration::from_millis(20),
    )
}

fn build_unicode_key_event(
    source: Option<&CGEventSource>,
    slice: &[u16],
    key_down: bool,
) -> Result<CFRetained<CGEvent>, String> {
    let event =
        CGEvent::new_keyboard_event(source, 0, key_down).ok_or("could not create text CGEvent")?;
    CGEvent::set_flags(Some(&event), CGEventFlags::empty());
    unsafe {
        CGEvent::keyboard_set_unicode_string(Some(&event), slice.len() as _, slice.as_ptr());
    }
    Ok(event)
}

/// CoreGraphics `CGEventKeyboardSetUnicodeString` guarantees up to 20 UTF-16
/// code units per key event; batching 16 units per event (matching `trycua/cua`
/// `keyboard.rs`) avoids 1-char-at-a-time IPC while never splitting UTF-16
/// surrogate pairs.
const MAX_UNICODE_CHUNK_UTF16: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
enum TypeSegment {
    Unicode(Vec<u16>),
    ReturnKey,
}

fn segment_text_utf16(text: &str) -> Vec<TypeSegment> {
    let mut out = Vec::new();
    let mut buf = Vec::with_capacity(MAX_UNICODE_CHUNK_UTF16);
    for ch in text.chars() {
        if ch == '\n' {
            if !buf.is_empty() {
                out.push(TypeSegment::Unicode(std::mem::take(&mut buf)));
            }
            out.push(TypeSegment::ReturnKey);
            continue;
        }
        let need = ch.len_utf16();
        if buf.len() + need > MAX_UNICODE_CHUNK_UTF16 && !buf.is_empty() {
            out.push(TypeSegment::Unicode(std::mem::take(&mut buf)));
        }
        let mut utf16 = [0u16; 2];
        buf.extend_from_slice(ch.encode_utf16(&mut utf16));
        if buf.len() == MAX_UNICODE_CHUNK_UTF16 {
            out.push(TypeSegment::Unicode(std::mem::take(&mut buf)));
        }
    }
    if !buf.is_empty() {
        out.push(TypeSegment::Unicode(buf));
    }
    out
}

pub fn type_text(target: WindowTarget, window_bounds: Rect, text: &str) -> Result<(), String> {
    focus_window(target, true)?;
    let source = cached_event_source();
    let resolved = fresh_routing_bounds(target, window_bounds);
    let local_center = to_local_point(window_bounds.mid(), window_bounds);
    let segments = segment_text_utf16(text);
    let total = segments.len();
    for (idx, seg) in segments.into_iter().enumerate() {
        // The user may bring the phone's app to the front mid-string.
        if front_refuses(target.pid) {
            return Err(FRONT_APP.into());
        }
        match seg {
            TypeSegment::Unicode(chunk) => {
                let down = build_unicode_key_event(source.as_deref(), &chunk, true)?;
                stamp_and_post_with_bounds(&down, local_center, resolved, target, true);
                let up = build_unicode_key_event(source.as_deref(), &chunk, false)?;
                stamp_and_post_with_bounds(&up, local_center, resolved, target, true);
            }
            TypeSegment::ReturnKey => {
                post_key_chord_inline(
                    source.as_deref(),
                    target,
                    local_center,
                    resolved,
                    36,
                    CGEventFlags::empty(),
                    Duration::from_millis(8),
                )?;
            }
        }
        if idx + 1 < total {
            thread::sleep(Duration::from_millis(8));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_events_explicitly_clear_modifier_flags() {
        let mouse = build_mouse_event(None, CGEventType::LeftMouseDown, (10.0, 20.0), 1, Some(7))
            .expect("mouse event");
        assert_eq!(CGEvent::flags(Some(&mouse)), CGEventFlags::empty());
        assert_eq!(
            CGEvent::integer_value_field(Some(&mouse), CGEventField(58)),
            7
        );

        let scroll = build_scroll_event(None, (10.0, 20.0), 0.0, -24.0, ScrollPhase::Changed)
            .expect("scroll event");
        assert_eq!(CGEvent::flags(Some(&scroll)), CGEventFlags::empty());

        let mut utf16 = [0u16; 2];
        let slice = 'a'.encode_utf16(&mut utf16);
        let key_down = build_unicode_key_event(None, slice, true).expect("unicode key down");
        let key_up = build_unicode_key_event(None, slice, false).expect("unicode key up");
        assert_eq!(CGEvent::flags(Some(&key_down)), CGEventFlags::empty());
        assert_eq!(CGEvent::flags(Some(&key_up)), CGEventFlags::empty());
    }

    #[test]
    fn click_groups_stay_constant_across_down_drag_up_and_reuse_gesture_bounds() {
        let mut groups = ClickGroups::default();
        let target = WindowTarget {
            pid: 42,
            window_id: 99,
        };
        let other = WindowTarget {
            pid: 42,
            window_id: 100,
        };
        let b1 = Rect::new(100.0, 200.0, 390.0, 844.0);
        let b_other = Rect::new(600.0, 200.0, 390.0, 844.0);

        let g1_down = groups.begin(target, b1);
        let (g1_drag1, d1_bounds) =
            groups.current_or_begin(target, || panic!("drag must reuse gesture bounds"));
        let (g1_drag2, d2_bounds) =
            groups.current_or_begin(target, || panic!("drag must reuse gesture bounds"));
        let other_down = groups.begin(other, b_other);
        let (g1_up, up_bounds) = groups.end(target, || panic!("up must reuse gesture bounds"));
        let (other_up, other_up_bounds) =
            groups.end(other, || panic!("other up must reuse gesture bounds"));

        assert_eq!(g1_down, g1_drag1);
        assert_eq!(g1_down, g1_drag2);
        assert_eq!(g1_down, g1_up);
        assert_eq!(d1_bounds, b1);
        assert_eq!(d2_bounds, b1);
        assert_eq!(up_bounds, b1);
        assert_eq!(other_down, other_up);
        assert_eq!(other_up_bounds, b_other);
        assert_ne!(g1_down, other_down);

        let b2 = Rect::new(120.0, 220.0, 390.0, 844.0);
        let g2_down = groups.begin(target, b2);
        assert!(g2_down > g1_down);
    }

    #[test]
    fn scroll_bounds_cache_resolves_once_per_trackpad_gesture() {
        let mut cache = ScrollBoundsCache::default();
        let target = WindowTarget {
            pid: 77,
            window_id: 12,
        };
        let b = Rect::new(50.0, 80.0, 400.0, 860.0);
        let mut lookups = 0usize;

        let r_began = cache.resolve(target, ScrollPhase::Began, || {
            lookups += 1;
            b
        });
        let r_chg1 = cache.resolve(target, ScrollPhase::Changed, || {
            lookups += 1;
            panic!("Changed must reuse Began bounds");
        });
        let r_chg2 = cache.resolve(target, ScrollPhase::Changed, || {
            lookups += 1;
            panic!("Changed must reuse Began bounds");
        });
        let r_end = cache.resolve(target, ScrollPhase::Ended, || {
            lookups += 1;
            panic!("Ended must reuse Began bounds");
        });
        assert_eq!(lookups, 1);
        assert_eq!(r_began, b);
        assert_eq!(r_chg1, b);
        assert_eq!(r_chg2, b);
        assert_eq!(r_end, b);

        // Discrete wheel after Ended resolves fresh bounds again.
        let b2 = Rect::new(90.0, 80.0, 400.0, 860.0);
        let r_discrete = cache.resolve(target, ScrollPhase::Changed, || {
            lookups += 1;
            b2
        });
        assert_eq!(lookups, 2);
        assert_eq!(r_discrete, b2);
    }

    #[test]
    fn utf16_batching_chunks_at_16_units_preserves_surrogate_pairs_and_splits_newlines() {
        // 35 ASCII chars -> 16 + 16 + 3.
        let ascii35 = "abcdefghijklmnopqrstuvwxyz123456789";
        let segs = segment_text_utf16(ascii35);
        assert_eq!(
            segs,
            vec![
                TypeSegment::Unicode("abcdefghijklmnop".encode_utf16().collect()),
                TypeSegment::Unicode("qrstuvwxyz123456".encode_utf16().collect()),
                TypeSegment::Unicode("789".encode_utf16().collect()),
            ]
        );

        // 15 BMP chars followed by a 2-unit emoji ('😀') must flush at 15 rather
        // than splitting the surrogate pair across the 16-unit boundary.
        let with_emoji = "123456789012345😀!";
        let segs_emoji = segment_text_utf16(with_emoji);
        assert_eq!(
            segs_emoji,
            vec![
                TypeSegment::Unicode("123456789012345".encode_utf16().collect()),
                TypeSegment::Unicode("😀!".encode_utf16().collect()),
            ]
        );

        // Inline newlines split surrounding Unicode chunks into ReturnKey steps.
        let multiline = "你好world\nsecond line\n";
        let segs_nl = segment_text_utf16(multiline);
        assert_eq!(
            segs_nl,
            vec![
                TypeSegment::Unicode("你好world".encode_utf16().collect()),
                TypeSegment::ReturnKey,
                TypeSegment::Unicode("second line".encode_utf16().collect()),
                TypeSegment::ReturnKey,
            ]
        );

        // Verify CGEvent retains all 16 UTF-16 units intact.
        let chunk16: Vec<u16> = "0123456789abcdef".encode_utf16().collect();
        assert_eq!(chunk16.len(), 16);
        let ev = build_unicode_key_event(None, &chunk16, true).expect("16-unit unicode event");
        let mut actual_len = 0;
        let mut read_back = [0u16; 20];
        unsafe {
            CGEvent::keyboard_get_unicode_string(
                Some(&ev),
                read_back.len() as _,
                &mut actual_len,
                read_back.as_mut_ptr(),
            );
        }
        assert_eq!(actual_len as usize, 16);
        assert_eq!(&read_back[..16], chunk16.as_slice());
    }

    #[test]
    fn cached_event_source_reuses_thread_local_instance() {
        let s1 = cached_event_source();
        let s2 = cached_event_source();
        assert_eq!(s1.is_some(), s2.is_some());
        if let (Some(a), Some(b)) = (s1, s2) {
            assert!(std::ptr::eq(&*a, &*b));
        }
    }

    #[test]
    fn resolve_event_points_keeps_local_invariant_when_window_moves() {
        let initial = Rect::new(100.0, 200.0, 400.0, 800.0);
        let global_clicked = (250.0, 520.0);
        let local_offset = to_local_point(global_clicked, initial);
        assert_eq!(local_offset, (150.0, 320.0));

        // Window moves by (+100, +50) before `stamp_and_post_with_bounds` runs.
        let moved = Rect::new(200.0, 250.0, 400.0, 800.0);
        let (global_out, local_out) = resolve_event_points(local_offset, moved);
        assert_eq!(local_out, (150.0, 320.0));
        assert_eq!(global_out, (350.0, 570.0));
        assert_eq!((global_out.0 - moved.x, global_out.1 - moved.y), local_out);
    }

    #[test]
    fn focus_window_shortcut_allows_as_user_front_window_and_blocks_agent_front_window() {
        assert!(can_skip_focus_check(true, false, true, true));
        assert!(!can_skip_focus_check(true, false, false, true));
        assert!(can_skip_focus_check(true, false, false, false));
        assert!(!can_skip_focus_check(true, true, true, true));
        assert!(!can_skip_focus_check(false, false, true, true));
        assert!(!can_skip_focus_check(false, false, false, false));
    }

    #[test]
    fn as_user_restores_flag_across_nesting_and_panic() {
        assert!(!USER.with(std::cell::Cell::get));
        as_user(|| {
            assert!(USER.with(std::cell::Cell::get));
            as_user(|| {
                assert!(USER.with(std::cell::Cell::get));
            });
            assert!(USER.with(std::cell::Cell::get));
        });
        assert!(!USER.with(std::cell::Cell::get));

        let panicked = std::panic::catch_unwind(|| {
            as_user(|| {
                assert!(USER.with(std::cell::Cell::get));
                panic!("simulated failure inside as_user");
            });
        });
        assert!(panicked.is_err());
        assert!(!USER.with(std::cell::Cell::get));
    }
}
