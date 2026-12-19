//! Event translation and geometry helpers for the Viewer Pointer Portal.

use crate::mac::{clock::Capture, native, real_input, viewer_input};
use agent_screen_model::{
    model::Rect,
    viewer_portal::{Point, PortalEventKind, PortalGeometry},
};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};

pub(super) fn rebase_geometry_to_window(geom: PortalGeometry, live_window: Rect) -> PortalGeometry {
    if live_window.width < 1. || live_window.height < 1. {
        return geom;
    }
    let dx = live_window.x - geom.window_origin.0;
    let dy = live_window.y - geom.window_origin.1;
    PortalGeometry {
        window_origin: (live_window.x, live_window.y),
        picture: geom.picture.offset(dx, dy),
        entry: geom.entry.offset(dx, dy),
        ..geom
    }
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

pub(super) fn notify_main_input(display: u32, takes_over: bool, held: bool, press: Option<Point>) {
    if takes_over {
        crate::mac::catch::agent_acted(display);
    }
    native::main_async(move || {
        viewer_input::report_portal_input(display, takes_over, held, press);
    });
}

#[test]
fn small_window_movement_rebases_picture_once_even_inside_margins() {
    let mut g = PortalGeometry::new(
        7,
        42,
        Rect::new(120., 120., 600., 400.),
        Rect::new(1000., 0., 1200., 800.),
        24.,
        true,
    );
    g.window_origin = (100., 100.);
    let live = Rect::new(110., 105., 640., 440.);
    let moved = rebase_geometry_to_window(g, live);
    assert_eq!(moved.picture, g.picture.offset(10., 5.));
    assert_eq!(moved.entry, g.entry.offset(10., 5.));
    assert_eq!(rebase_geometry_to_window(moved, live), moved);
}
