use super::*;

#[test]
fn second_button_does_not_import_an_outside_drag() {
    let mut p = ViewerPortal::new();
    p.set_geometry(Some(geom()), USERS);
    let mut click = down(1, PICTURE.mid(), 5);
    click.any_button_down = true;
    assert_eq!(p.step(click, USERS), PortalStep::PassThrough);
}

#[test]
fn moving_picture_preserves_delivered_motion_and_press_coordinates() {
    for pressed in [false, true] {
        let mut p = ViewerPortal::new();
        let g = geom();
        let first = enter_at(&mut p, g, PICTURE.mid(), 0);
        if pressed {
            p.step(down(0, first, 1), USERS);
        }
        let shifted = PortalGeometry::new(7, 42, PICTURE.offset(10., 0.), AGENT_BOUNDS, 24., true);
        assert_eq!(p.set_geometry(Some(shifted), USERS), None);
        assert_eq!(p.target(), Some(first));
        if pressed {
            assert!(matches!(p.step(up(0, first, 3), USERS),
                PortalStep::Route { target, held: false, .. } if target == first));
        }
        assert!(matches!(p.step(mv(first, (1., 0.), 4), USERS),
            PortalStep::Route { target, .. } if target.0 < first.0 - 15.));
    }
}

#[test]
fn drag_threshold_counts_motion_beyond_the_clamped_edge() {
    let mut p = ViewerPortal::new();
    let target = enter_at(&mut p, geom(), (738., 300.), 0);
    p.step(down(0, target, 1), USERS);
    let mut step = drag(0, target, (2., 0.), 2);
    step.motion = PortalMotion::Relative((2., 0.));
    assert!(matches!(p.step(step, USERS), PortalStep::Swallow { .. }));
    step.timestamp = t(3);
    assert!(matches!(
        p.step(step, USERS),
        PortalStep::Route { held: true, .. }
    ));
    assert_eq!(p.surrogate(), Some((739., 300.)));
    step.motion = PortalMotion::Relative((-1., 0.));
    p.step(step, USERS);
    assert_eq!(p.surrogate(), Some((738., 300.)));
}

#[test]
fn rejected_wallpaper_motion_keeps_the_previous_delivery() {
    let mut p = ViewerPortal::new();
    let first = enter_at(&mut p, geom(), PICTURE.mid(), 0);
    p.step(down(0, first, 1), USERS);
    p.step_discarded(drag(0, first, (12., 0.), 2), USERS);
    p.step_discarded(up(0, first, 3), USERS);
    assert_eq!(p.target(), Some(first));
    assert!(!p.has_buttons_held());
    assert_eq!(p.surrogate(), Some((432., 300.)));
}

#[test]
fn a_click_queued_before_the_entry_warp_releases_at_the_delivered_target() {
    let mut portal = ViewerPortal::new();
    let g = geom();
    let at = (574.5, 318.5);
    portal.set_geometry(Some(g), USERS);
    let target = portal
        .activate(g, PortalEventKind::Down(0), at, t(100), USERS, vec![])
        .unwrap();
    portal.note_entry_warp(t(280));
    assert_eq!(
        portal.step(up(0, at, 180), USERS),
        PortalStep::Route {
            target,
            surrogate: at,
            takes_over: false,
            held: false,
        }
    );
    assert!(portal.is_active());
    assert_eq!(
        portal.step(mv(at, (0., 0.), 321), USERS),
        PortalStep::Exit {
            to: at,
            rewrite: false
        }
    );
}

#[test]
fn queued_drag_retains_its_original_delta_and_expires_after_the_warp() {
    let mut portal = ViewerPortal::new();
    let g = geom();
    let start = (400., 300.);
    enter_at(&mut portal, g, start, 10);
    portal.note_entry_warp(t(200));
    assert!(matches!(
        portal.step(down(0, start, 80), USERS),
        PortalStep::Route { held: true, .. }
    ));
    let end = (410., 300.);
    let dragged = portal.step(drag(0, end, (10., 0.), 120), USERS);
    assert!(matches!(dragged, PortalStep::Route { surrogate, held: true, .. } if surrogate == end));
    let released = portal.step(up(0, end, 160), USERS);
    let expected = viewer_to_agent(end, PICTURE, AGENT_BOUNDS);
    assert!(
        matches!(released, PortalStep::Route { target, held: false, .. } if target == expected)
    );
    assert!(matches!(
        portal.step(mv(end, (0., 0.), 240), USERS),
        PortalStep::Route { .. }
    ));
    assert!(matches!(
        portal.step(mv(end, (0., 0.), 241), USERS),
        PortalStep::Exit { .. }
    ));
}
