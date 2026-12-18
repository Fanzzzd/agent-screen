//! Event translation and geometry helpers for the Viewer Pointer Portal.

use crate::mac::{clock::Capture, native, real_input, viewer_input};
use agent_screen_model::{
    model::Rect,
    viewer_portal::{Point, PortalEventKind, PortalGeometry},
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

pub(super) fn apply_route_event(cg: &CGEvent, target: Point, previous: Option<Point>) {
    CGEvent::set_location(Some(cg), CGPoint::new(target.0, target.1));
    // Quartz deltas can include a display warp. Apps consuming relative
    // motion must see the distance between the points they actually receive.
    if let Some((x, y)) = previous {
        CGEvent::set_double_value_field(Some(cg), CGEventField::MouseEventDeltaX, target.0 - x);
        CGEvent::set_double_value_field(Some(cg), CGEventField::MouseEventDeltaY, target.1 - y);
    }
}

pub(super) fn record_hid_user_event(kind: CGEventType, phase: PortalEventKind, capture: Capture) {
    match phase {
        PortalEventKind::Down(button) | PortalEventKind::Up(button) => {
            real_input::user_event_at(kind, i64::from(button), capture.decoded.ok());
        }
        PortalEventKind::Move | PortalEventKind::Drag(_) | PortalEventKind::Scroll => {
            real_input::note_user_input();
        }
    }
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
