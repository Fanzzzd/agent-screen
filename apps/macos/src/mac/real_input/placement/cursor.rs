//! A click-through copy of the attached cursor at its saved hot spot.
use super::{DispatchQueue, Duration, GESTURE, Point, TURN, Token};
use crate::mac::native;
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSCursor, NSImageView, NSPanel, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect};
use std::cell::OnceCell;

thread_local! {
    static PANEL: OnceCell<Retained<NSPanel>> = const { OnceCell::new() };
}

pub(super) fn show(token: Token) -> Option<Point> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        if !GESTURE.lock().release_pending(token) || TURN.lock().placement().is_some() {
            return;
        }
        let Some(at) = super::super::cursor_location() else {
            return;
        };
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        PANEL.with(|slot| {
            let panel = slot.get_or_init(|| build(mtm));
            #[expect(
                deprecated,
                reason = "only the system cursor reflects another app's cursor"
            )]
            let cursor = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
            let image = cursor.image();
            let size = image.size();
            let hot = cursor.hotSpot();
            let origin = NSPoint::new(
                at.0 - hot.x,
                native::primary_height() - at.1 + hot.y - size.height,
            );
            let view = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                NSRect::new(NSPoint::ZERO, size),
            );
            view.setImage(Some(&image));
            panel.setFrame_display(NSRect::new(origin, size), false);
            panel.setContentView(Some(&view));
            panel.orderFrontRegardless();
            if tx.send(at).is_err() {
                panel.orderOut(None);
            }
        });
    });
    rx.recv_timeout(Duration::from_millis(50)).ok()
}

pub(super) fn hide() {
    DispatchQueue::main().exec_async(|| {
        if TURN.lock().placement().is_none() {
            PANEL.with(|slot| {
                if let Some(panel) = slot.get() {
                    panel.orderOut(None);
                }
            });
        }
    });
}

fn build(mtm: MainThreadMarker) -> Retained<NSPanel> {
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::ZERO,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setLevel(native::BORDER_LEVEL + 10);
    panel.setHidesOnDeactivate(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    // SAFETY: PANEL retains this panel for reuse on the main thread.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel
}
