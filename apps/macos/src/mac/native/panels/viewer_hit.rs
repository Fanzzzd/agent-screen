//! AppKit's mouse monitors run after the HID tap. A window-local event
//! region lets WindowServer hit the card on the very first movement while
//! keeping its transparent shadow click-through.
use objc2_app_kit::NSWindow;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::Cell;

unsafe extern "C" {
    fn SSSetWindowHitRect(window: u32, rect: NSRect) -> bool;
}

thread_local! {
    static SHAPED: Cell<Option<usize>> = const { Cell::new(None) };
}

fn local_rect(size: NSSize, [top, left, bottom, right]: [f64; 4]) -> NSRect {
    NSRect::new(
        NSPoint::new(left, top),
        NSSize::new(
            (size.width - left - right).max(0.),
            (size.height - top - bottom).max(0.),
        ),
    )
}

pub(super) fn installed(window: &NSWindow) -> bool {
    SHAPED.get() == Some(std::ptr::from_ref(window) as usize)
}

pub(super) fn has_region() -> bool {
    SHAPED.get().is_some()
}

pub(super) fn refresh(window: &NSWindow) {
    let rect = local_rect(window.frame().size, super::margin(window));
    let id = super::super::window_number(window);
    // SAFETY: the Viewer owns this window and the shim copies the rectangle.
    if unsafe { SSSetWindowHitRect(id, rect) } {
        SHAPED.set(Some(std::ptr::from_ref(window) as usize));
        if window.ignoresMouseEvents() {
            window.setIgnoresMouseEvents(false);
        }
    } else if SHAPED.take().is_some() {
        super::follow_pointer(objc2_app_kit::NSEvent::mouseLocation());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_hit_rect_uses_top_left_and_current_size() {
        let margins = [10., 20., 30., 40.];
        assert_eq!(
            local_rect(NSSize::new(400., 300.), margins),
            NSRect::new(NSPoint::new(20., 10.), NSSize::new(340., 260.))
        );
        assert_eq!(
            local_rect(NSSize::new(200., 150.), margins).size,
            NSSize::new(140., 110.)
        );
        assert_eq!(
            local_rect(NSSize::new(1., 1.), margins).size,
            NSSize::new(0., 0.)
        );
    }
}
