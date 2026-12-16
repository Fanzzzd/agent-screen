//! A click-through copy of the attached cursor at its saved hot spot.
use super::{DispatchQueue, Duration, GESTURE, Point, Post, TURN, cg, uptime_ns};
use crate::mac::native;
use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSCursor, NSImageView, NSPanel, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect};
use std::cell::OnceCell;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    static HOT: std::cell::Cell<NSPoint> = const {std::cell::Cell::new(NSPoint::ZERO)};
    static PANEL: OnceCell<Retained<NSPanel>> = const { OnceCell::new() };
}

pub(super) fn show(post: Post) -> Result<Point, &'static str> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        let bounds = cg::display_bounds(post.display);
        let refuse = |reason| {
            tx.send(Err(reason)).ok();
        };
        if let Err(reason) = GESTURE.lock().check_placement(post, bounds, uptime_ns()) {
            refuse(reason);
            return;
        }
        if !TURN.lock().can_place() {
            refuse("pointer_busy");
            return;
        }
        let Some(at) = super::super::cursor_location() else {
            refuse("cursor_unavailable");
            return;
        };
        if !super::with_user_displays(|users| users.iter().any(|r| r.contains(at))) {
            refuse("no_user_display_at_cursor");
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            refuse("not_main_thread");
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
            HOT.set(hot);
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
            if tx.send(Ok(at)).is_err() {
                panel.orderOut(None);
            }
        });
    });
    rx.recv_timeout(Duration::from_millis(50))
        .map_err(|_| "cursor_timeout")?
}

pub(super) fn follow() {
    // Draw the newest point once when several deltas outrun AppKit.
    static PENDING: AtomicBool = AtomicBool::new(false);
    if PENDING.swap(true, Ordering::Relaxed) {
        return;
    }
    DispatchQueue::main().exec_async(|| {
        PENDING.store(false, Ordering::Relaxed);
        let drawn = {
            let turn = TURN.lock();
            super::with_user_displays(|users| turn.drawn(users))
        };
        let Some((x, y)) = drawn else {
            return;
        };
        PANEL.with(|slot| {
            if let Some(panel) = slot.get() {
                HOT.with(|hot| {
                    let hot = hot.get();
                    panel.setFrameTopLeftPoint(NSPoint::new(
                        x - hot.x,
                        native::primary_height() - y + hot.y,
                    ));
                });
            }
        });
    });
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
