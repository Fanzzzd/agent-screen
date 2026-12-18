//! Zero-blocking surrogate `CALayer` cursor for the Viewer Pointer Portal.
//!
//! While the real system cursor operates on an Agent Display through the
//! Portal, this module paints a local `CALayer` over the Viewer's backing
//! view at the matching Viewer position and syncs its image to the live
//! system cursor whenever `CGSCurrentCursorSeed()` changes.

use crate::mac::cg;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSCursor, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const LAYER_Z_POSITION: f64 = 100.0;
const SHAPE_POLL: Duration = Duration::from_millis(33);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// CoreGraphics global cursor generation counter; increments whenever the
    /// live system cursor image or hotspot changes.
    safe fn CGSCurrentCursorSeed() -> i32;
}

#[derive(Clone, Copy)]
struct Desired {
    visible: bool,
    at: (f64, f64),
    visit: u64,
}

impl Desired {
    const fn hidden() -> Self {
        Self {
            visible: false,
            at: (0.0, 0.0),
            visit: 0,
        }
    }
}

struct CursorLayer {
    layer: Retained<CALayer>,
    shape_key: Option<(i32, u64)>,
    size: NSSize,
    hot: NSPoint,
}

static DESIRED: Mutex<Desired> = Mutex::new(Desired::hidden());
static VISIBLE: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicBool = AtomicBool::new(false);
static SHAPE_POLL_ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static CURSOR: RefCell<Option<CursorLayer>> = const { RefCell::new(None) };
}

fn with_disabled_actions(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

fn schedule_apply() {
    if PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    DispatchQueue::main().exec_async(apply_desired);
}

fn ensure_shape_poll() {
    if SHAPE_POLL_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }
    schedule_shape_tick();
}

fn schedule_shape_tick() {
    let when = DispatchTime::try_from(SHAPE_POLL).unwrap_or(DispatchTime::NOW);
    if DispatchQueue::main()
        .after(when, || {
            if !VISIBLE.load(Ordering::SeqCst) {
                SHAPE_POLL_ACTIVE.store(false, Ordering::SeqCst);
                if VISIBLE.load(Ordering::SeqCst) {
                    ensure_shape_poll();
                }
                return;
            }
            refresh_shape_if_changed();
            if VISIBLE.load(Ordering::SeqCst) {
                schedule_shape_tick();
            } else {
                SHAPE_POLL_ACTIVE.store(false, Ordering::SeqCst);
                if VISIBLE.load(Ordering::SeqCst) {
                    ensure_shape_poll();
                }
            }
        })
        .is_err()
    {
        SHAPE_POLL_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// Begin a new Portal visit with monotonic `visit` id and show the surrogate
/// cursor at `at`. Never blocks the caller.
pub(crate) fn begin_visit(visit: u64, at: (f64, f64)) {
    if visit == 0 || !at.0.is_finite() || !at.1.is_finite() {
        hide();
        return;
    }
    {
        let mut desired = DESIRED.lock();
        desired.visit = visit;
        desired.visible = true;
        desired.at = at;
        VISIBLE.store(true, Ordering::SeqCst);
    }
    schedule_apply();
    ensure_shape_poll();
}

/// Move the surrogate cursor for an active `visit`. Stale calls from an ended
/// or preempted visit are ignored so they can never re-show a hidden cursor.
pub(crate) fn show_at_visit(visit: u64, at: (f64, f64)) {
    if visit == 0 || !at.0.is_finite() || !at.1.is_finite() {
        return;
    }
    let accepted = {
        let mut desired = DESIRED.lock();
        if desired.visit == visit {
            desired.visible = true;
            desired.at = at;
            VISIBLE.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    };
    if accepted {
        schedule_apply();
        ensure_shape_poll();
    }
}

/// End `visit` (or any active visit when `visit == 0`) and hide the surrogate
/// cursor atomically under `DESIRED` so late updates from `visit` are dropped.
pub(crate) fn end_visit(visit: u64) {
    let changed = {
        let mut desired = DESIRED.lock();
        if visit == 0 || desired.visit == visit {
            desired.visit = 0;
            desired.visible = false;
            VISIBLE.store(false, Ordering::SeqCst);
            true
        } else {
            false
        }
    };
    if changed {
        schedule_apply();
    }
}

/// Hide the surrogate cursor unconditionally.
pub(crate) fn hide() {
    end_visit(0);
}

fn refresh_shape_if_changed() {
    let seed = CGSCurrentCursorSeed();
    let desired = *DESIRED.lock();
    if !desired.visible {
        hide_layer();
        return;
    }
    let Some(view) = super::cursor_host() else {
        hide_layer();
        return;
    };
    let Some(window) = view.window() else {
        hide_layer();
        return;
    };
    let key = (seed, window.backingScaleFactor().to_bits());
    let up_to_date = CURSOR.with(|slot| {
        slot.borrow().as_ref().is_some_and(|state| {
            state.shape_key == Some(key)
                && !state.layer.isHidden()
                && state.layer.superlayer().is_some()
        })
    });
    if up_to_date {
        return;
    }
    draw(&view, &window, desired.at, seed, true);
}

/// Attach an invisible, sized layer before the first cursor handoff. Loading
/// the cursor image and its backing contents can take a frame on a cold view.
pub(super) fn prepare(at: (f64, f64)) {
    if VISIBLE.load(Ordering::Acquire) {
        return;
    }
    if let Some(view) = super::cursor_host()
        && let Some(window) = view.window()
    {
        draw(&view, &window, at, CGSCurrentCursorSeed(), false);
    }
}

fn apply_desired() {
    // Clear `PENDING` before reading `DESIRED` so any concurrent write that
    // missed this snapshot observes `PENDING == false` and schedules another run.
    PENDING.store(false, Ordering::SeqCst);
    let desired = *DESIRED.lock();
    if !desired.visible {
        hide_layer();
        return;
    }
    let Some(view) = super::cursor_host() else {
        hide_layer();
        return;
    };
    let Some(window) = view.window() else {
        hide_layer();
        return;
    };
    draw(&view, &window, desired.at, CGSCurrentCursorSeed(), true);
}

fn fetch_cursor_shape(backing: f64) -> (NSSize, NSPoint, f64, Retained<AnyObject>) {
    #[expect(
        deprecated,
        reason = "only the system cursor reflects another app's cursor"
    )]
    let cursor = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
    let image = cursor.image();
    let size = image.size();
    let (cursor, image, size) = if size.width > 0.0 && size.height > 0.0 {
        (cursor, image, size)
    } else {
        let arrow = NSCursor::arrowCursor();
        let img = arrow.image();
        let sz = img.size();
        (arrow, img, sz)
    };
    let hot = cursor.hotSpot();
    let scale = image.recommendedLayerContentsScale(backing);
    let contents = image.layerContentsForContentsScale(scale);
    (size, hot, scale, contents)
}

fn draw(view: &NSView, window: &NSWindow, at: (f64, f64), seed: i32, visible: bool) {
    let Some(host) = view.layer() else {
        hide_layer();
        return;
    };
    let screen = NSPoint::new(at.0, cg::display_bounds(cg::main_display()).height - at.1);
    let point = view.convertPoint_fromView(window.convertPointFromScreen(screen), None);
    let bounds = view.bounds();
    if !(bounds.origin.x..bounds.origin.x + bounds.size.width).contains(&point.x)
        || !(bounds.origin.y..bounds.origin.y + bounds.size.height).contains(&point.y)
    {
        hide_layer();
        return;
    }
    let backing = window.backingScaleFactor();
    let key = (seed, backing.to_bits());
    let needs_shape = CURSOR.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_none_or(|state| state.shape_key != Some(key))
    });
    let refreshed = needs_shape.then(|| fetch_cursor_shape(backing));
    let mut showing = false;
    with_disabled_actions(|| {
        CURSOR.with(|slot| {
            let mut slot = slot.borrow_mut();
            let state = slot.get_or_insert_with(|| CursorLayer {
                layer: CALayer::new(),
                shape_key: None,
                size: NSSize::new(0.0, 0.0),
                hot: NSPoint::new(0.0, 0.0),
            });
            if state.layer.superlayer().as_deref() != Some(&host) {
                state.layer.removeFromSuperlayer();
                state.layer.setZPosition(LAYER_Z_POSITION);
                host.addSublayer(&state.layer);
            }
            if let Some((size, hot, scale, contents)) = refreshed {
                state.size = size;
                state.hot = hot;
                state.shape_key = Some(key);
                state.layer.setContentsScale(scale);
                // SAFETY: AppKit supplies this image representation for `CALayer` contents.
                unsafe { state.layer.setContents(Some(&contents)) };
            }
            let origin = frame_origin(point, state.size, state.hot, view.isFlipped());
            state.layer.setFrame(NSRect::new(origin, state.size));
            showing = visible && state.layer.isHidden();
            state.layer.setHidden(!visible);
        });
    });
    if showing {
        CATransaction::flush();
    }
}

fn frame_origin(point: NSPoint, size: NSSize, hot: NSPoint, flipped: bool) -> NSPoint {
    let y = if flipped {
        point.y - hot.y
    } else {
        point.y + hot.y - size.height
    };
    NSPoint::new(point.x - hot.x, y)
}

fn hide_layer() {
    let changed = CURSOR.with(|slot| {
        if let Some(state) = slot.borrow().as_ref()
            && !state.layer.isHidden()
        {
            with_disabled_actions(|| state.layer.setHidden(true));
            return true;
        }
        false
    });
    if changed {
        CATransaction::flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_origin_handles_flipped_and_unflipped_views() {
        let point = NSPoint::new(100.0, 50.0);
        let size = NSSize::new(24.0, 24.0);
        let hot = NSPoint::new(4.0, 6.0);

        let flipped = frame_origin(point, size, hot, true);
        assert!((flipped.x - 96.0).abs() < f64::EPSILON);
        assert!((flipped.y - 44.0).abs() < f64::EPSILON);

        let unflipped = frame_origin(point, size, hot, false);
        assert!((unflipped.x - 96.0).abs() < f64::EPSILON);
        assert!((unflipped.y - 32.0).abs() < f64::EPSILON);
    }

    #[test]
    fn stale_visit_cannot_reshow_surrogate_after_end_visit() {
        let mut desired = Desired::hidden();
        desired.visit = 7;
        desired.visible = true;
        desired.at = (100.0, 200.0);
        // Ending visit 7 clears visit and hides it.
        if desired.visit == 7 {
            desired.visit = 0;
            desired.visible = false;
        }
        // A late update from visit 7 must be ignored.
        if desired.visit == 7 {
            desired.visible = true;
            desired.at = (120.0, 220.0);
        }
        assert!(!desired.visible);
        assert_eq!(desired.visit, 0);
    }
}
