//! Event translation and geometry helpers for the Viewer Pointer Portal.

use crate::mac::{clock::Capture, native, real_input, viewer_input};
use agent_screen_model::{
    model::Rect,
    viewer_portal::{MotionMode, Point, PortalEventKind, PortalGeometry},
};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};

pub(super) fn rebase_geometry_to_window(geom: PortalGeometry, live_window: Rect) -> PortalGeometry {
    // Keep the published picture/entry if they already lie inside `live_window`.
    if live_window.width < 1.0 || live_window.height < 1.0 {
        return geom;
    }
    let contains_pic = geom.picture.x >= live_window.x - 1.0
        && geom.picture.y >= live_window.y - 1.0
        && geom.picture.max_x() <= live_window.max_x() + 1.0
        && geom.picture.max_y() <= live_window.max_y() + 1.0;
    if contains_pic {
        return geom;
    }
    // Otherwise shift by cached vs live Viewer window origin delta if available.
    if let Some(origin) = viewer_input::cached_viewer_origin() {
        let dx = live_window.x - origin.0;
        let dy = live_window.y - origin.1;
        if dx.abs() > 0.5 || dy.abs() > 0.5 {
            return PortalGeometry {
                picture: geom.picture.offset(dx, dy),
                entry: geom.entry.offset(dx, dy),
                ..geom
            };
        }
    }
    geom
}

pub(super) fn menubar_from_geom(geom: PortalGeometry) -> f64 {
    let trim = (geom.entry.y - geom.picture.y).max(0.0);
    if geom.picture.height > 0.0 {
        trim * geom.display_bounds.height / geom.picture.height
    } else {
        0.0
    }
}

pub(super) fn apply_route_event(
    cg: &CGEvent,
    kind: CGEventType,
    target: Point,
    geom: Option<PortalGeometry>,
    mode: Option<MotionMode>,
) {
    CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
    if mode == Some(MotionMode::Relative)
        && matches!(
            kind,
            CGEventType::MouseMoved
                | CGEventType::LeftMouseDragged
                | CGEventType::RightMouseDragged
                | CGEventType::OtherMouseDragged
        )
        && let Some(g) = geom
        && g.picture.width > 0.0
        && g.picture.height > 0.0
    {
        let sx = g.display_bounds.width / g.picture.width;
        let sy = g.display_bounds.height / g.picture.height;
        if (sx - 1.0).abs() > 0.01 || (sy - 1.0).abs() > 0.01 {
            let dx = CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaX);
            let dy = CGEvent::double_value_field(Some(cg), CGEventField::MouseEventDeltaY);
            CGEvent::set_double_value_field(Some(cg), CGEventField::MouseEventDeltaX, dx * sx);
            CGEvent::set_double_value_field(Some(cg), CGEventField::MouseEventDeltaY, dy * sy);
        }
    }
}

pub(super) fn record_hid_user_event(kind: CGEventType, cg: &CGEvent, capture: Capture) {
    let button = match kind {
        CGEventType::LeftMouseDown | CGEventType::LeftMouseDragged | CGEventType::LeftMouseUp => 0,
        CGEventType::RightMouseDown
        | CGEventType::RightMouseDragged
        | CGEventType::RightMouseUp => 1,
        CGEventType::OtherMouseDown
        | CGEventType::OtherMouseDragged
        | CGEventType::OtherMouseUp => {
            CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber)
        }
        _ => {
            real_input::note_user_input();
            return;
        }
    };
    real_input::user_event_at(kind, button, capture.decoded.ok());
}

pub(super) fn portal_event_kind(kind: CGEventType, cg: &CGEvent) -> Option<PortalEventKind> {
    let aux = || {
        u8::try_from(CGEvent::integer_value_field(
            Some(cg),
            CGEventField::MouseEventButtonNumber,
        ))
        .unwrap_or(2)
    };
    Some(match kind {
        CGEventType::MouseMoved => PortalEventKind::Move,
        CGEventType::LeftMouseDown => PortalEventKind::Down(0),
        CGEventType::LeftMouseDragged => PortalEventKind::Drag(0),
        CGEventType::LeftMouseUp => PortalEventKind::Up(0),
        CGEventType::RightMouseDown => PortalEventKind::Down(1),
        CGEventType::RightMouseDragged => PortalEventKind::Drag(1),
        CGEventType::RightMouseUp => PortalEventKind::Up(1),
        CGEventType::OtherMouseDown => PortalEventKind::Down(aux()),
        CGEventType::OtherMouseDragged => PortalEventKind::Drag(aux()),
        CGEventType::OtherMouseUp => PortalEventKind::Up(aux()),
        CGEventType::ScrollWheel => PortalEventKind::Scroll,
        _ => return None,
    })
}

pub(super) fn notify_main_input(display: u32, takes_over: bool, held: bool) {
    if takes_over {
        crate::mac::catch::agent_acted(display);
    }
    native::main_async(move || {
        viewer_input::report_portal_input(display, takes_over, held);
    });
}
