//! Zero-blocking surrogate `CALayer` cursor for the Viewer Pointer Portal.
//!
//! While the real system cursor operates on an Agent Display through the
//! Portal, this module paints a local `CALayer` over the Viewer's backing
//! view at the matching Viewer position and syncs its image to the live
//! system cursor whenever `CGSCurrentCursorSeed()` changes.

mod hover;
mod motion;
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
        let previous = std::mem::replace(&mut self.latest, next);
        if previous.map(|d| d.at) == next.map(|d| d.at) {
            return false;
        }
        !std::mem::replace(&mut self.pending, true)
    }

    fn take(&mut self) -> Option<Desired> {
        self.pending = false;
        self.latest
    }
}

struct CursorLayer {
    layer: Retained<CALayer>,
    image: Retained<CALayer>,
    shape_key: Option<(i32, u64, Option<CursorHint>)>,
}

static DESIRED: Mutex<Updates> = Mutex::new(Updates {
    latest: None,
    pending: false,
});

thread_local! {
    static SHAPE_TIMER: Cell<bool> = const { Cell::new(false) };
    static CURSOR: RefCell<Option<CursorLayer>> = const { RefCell::new(None) };
}

fn with_disabled_actions<T>(f: impl FnOnce() -> T) -> T {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    let result = f();
    CATransaction::commit();
    result
}

fn request(visit: Option<u64>, next: Option<Desired>) {
    if DESIRED.lock().request(visit, next) {
        motion::enqueue();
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
    DispatchQueue::main().exec_async(refresh);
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
        draw(&view, &window, at, CGSCurrentCursorSeed(), None);
    }
}

pub(super) fn refresh() {
    let desired = DESIRED.lock().latest;
    if let Some(desired) = desired {
        show(desired, false);
    }
}

fn show(desired: Desired, shape_only: bool) {
    schedule_shape_tick();
    let Some(view) = super::cursor_host() else {
        motion::detach();
        return;
    };
    let Some(window) = view.window() else {
        motion::detach();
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
    draw(&view, &window, desired.at, seed, hint);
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

fn view_point(view: &NSView, window: &NSWindow, at: (f64, f64)) -> Option<NSPoint> {
    let screen = NSPoint::new(at.0, native::primary_height() - at.1);
    let point = view.convertPoint_fromView(window.convertPointFromScreen(screen), None);
    let bounds = view.bounds();
    ((bounds.origin.x..bounds.origin.x + bounds.size.width).contains(&point.x)
        && (bounds.origin.y..bounds.origin.y + bounds.size.height).contains(&point.y))
    .then_some(point)
}

fn draw(view: &NSView, window: &NSWindow, at: (f64, f64), seed: i32, hint: Option<CursorHint>) {
    let Some(host) = view.layer() else {
        motion::detach();
        return;
    };
    let Some(point) = view_point(view, window, at) else {
        motion::detach();
        return;
    };
    let backing = window.backingScaleFactor();
    let key = (seed, backing.to_bits(), hint);
    let needs_shape = CURSOR.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_none_or(|state| state.shape_key != Some(key))
    });
    let refreshed = needs_shape.then(|| fetch_cursor_shape(backing, hint));
    let flipped = view.isFlipped();
    let plane = with_disabled_actions(|| {
        CURSOR.with(|slot| {
            let mut slot = slot.borrow_mut();
            let state = slot.get_or_insert_with(|| {
                let layer = CALayer::new();
                layer.setHidden(true);
                let image = CALayer::new();
                layer.addSublayer(&image);
                CursorLayer {
                    layer,
                    image,
                    shape_key: None,
                }
            });
            if state.layer.superlayer().as_deref() != Some(&host) {
                state.layer.removeFromSuperlayer();
                state.layer.setZPosition(LAYER_Z_POSITION);
                host.addSublayer(&state.layer);
            }
            if let Some((size, hot, scale, contents)) = refreshed {
                state.shape_key = Some(key);
                state.image.setContentsScale(scale);
                // SAFETY: AppKit supplies this image representation for `CALayer` contents.
                unsafe { state.image.setContents(Some(&contents)) };
                let origin = frame_origin(NSPoint::new(0., 0.), size, hot, flipped);
                state.image.setFrame(NSRect::new(origin, size));
            }
            (
                state.layer.clone(),
                motion::Transform {
                    screen: at,
                    origin: point,
                    backing,
                    flipped,
                },
            )
        })
    });
    CATransaction::flush();
    motion::publish(plane.0, plane.1);
}

fn frame_origin(point: NSPoint, size: NSSize, hot: NSPoint, flipped: bool) -> NSPoint {
    let y = if flipped {
        point.y - hot.y
    } else {
        point.y + hot.y - size.height
    };
    NSPoint::new(point.x - hot.x, y)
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
        let hovered = Desired {
            hover: Some((1450., 300.)),
            ..moved
        };
        assert!(!updates.request(Some(7), Some(hovered)));
        assert_eq!(updates.latest, Some(hovered));
        assert!(updates.request(Some(7), None));
        assert!(!updates.request(Some(7), Some(first)));
        assert_eq!(updates.take(), None);
        let next = Desired { visit: 8, ..first };
        assert!(updates.request(None, Some(next)));
        assert!(!updates.request(Some(7), None));
        assert_eq!(updates.take(), Some(next));
    }
}
