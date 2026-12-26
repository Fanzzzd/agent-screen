//! Event translation and geometry helpers for the Viewer Pointer Portal.

use crate::mac::{native, viewer_input};
use agent_screen_model::{
    model::Rect,
    viewer_portal::{Point, PortalEventKind, PortalGeometry},
};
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
    )
    .with_visible_clip(Some(Rect::new(0., 0., 500., 800.)));
    g.window_origin = (100., 100.);
    let live = Rect::new(110., 105., 640., 440.);
    let moved = rebase_geometry_to_window(g, live);
    assert_eq!(moved.picture, g.picture.offset(10., 5.));
    assert_eq!(moved.entry, g.entry.offset(10., 5.));
    // Rebase moves the window, while the display clip stays anchored to the display.
    assert_eq!(moved.active_entry().max_x(), 500.);
    assert_eq!(rebase_geometry_to_window(moved, live), moved);
}
