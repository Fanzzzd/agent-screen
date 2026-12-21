use crate::mac::native::{self, Native};
use crate::model::Rect;
use agent_screen_model::viewer_frame::{ResizeEdge, ResizeLimits};
use objc2_app_kit::{NSEvent, NSEventType, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::Cell;

#[derive(Clone, Copy)]
struct Drag {
    window: isize,
    edge: ResizeEdge,
    start: NSPoint,
    card: Rect,
    visible: Rect,
    limits: ResizeLimits,
}

thread_local! {
    static DRAG: Cell<Option<Drag>> = const { Cell::new(None) };
}

fn bounds(r: NSRect) -> Rect {
    Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

/// Start at a GPUI press in window points from the top left.
pub(crate) fn begin_resize(
    window: &NSWindow,
    edge: ResizeEdge,
    at: (f64, f64),
    limits: ResizeLimits,
) {
    let Some(screen) = window.screen() else {
        return;
    };
    let point = NSPoint::new(at.0, window.frame().size.height - at.1);
    DRAG.set(Some(Drag {
        window: window.windowNumber(),
        edge,
        start: window.convertPointToScreen(point),
        card: bounds(native::frame(window)),
        visible: bounds(screen.visibleFrame()),
        limits,
    }));
    super::refresh_portal_geometry_from_main();
}

pub(super) fn active() -> bool {
    DRAG.get().is_some()
}

pub(super) fn cancel() {
    if DRAG.take().is_some() {
        super::refresh_portal_geometry_from_main();
    }
}

/// End a resize on release or when AppKit interrupts the mouse sequence.
pub(crate) fn finish_resize() {
    if active() {
        cancel();
        native::send(Native::ViewerResized);
    }
}

// GPUI replays the last window-local drag position while the button is
// held. Only AppKit events give a fresh position as the window moves.
pub(super) fn track(window: &NSWindow, event: &NSEvent) -> bool {
    let Some(drag) = DRAG.get() else { return false };
    if event.r#type() == NSEventType::LeftMouseDown {
        finish_resize();
        return false;
    }
    if window.windowNumber() != drag.window {
        return false;
    }
    match event.r#type() {
        NSEventType::LeftMouseDragged => {
            let at = window.convertPointToScreen(event.locationInWindow());
            let delta = ((at.x - drag.start.x).round(), (at.y - drag.start.y).round());
            let next = drag.edge.drag(drag.card, drag.visible, drag.limits, delta);
            if next != bounds(native::frame(window)) {
                native::set_frame(
                    window,
                    NSRect::new(
                        NSPoint::new(next.x, next.y),
                        NSSize::new(next.width, next.height),
                    ),
                );
            }
            true
        }
        NSEventType::LeftMouseUp => {
            if drag.card == bounds(native::frame(window)) {
                cancel();
            } else {
                finish_resize();
            }
            false
        }
        _ => false,
    }
}
