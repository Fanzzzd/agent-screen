//! Build SkyLight events and post them to one macOS window's process, with
//! one routing-bounds lookup per gesture and shared click-group IDs.

use super::super::{ScrollPhase, WarnThrottle};
use crate::model::{Rect, WindowTarget};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
    CGMouseButton, CGScrollEventUnit,
};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

unsafe extern "C" {
    fn SSPostEventToPid(pid: i32, event: &CGEvent, authenticate: bool) -> bool;
    fn SSEventSetWindowLocation(event: &CGEvent, point: CGPoint) -> bool;
    fn SSEventSetIntegerField(event: &CGEvent, field: u32, value: i64) -> bool;
}

thread_local! {
    /// Per-thread cached HID `CGEventSource` so pointer, scroll, and keyboard
    /// forwarding avoid allocating a fresh event source on every packet.
    static EVENT_SOURCE: std::cell::RefCell<Option<CFRetained<CGEventSource>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn warn_throttle() -> &'static WarnThrottle {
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

/// Give every synthetic phone window event a real monotonic uptime timestamp
/// (as `mac::input::stamp_time` does). A zero timestamp makes macOS `AppKit` /
/// `ScreenContinuity` drop clicks or miscompute touch duration and scroll velocity.
fn stamp_time(event: &CGEvent) {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
    }
    // SAFETY: `clock_gettime_nsec_np` takes a clock id by value and touches
    // no caller memory.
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

fn click_groups() -> std::sync::MutexGuard<'static, ClickGroups> {
    static GROUPS: OnceLock<Mutex<ClickGroups>> = OnceLock::new();
    GROUPS
        .get_or_init(|| Mutex::new(ClickGroups::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn alloc_click_group() -> i64 {
    click_groups().alloc()
}

pub(super) fn begin_click_group(target: WindowTarget, resolved_bounds: Rect) -> i64 {
    click_groups().begin(target, resolved_bounds)
}

pub(super) fn current_click_group(
    target: WindowTarget,
    resolve_bounds: impl FnOnce() -> Rect,
) -> (i64, Rect) {
    let key = (target.pid, target.window_id);
    if let Some(&entry) = click_groups().active.get(&key) {
        return entry;
    }
    let fresh = resolve_bounds();
    click_groups().current_or_begin(target, || fresh)
}

pub(super) fn end_click_group(
    target: WindowTarget,
    resolve_bounds: impl FnOnce() -> Rect,
) -> (i64, Rect) {
    let popped = click_groups()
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

pub(super) fn resolve_scroll_bounds(
    target: WindowTarget,
    phase: ScrollPhase,
    resolve_bounds: impl FnOnce() -> Rect,
) -> Rect {
    static CACHE: OnceLock<Mutex<ScrollBoundsCache>> = OnceLock::new();
    let cache = || {
        CACHE
            .get_or_init(|| Mutex::new(ScrollBoundsCache::default()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    };
    let key = (target.pid, target.window_id);
    match phase {
        ScrollPhase::Began => {
            let fresh = resolve_bounds();
            cache().active.insert(key, fresh);
            fresh
        }
        ScrollPhase::Changed => {
            if let Some(&cached) = cache().active.get(&key) {
                return cached;
            }
            resolve_bounds()
        }
        ScrollPhase::Ended => {
            let cached = cache().active.remove(&key);
            cached.unwrap_or_else(resolve_bounds)
        }
        ScrollPhase::None => {
            cache().active.remove(&key);
            resolve_bounds()
        }
    }
}

pub(super) fn fresh_routing_bounds(target: WindowTarget, fallback: Rect) -> Rect {
    let key = format!("routing-bounds:{}:{}", target.pid, target.window_id);
    if let Some(bounds) = crate::mac::cg::routing_window_bounds(target) {
        warn_throttle().clear(&key);
        bounds
    } else {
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
    let window = i64::from(target.window_id);
    stamp_time(event);
    // SAFETY: `event` is a live CGEvent borrowed for the whole block; the
    // SkyLight setters and `SSPostEventToPid` only read or mutate that event.
    unsafe {
        let mut field_ok = true;
        field_ok &= SSEventSetIntegerField(event, 40, i64::from(target.pid));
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
    // SAFETY: `event` was just created and is owned here; the setters only
    // write integer fields of that event.
    unsafe {
        let mut ok = true;
        ok &= SSEventSetIntegerField(&event, 1, click_state);
        ok &= SSEventSetIntegerField(&event, 3, i64::from(CGMouseButton::Left.0));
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
    clippy::cast_possible_truncation,
    reason = "scroll deltas are a few hundred points at most"
)]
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
        i64::from(iy),
    );
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::ScrollWheelEventPointDeltaAxis2,
        i64::from(ix),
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

/// Posts one gesture's events to `target`: points arrive in global screen
/// coordinates computed against `snapshot` bounds and go out relative to
/// `resolved` bounds, the window's routing bounds looked up once.
pub(super) struct Poster {
    source: Option<CFRetained<CGEventSource>>,
    target: WindowTarget,
    snapshot: Rect,
    resolved: Rect,
}

impl Poster {
    pub(super) fn new(target: WindowTarget, snapshot: Rect, resolved: Rect) -> Self {
        Self {
            source: cached_event_source(),
            target,
            snapshot,
            resolved,
        }
    }

    /// A poster whose routing bounds are looked up now.
    pub(super) fn fresh(target: WindowTarget, snapshot: Rect) -> Self {
        let source = cached_event_source();
        Self {
            source,
            target,
            snapshot,
            resolved: fresh_routing_bounds(target, snapshot),
        }
    }

    pub(super) fn resolved(&self) -> Rect {
        self.resolved
    }

    pub(super) fn source(&self) -> Option<&CGEventSource> {
        self.source.as_deref()
    }

    pub(super) fn mouse(
        &self,
        kind: CGEventType,
        at: (f64, f64),
        click_state: i64,
        click_group: Option<i64>,
    ) -> Result<(), String> {
        let local = to_local_point(at, self.snapshot);
        let event = build_mouse_event(self.source(), kind, at, click_state, click_group)?;
        stamp_and_post_with_bounds(&event, local, self.resolved, self.target, false);
        Ok(())
    }

    pub(super) fn scroll(
        &self,
        at: (f64, f64),
        dx: f64,
        dy: f64,
        phase: ScrollPhase,
    ) -> Result<(), String> {
        let local = to_local_point(at, self.snapshot);
        let event = build_scroll_event(self.source(), at, dx, dy, phase)?;
        stamp_and_post_with_bounds(&event, local, self.resolved, self.target, false);
        Ok(())
    }

    /// Post a keyboard event at the window's center, authenticated.
    pub(super) fn key(&self, event: &CGEvent) {
        let center = to_local_point(self.snapshot.mid(), self.snapshot);
        stamp_and_post_with_bounds(event, center, self.resolved, self.target, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_pointer_events_explicitly_clear_modifier_flags() {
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
    fn cached_event_source_reuses_thread_local_instance() {
        let s1 = cached_event_source();
        let s2 = cached_event_source();
        assert_eq!(s1.is_some(), s2.is_some());
        if let (Some(a), Some(b)) = (s1, s2) {
            assert!(std::ptr::eq(
                std::ptr::from_ref::<CGEventSource>(&a),
                std::ptr::from_ref::<CGEventSource>(&b)
            ));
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
}
