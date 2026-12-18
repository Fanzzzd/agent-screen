//! The local cursor stays in the Viewer while the system cursor is away.
use super::{DispatchQueue, Duration, GESTURE, Point, Post, cg, lock_turn, now};
use crate::mac::{native, viewer_input};
use objc2::rc::Retained;
use objc2_app_kit::{NSCursor, NSView};
use objc2_foundation::{NSPoint, NSRect};
use objc2_quartz_core::{CALayer, CATransaction};
use std::cell::OnceCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

thread_local! {
    static CURSOR: OnceCell<Retained<CALayer>> = const { OnceCell::new() };
}
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn update(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

fn draw(view: &NSView, at: Point) -> Result<(), &'static str> {
    let window = view.window().ok_or("no_viewer")?;
    let host = view.layer().ok_or("no_viewer_layer")?;
    let screen = NSPoint::new(at.0, native::primary_height() - at.1);
    let point = view.convertPoint_fromView(window.convertPointFromScreen(screen), None);
    let bounds = view.bounds();
    if !(bounds.origin.x..bounds.origin.x + bounds.size.width).contains(&point.x)
        || !(bounds.origin.y..bounds.origin.y + bounds.size.height).contains(&point.y)
    {
        return Err("outside_viewer");
    }
    #[expect(
        deprecated,
        reason = "only the system cursor reflects another app's cursor"
    )]
    let cursor = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
    let image = cursor.image();
    let size = image.size();
    let hot = cursor.hotSpot();
    let y = if view.isFlipped() {
        point.y - hot.y
    } else {
        point.y + hot.y - size.height
    };
    let origin = NSPoint::new(point.x - hot.x, y);
    let scale = image.recommendedLayerContentsScale(window.backingScaleFactor());
    let contents = image.layerContentsForContentsScale(scale);
    update(|| {
        CURSOR.with(|slot| {
            let layer = slot.get_or_init(CALayer::new);
            if layer.superlayer().as_deref() != Some(&host) {
                layer.removeFromSuperlayer();
                layer.setZPosition(1.);
                host.addSublayer(layer);
            }
            layer.setFrame(NSRect::new(origin, size));
            layer.setContentsScale(scale);
            // SAFETY: AppKit supplies this image representation for CALayer contents.
            unsafe { layer.setContents(Some(&contents)) };
            layer.setHidden(false);
        });
    });
    Ok(())
}

fn prepare(post: Post) -> Result<Point, &'static str> {
    let bounds = cg::display_bounds(post.display);
    GESTURE.lock().check_placement(post, bounds, now())?;
    if !lock_turn().can_place() {
        return Err("pointer_busy");
    }
    let at = super::super::cursor_location().ok_or("cursor_unavailable")?;
    if !super::with_user_displays(|users| users.iter().any(|r| r.contains(at))) {
        return Err("no_user_display_at_cursor");
    }
    let view = viewer_input::cursor_host().ok_or("no_viewer")?;
    draw(&view, at)?;
    GENERATION.fetch_add(1, Ordering::Relaxed);
    CATransaction::flush();
    Ok(at)
}

pub(super) fn show(post: Post) -> Result<Point, &'static str> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        let result = prepare(post);
        if tx.send(result).is_err() && result.is_ok() {
            clear();
        }
    });
    rx.recv_timeout(Duration::from_millis(50))
        .map_err(|_| "cursor_timeout")?
}

pub(super) fn follow() {
    static PENDING: AtomicBool = AtomicBool::new(false);
    if PENDING.swap(true, Ordering::Relaxed) {
        return;
    }
    DispatchQueue::main().exec_async(|| {
        PENDING.store(false, Ordering::Relaxed);
        let drawn = {
            let turn = lock_turn();
            super::with_user_displays(|users| turn.drawn(users))
        };
        if let Some(at) = drawn
            && let Some(view) = viewer_input::cursor_host()
            && draw(&view, at).is_err()
        {
            clear();
        }
    });
}

fn clear() {
    CURSOR.with(|slot| {
        if let Some(layer) = slot.get() {
            update(|| layer.setHidden(true));
        }
    });
}

pub(super) fn hide() {
    let generation = GENERATION.load(Ordering::Relaxed);
    DispatchQueue::main().exec_async(move || {
        if generation == GENERATION.load(Ordering::Relaxed) && lock_turn().placement().is_none() {
            clear();
        }
    });
}
