//! Zero-blocking surrogate `CALayer` cursor for the Viewer Pointer Portal.
//!
//! While the real system cursor operates on an Agent Display through the
//! Portal, this module paints a local `CALayer` over the Viewer's backing
//! view at the matching Viewer position and syncs its image to the live
//! system cursor whenever `CGSCurrentCursorSeed()` changes.

mod hover;
use crate::mac::{ax::CursorHint, native};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSCursor, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};
use parking_lot::Mutex;
use std::cell::{Cell, RefCell};
use std::time::Duration;

const LAYER_Z_POSITION: f64 = 100.0;
const SHAPE_POLL: Duration = Duration::from_millis(33);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// CoreGraphics global cursor generation counter; increments whenever the
    /// live system cursor image or hotspot changes.
    safe fn CGSCurrentCursorSeed() -> i32;
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Desired {
    at: (f64, f64),
    visit: u64,
    hover: Option<(f64, f64)>,
}

#[derive(Default)]
struct Updates {
    latest: Option<Desired>,
    pending: bool,
}

impl Updates {
    fn request(&mut self, visit: Option<u64>, next: Option<Desired>) -> bool {
        if visit.is_some() && self.latest.map(|state| state.visit) != visit {
            return false;
        }
        if self.latest == next {
            return false;
        }
        self.latest = next;
        !std::mem::replace(&mut self.pending, true)
    }

    fn take(&mut self) -> Option<Desired> {
        self.pending = false;
        self.latest
    }
}

struct CursorLayer {
    layer: Retained<CALayer>,
    shape_key: Option<(i32, u64, Option<CursorHint>)>,
    size: NSSize,
    hot: NSPoint,
}

static DESIRED: Mutex<Updates> = Mutex::new(Updates {
    latest: None,
    pending: false,
});

thread_local! {
    static SHAPE_TIMER: Cell<bool> = const { Cell::new(false) };
    static CURSOR: RefCell<Option<CursorLayer>> = const { RefCell::new(None) };
}

fn with_disabled_actions(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

fn request(visit: Option<u64>, next: Option<Desired>) {
    if DESIRED.lock().request(visit, next) {
        DispatchQueue::main().exec_async(apply_desired);
    }
}

fn schedule_shape_tick() {
    if SHAPE_TIMER.replace(true) {
        return;
    }
    let when = DispatchTime::try_from(SHAPE_POLL).unwrap_or(DispatchTime::NOW);
    if DispatchQueue::main()
        .after(when, || {
            SHAPE_TIMER.set(false);
            let desired = DESIRED.lock().latest;
            if let Some(desired) = desired {
                show(desired, true);
            }
        })
        .is_err()
    {
        SHAPE_TIMER.set(false);
    }
}

pub(crate) fn begin_visit(visit: u64, at: (f64, f64), hover: Option<(f64, f64)>) {
    if visit == 0 || !at.0.is_finite() || !at.1.is_finite() {
        hide();
        return;
    }
    request(None, Some(Desired { at, visit, hover }));
}

pub(crate) fn show_at_visit(visit: u64, at: (f64, f64), hover: Option<(f64, f64)>) {
    if visit != 0 && at.0.is_finite() && at.1.is_finite() {
        request(Some(visit), Some(Desired { at, visit, hover }));
    }
}

pub(crate) fn end_visit(visit: u64) {
    request((visit != 0).then_some(visit), None);
}

pub(crate) fn hide() {
    request(None, None);
}

/// Attach an invisible, sized layer before the first cursor handoff. Loading
/// the cursor image and its backing contents can take a frame on a cold view.
pub(super) fn prepare(at: (f64, f64)) {
    if DESIRED.lock().latest.is_some() {
        return;
    }
    if let Some(view) = super::cursor_host()
        && let Some(window) = view.window()
    {
        draw(&view, &window, at, CGSCurrentCursorSeed(), false, None);
    }
}

fn apply_desired() {
    let desired = DESIRED.lock().take();
    if let Some(desired) = desired {
        show(desired, false);
    } else {
        hide_layer();
    }
}

fn show(desired: Desired, shape_only: bool) {
    schedule_shape_tick();
    let Some(view) = super::cursor_host() else {
        hide_layer();
        return;
    };
    let Some(window) = view.window() else {
        hide_layer();
        return;
    };
    let seed = CGSCurrentCursorSeed();
    let hint = hover::hint(desired, seed, shape_only);
    if shape_only {
        let key = (seed, window.backingScaleFactor().to_bits(), hint);
        if CURSOR.with(|slot| {
            slot.borrow().as_ref().is_some_and(|state| {
                state.shape_key == Some(key)
                    && !state.layer.isHidden()
                    && state.layer.superlayer().is_some()
            })
        }) {
            return;
        }
    }
    draw(&view, &window, desired.at, seed, true, hint);
}

fn fetch_cursor_shape(
    backing: f64,
    hint: Option<CursorHint>,
) -> (NSSize, NSPoint, f64, Retained<AnyObject>) {
    #[expect(
        deprecated,
        reason = "only the system cursor reflects another app's cursor"
    )]
    let system = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
    // AppKit returns a copy of the global cursor. Distinguish the arrow
    // from custom cursors with the same size and hotspot only on a hint.
    let cursor = match hint.filter(|_| {
        let arrow = NSCursor::arrowCursor();
        system.hotSpot() == arrow.hotSpot()
            && system.image().size() == arrow.image().size()
            && system
                .image()
                .TIFFRepresentation()
                .is_some_and(|data| arrow.image().TIFFRepresentation().as_deref() == Some(&data))
    }) {
        Some(CursorHint::Text) => NSCursor::IBeamCursor(),
        Some(CursorHint::Link) => NSCursor::pointingHandCursor(),
        None => system,
    };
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

fn draw(
    view: &NSView,
    window: &NSWindow,
    at: (f64, f64),
    seed: i32,
    visible: bool,
    hint: Option<CursorHint>,
) {
    let Some(host) = view.layer() else {
        hide_layer();
        return;
    };
    let screen = NSPoint::new(at.0, native::primary_height() - at.1);
    let point = view.convertPoint_fromView(window.convertPointFromScreen(screen), None);
    let bounds = view.bounds();
    if !(bounds.origin.x..bounds.origin.x + bounds.size.width).contains(&point.x)
        || !(bounds.origin.y..bounds.origin.y + bounds.size.height).contains(&point.y)
    {
        hide_layer();
        return;
    }
    let backing = window.backingScaleFactor();
    let key = (seed, backing.to_bits(), hint);
    let needs_shape = CURSOR.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_none_or(|state| state.shape_key != Some(key))
    });
    let refreshed = needs_shape.then(|| fetch_cursor_shape(backing, hint));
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
        let mut updates = Updates::default();
        let first = Desired {
            at: (100., 200.),
            visit: 7,
            hover: None,
        };
        let moved = Desired {
            at: (120., 220.),
            ..first
        };
        assert!(updates.request(None, Some(first)));
        assert!(!updates.request(Some(7), Some(moved)));
        assert_eq!(updates.take(), Some(moved));
        assert!(!updates.request(Some(7), Some(moved)));
        assert!(updates.request(Some(7), None));
        assert!(!updates.request(Some(7), Some(first)));
        assert_eq!(updates.take(), None);
        let next = Desired { visit: 8, ..first };
        assert!(updates.request(None, Some(next)));
        assert!(!updates.request(Some(7), None));
        assert_eq!(updates.take(), Some(next));
    }
}
