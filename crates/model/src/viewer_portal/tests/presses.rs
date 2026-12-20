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
fn a_native_window_can_shift_its_grab_point_when_leaving_a_screen_edge() {
    let mut p = ViewerPortal::new();
    let bounds = AGENT_BOUNDS;
    let from = enter_at(&mut p, geom(), PICTURE.mid(), 0);
    p.step(down(0, from, 5), USERS);
    let frame = Rect::new(from.0 - 295., from.1 - 190., 640., 488.);
    p.grab_window(frame, from);
    let mut step = drag(0, from, (0., 0.), 60);
    step.motion = PortalMotion::Relative((10., 0.));
    p.step(step, USERS);
    let at = p.target().unwrap();
    p.settle_window(Rect::new(at.0 - 124., at.1 - 190., 640., 488.));
    step.motion = PortalMotion::Relative((500., 0.));
    let PortalStep::Route { target, .. } = p.step(step, USERS) else {
        panic!("lost drag")
    };
    assert_close(target, (bounds.max_x() - 640. + 124., at.1), 1e-6);
}

#[test]
fn quartz_release_across_a_seam_keeps_the_last_relative_window_target() {
    let mut portal = ViewerPortal::new();
    let from = enter_at(&mut portal, geom(), PICTURE.mid(), 0);
    portal.step(down(0, from, 1), USERS);
    portal.grab_window(Rect::new(from.0 - 100., from.1 - 16., 480., 280.), from);
    let mut first = drag(0, from, (-12., 0.), 5);
    first.motion = PortalMotion::Relative((-12., 0.));
    portal.step(first, USERS);
    let last = portal.target().unwrap();
    let seam = (1278., 300.);
    let step = portal.step(drag(0, seam, (-4., 0.), 55), USERS);
    let PortalStep::Route { target, .. } = step else {
        panic!("lost drag")
    };
    assert_close(target, (last.0 - 4. * 1279. / 640., last.1), 1e-6);
    for kind in [
        PortalEventKind::Scroll,
        PortalEventKind::Down(1),
        PortalEventKind::Up(1),
        PortalEventKind::Move,
    ] {
        let mut event = ev(kind, seam, (0., 0.), 56);
        event.any_button_down = true;
        assert!(
            matches!(portal.step(event, USERS), PortalStep::Route{target: t, ..} if t == target),
            "{kind:?}"
        );
    }
    assert!(matches!(portal.step(up(0, seam, 60), USERS),
        PortalStep::Route { target: released, held: false, .. } if released == target));
}

#[test]
fn absolute_window_drag_keeps_the_window_inside_and_exits_at_the_device() {
    let mut portal = ViewerPortal::new();
    let start = PICTURE.mid();
    enter_at(&mut portal, geom(), start, 0);
    let raw = tablet_raw((421., 300.), USER_SCREEN, AGENT_BOUNDS);
    portal.step(mv(raw, (raw.0 - start.0, raw.1 - start.1), 5), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Absolute));
    portal.step(down(0, raw, 10), USERS);
    let from = portal.target().unwrap();
    portal.grab_window(Rect::new(from.0 - 100., from.1 - 16., 480., 280.), from);
    let mut delayed = portal.clone();
    delayed.release_window();
    let outside = (800., 300.);
    let raw = tablet_raw(outside, USER_SCREEN, AGENT_BOUNDS);
    portal.step(drag(0, raw, (379., 0.), 60), USERS);
    let edge = portal.target().unwrap();
    assert_close(edge, (AGENT_BOUNDS.max_x() - 380., from.1), 1e-6);
    delayed.step(drag(0, raw, (379., 0.), 60), USERS);
    delayed.grab_window(Rect::new(from.0 - 100., from.1 - 16., 480., 280.), from);
    assert_eq!(
        delayed.step(up(0, raw, 70), USERS),
        PortalStep::DeliverThenExit {
            target: edge,
            exit_to: outside,
            held: false
        }
    );
    assert_eq!(
        portal.step(up(0, raw, 70), USERS),
        PortalStep::DeliverThenExit {
            target: edge,
            exit_to: outside,
            held: false
        }
    );
    assert!(!portal.is_active());
}

#[test]
fn unclassified_first_drag_across_the_seam_uses_travel_after_the_entry_queue_drains() {
    let mut portal = ViewerPortal::new();
    portal.set_geometry(Some(geom()), USERS);
    let from = portal
        .activate(
            geom(),
            PortalEventKind::Down(0),
            PICTURE.mid(),
            t(0),
            USERS,
            vec![],
        )
        .unwrap();
    portal.grab_window(Rect::new(from.0 - 100., from.1 - 16., 480., 280.), from);
    let step = portal.step(drag(0, (1278., 300.), (-5., 0.), 55), USERS);
    assert!(matches!(step,PortalStep::Route{target,..} if target.0 < from.0));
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

#[test]
fn window_edges_hold_through_reversal_and_up_without_limiting_the_next_drag() {
    for device in [true, false] {
        let mut portal = ViewerPortal::new();
        let g = geom();
        let from = enter_at(&mut portal, g, PICTURE.mid(), 0);
        let frame = Rect::new(from.0 - 100., from.1 - 16., 480., 280.);
        portal.step(down(0, from, 3), USERS);
        portal.grab_window(frame, from);
        let bounds = g.display_bounds;
        let top_left = (bounds.x + 100., bounds.y + 24. + 16.);
        let bottom_right = (bounds.max_x() - 380., bounds.max_y() - 264.);
        let mut last = from;
        for (i, (dx, dy, want)) in [
            (1000., 1000., bottom_right),
            (-1., 0., (bottom_right.0 - 1279. / 640., bottom_right.1)),
            (-1000., 1000., (top_left.0, bottom_right.1)),
            (-1000., -1000., top_left),
            (1000., -1000., (bottom_right.0, top_left.1)),
            (0., 1000., bottom_right),
        ]
        .into_iter()
        .enumerate()
        {
            let mut input = drag(0, last, (dx, dy), 60 + i as u64);
            if device {
                input.motion = PortalMotion::Relative((dx, dy));
            }
            let PortalStep::Route {
                target,
                surrogate,
                held: true,
                ..
            } = portal.step(input, USERS)
            else {
                panic!("lost drag at {i}")
            };
            assert_close(target, want, 1e-6);
            assert_close(
                surrogate,
                clamp_to_rect(agent_to_viewer(want, bounds, PICTURE), g.entry),
                1e-6,
            );
            last = target;
        }
        let PortalStep::Route {
            target,
            held: false,
            ..
        } = portal.step(up(0, last, 120), USERS)
        else {
            panic!("lost release")
        };
        assert_close(target, bottom_right, 1e-6);
        assert!(!portal.dragging_window());
        portal.step(down(0, target, 125), USERS);
        let mut item = drag(0, target, (8., 0.), 140);
        item.motion = PortalMotion::Relative((8., 0.));
        assert!(
            matches!(portal.step(item,USERS),PortalStep::Route{target:t,..} if t.0>bottom_right.0)
        );
    }
}
