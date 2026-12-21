use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use objc2_foundation::NSPoint;

fn window_point(window: &NSWindow, (x, y): (f64, f64)) -> Result<NSPoint, String> {
    let view = window.contentView().ok_or("no content view")?;
    Ok(NSPoint::new(x, view.frame().size.height - y))
}

/// Tests: a left click at `(x, y)`, in points from `window`'s top-left
/// corner, queued on AppKit's event loop as the user's click arrives, so
/// it passes the app's event monitors and the window's hit testing. The
/// real pointer stays where it is.
pub(crate) fn post_click(window: &NSWindow, at: (f64, f64)) -> Result<(), String> {
    post_mouse_event(window, NSEventType::LeftMouseDown, at, 1.0)?;
    post_mouse_event(window, NSEventType::LeftMouseUp, at, 0.0)
}

/// Queue one mouse event (down, dragged or up) for `window` at `(x, y)`,
/// in window points from the top-left corner. Like [`post_click`] it only
/// enters AppKit's event queue: the real pointer stays where it is.
pub(crate) fn post_mouse_event(
    window: &NSWindow,
    kind: NSEventType,
    at: (f64, f64),
    pressure: f32,
) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        window_point(window, at)?,
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        pressure,
    )
    .ok_or("no event")?;
    NSApplication::sharedApplication(mtm).postEvent_atStart(&event, false);
    Ok(())
}

/// Queue one trackpad-style scroll event for `window` at `(x, y)`, in
/// window points from the top-left corner. `phase` is the `NSEvent` scroll
/// phase (1 began, 2 changed, 4 ended). The event is built from a
/// CoreGraphics scroll event addressed to the window and handed to AppKit's
/// queue only: nothing reaches the HID system, so the real pointer stays
/// where it is.
#[expect(
    clippy::cast_possible_truncation,
    reason = "one scroll step is a few hundred points, far inside i32"
)]
pub(crate) fn post_scroll_wheel(
    window: &NSWindow,
    at: (f64, f64),
    (dx, dy): (f64, f64),
    phase: u32,
) -> Result<(), String> {
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{CGEvent, CGEventField, CGScrollEventUnit};
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    // Window point -> Cocoa screen point -> CoreGraphics global point.
    let screen = window.convertPointToScreen(window_point(window, at)?);
    let cg_at = CGPoint::new(screen.x, crate::mac::native::primary_height() - screen.y);
    let cg = CGEvent::new_scroll_wheel_event2(
        None,
        CGScrollEventUnit::Pixel,
        2,
        dy.round() as i32,
        dx.round() as i32,
        0,
    )
    .ok_or("no scroll event")?;
    let e = Some(&*cg);
    CGEvent::set_location(e, cg_at);
    CGEvent::set_integer_value_field(e, CGEventField::ScrollWheelEventIsContinuous, 1);
    CGEvent::set_integer_value_field(
        e,
        CGEventField::ScrollWheelEventScrollPhase,
        i64::from(phase),
    );
    CGEvent::set_double_value_field(e, CGEventField::ScrollWheelEventPointDeltaAxis1, dy);
    CGEvent::set_double_value_field(e, CGEventField::ScrollWheelEventPointDeltaAxis2, dx);
    let number = window.windowNumber() as i64;
    CGEvent::set_integer_value_field(e, CGEventField::MouseEventWindowUnderMousePointer, number);
    CGEvent::set_integer_value_field(
        e,
        CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
        number,
    );
    let event = NSEvent::eventWithCGEvent(&cg).ok_or("no event")?;
    NSApplication::sharedApplication(mtm).postEvent_atStart(&event, false);
    Ok(())
}
