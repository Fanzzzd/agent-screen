use super::*;

#[test]
fn scroll_takes_over_and_multi_button_hold_stays_held_until_last_release() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    let target = enter_at(&mut portal, g, (400.0, 300.0), 10);
    assert!(PortalEventKind::Scroll.takes_over());
    assert!(PortalEventKind::Down(0).takes_over());
    assert!(!PortalEventKind::Up(0).takes_over());
    assert!(!PortalEventKind::Move.takes_over());

    assert_eq!(
        portal.step(ev(PortalEventKind::Scroll, target, (0.0, 0.0), 15), USERS),
        PortalStep::Route {
            target,
            surrogate: (400.0, 300.0),
            held: false,
        }
    );

    let _ = portal.step(down(0, target, 20), USERS);
    let _ = portal.step(down(1, target, 25), USERS);
    assert!(matches!(
        portal.step(up(0, target, 30), USERS),
        PortalStep::Route { held: true, .. }
    ));
    assert!(portal.has_buttons_held());
    assert!(matches!(
        portal.step(up(1, target, 35), USERS),
        PortalStep::Route { held: false, .. }
    ));
    assert!(!portal.has_buttons_held());
}

#[test]
fn first_reversal_after_click_uses_the_corrected_origin() {
    let mut p = ViewerPortal::new();
    let at = (336.25, 129.25);
    let target = enter_at(&mut p, geom(), at, 0);
    let raw = (1768., -733.);
    let corrected = (1752., -742.);
    let mut approach = mv(raw, (0., 0.), 10);
    approach.motion = PortalMotion::Relative((0., 0.));
    p.step(approach, USERS);
    p.step(down(0, raw, 20), USERS);
    p.note_pointer_warp(raw, corrected, t(25));
    let mut queued = p.clone();
    assert_eq!(
        queued.step(drag(0, (1769., -733.), (1., 0.), 21), USERS),
        PortalStep::Hold { target }
    );
    queued.step(drag(0, (1764., -742.), (-5., -9.), 30), USERS);
    assert_eq!(queued.surrogate(), Some((at.0 + 13., at.1)));
    p.step(up(0, corrected, 220), USERS);
    assert_eq!(p.target(), Some(target));
    let mut repost = p.clone();
    repost.step(mv(raw, (0., 0.), 226), USERS);
    assert_eq!(repost.surrogate(), Some(at));
    repost.step(mv((1764., -742.), (-4., -9.), 239), USERS);
    assert_eq!(repost.surrogate(), Some((at.0 + 12., at.1)));
    p.step(mv((1764., -742.), (-4., -9.), 239), USERS);
    assert_eq!(p.surrogate(), Some((at.0 + 12., at.1)));
}

fn grab_window_at_center() -> (ViewerPortal, Point) {
    let mut p = ViewerPortal::new();
    let from = enter_at(&mut p, geom(), PICTURE.mid(), 0);
    p.step(down(0, from, 10), USERS);
    p.grab_window(Rect::new(from.0 - 100., from.1 - 16., 480., 280.), from);
    (p, from)
}

#[test]
fn queued_window_drag_keeps_a_constant_speed_across_pointer_corrections() {
    let (mut p, from) = grab_window_at_center();
    let start = PICTURE.mid();
    let mut hardware = from;
    let mut last = from;
    let mut pending = None;
    let mut expected = start;
    let travel = [4.; 12].into_iter().chain([0., 0.]).chain([-4.; 12]);
    for (ms, dx) in (20..).step_by(8).zip(travel) {
        let raw = (hardware.0 + dx, hardware.1);
        let delta = (raw.0 - last.0, raw.1 - last.1);
        let PortalStep::Route {
            target, surrogate, ..
        } = p.step(drag(0, raw, delta, ms), USERS)
        else {
            panic!("lost drag");
        };
        hardware = pending.take().unwrap_or(raw);
        if let Some(at) = p.pointer_correction(
            PortalEventKind::Drag(0),
            PortalMotion::Quartz(delta),
            raw,
            || None,
        ) {
            p.note_pointer_warp(raw, at, t(ms + 10));
            pending = Some(at);
        }
        last = raw;
        expected.0 += dx;
        assert_close(surrogate, expected, 1e-6);
        assert_close(
            target,
            viewer_to_agent(expected, PICTURE, AGENT_BOUNDS),
            1e-6,
        );
    }
    assert_eq!(
        p.step(up(0, from, 260), USERS),
        PortalStep::Route {
            target: from,
            surrogate: start,
            held: false
        }
    );
}

#[test]
fn slow_window_drag_crosses_click_slop_after_three_points_of_travel() {
    let (mut p, from) = grab_window_at_center();
    for i in 1_u32..=12 {
        let raw = (from.0 + f64::from(i) / 4., from.1);
        let step = p.step(drag(0, raw, (0., 0.), 10 + u64::from(i)), USERS);
        if i < 12 {
            assert_eq!(step, PortalStep::Hold { target: from });
        } else {
            assert_eq!(p.target(), Some((from.0 + 6., from.1)));
        }
    }
}

#[test]
fn a_queued_window_drag_keeps_subpoint_travel_when_quartz_rounds() {
    let (mut p, from) = grab_window_at_center();
    let point = |x| (from.0 + x, from.1);
    p.step(drag(0, point(3.75), (4., 0.), 20), USERS);
    assert_eq!(p.target(), Some(point(7.5)));
    p.note_pointer_warp(point(3.75), point(8.), t(30));
    p.step(drag(0, point(4.), (0., 0.), 25), USERS);
    assert_eq!(p.target(), Some(point(8.)));
    p.step(drag(0, point(4.), (0., 0.), 35), USERS);
    assert_eq!(p.target(), Some(from));
}

#[test]
fn a_drag_uses_only_the_latest_correction_at_sample_time() {
    let (mut p, from) = grab_window_at_center();
    let point = |x| (from.0 + x, from.1);
    for (ms, x) in [(20, 4.), (22, 8.), (24, 12.)] {
        let mut sample = drag(0, point(x), (4., 0.), ms);
        sample.motion = PortalMotion::Relative((4., 0.));
        p.step(sample, USERS);
        p.note_pointer_warp(point(x), p.target().unwrap(), t(ms + 10));
    }
    p.step(drag(0, point(13.), (1., 0.), 32), USERS);
    assert_eq!(p.target(), Some(point(18.)));
    p.step(drag(0, point(22.), (9., 0.), 40), USERS);
    assert_eq!(p.target(), Some(point(14.)));
}

#[test]
fn tiny_drag_after_cursor_correction_keeps_its_direction() {
    let mut p = ViewerPortal::new();
    let g = PortalGeometry::new(
        7,
        42,
        Rect::new(338.1, 268., 1052.8, 658.),
        Rect::new(1728., -800., 1280., 800.),
        30.,
        true,
    );
    let start = agent_to_viewer((2250.5, -450.5), g.display_bounds, g.picture);
    let first = enter_at(&mut p, g, start, 0);
    let mut approach = mv(first, (0., 0.), 5);
    approach.motion = PortalMotion::Relative((0., 0.));
    p.step(approach, USERS);
    p.step(down(0, first, 10), USERS);
    let raw = (2255.5, -450.5);
    p.step(drag(0, raw, (5., 0.), 20), USERS);
    p.note_pointer_warp(raw, (2257., -451.), t(21));
    let (x, y) = p.target().unwrap();
    p.step(drag(0, (x + 0.25, y - 0.125), (0., 0.), 42), USERS);
    assert_close(
        p.surrogate().unwrap(),
        (start.0 + 5.25, start.1 - 0.125),
        1e-6,
    );
}

#[test]
fn quartz_drag_keeps_fractional_motion_across_a_hold_and_a_warp() {
    let mut p = ViewerPortal::new();
    let at = (418.25, 340.5);
    let first = enter_at(&mut p, geom(), at, 0);
    let mut approach = mv(first, (0., 0.), 10);
    approach.motion = PortalMotion::Relative((0., 0.));
    p.step(approach, USERS);
    p.step(down(0, first, 20), USERS);
    let mut expected = at;
    for (dx, dy, rounded) in [
        (0.75, 0.25, (1., 0.)),
        (2.315, 0.426, (2., 0.)),
        (5.787, 1.065, (6., 1.)),
    ] {
        let last = p.target().unwrap();
        let raw = (last.0 + dx, last.1 + dy);
        let step = p.step(drag(0, raw, rounded, 40), USERS);
        expected = (expected.0 + dx, expected.1 + dy);
        if expected.0 - at.0 < 3. {
            assert_eq!(step, PortalStep::Hold { target: first });
        } else {
            assert_close(p.surrogate().unwrap(), expected, 1e-6);
            let (x, y) = p.target().unwrap();
            p.note_pointer_warp(raw, (x.round(), y.round()), t(40));
        }
    }
}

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
fn control_release_keeps_the_press_even_after_title_detection_rejects_a_window_drag() {
    let at = (133., 127.);
    let mut p = ViewerPortal::new();
    let first = enter_at(&mut p, geom(), at, 0);
    let mut approach = mv(first, (0., 0.), 10);
    approach.motion = PortalMotion::Relative((0., 0.));
    p.step(approach, USERS);
    let target = p.target().unwrap();
    for i in 1..=5 {
        p.step(down(0, target, i * 100), USERS);
        p.grab_window(
            Rect::new(target.0 - 16., target.1 - 14., 1100., 700.),
            target,
        );
        p.release_window();
        assert!(matches!(
            p.step(drag(0, target, (0., -1.), i * 100 + 10), USERS),
            PortalStep::Hold { .. }
        ));
        assert_eq!(
            p.step(up(0, (1278., 300.), i * 100 + 80), USERS),
            PortalStep::Route {
                target,
                surrogate: at,
                held: false
            }
        );
        assert!(!p.dragging_window());
    }
}

#[test]
fn only_motion_or_a_new_picture_can_change_the_next_click_target() {
    let mut p = ViewerPortal::new();
    let at = (173., 141.);
    let hovered = enter_at(&mut p, geom(), at, 0);
    let stale = (170., 136.);
    for input in [down(0, stale, 5), up(0, stale, 8)] {
        assert!(
            matches!(p.step(input, USERS), PortalStep::Route { target, surrogate, .. }
            if target == hovered && surrogate == at)
        );
    }
    let mut shifted = geom();
    shifted.picture = shifted.picture.offset(10., 0.);
    shifted.entry = shifted.entry.offset(10., 0.);
    p.set_geometry(Some(shifted), USERS);
    for input in [down(0, hovered, 45), up(0, hovered, 60)] {
        assert!(
            matches!(p.step(input, USERS), PortalStep::Route { target, surrogate, .. }
            if target == (hovered.0 - 20., hovered.1) && surrogate == at)
        );
    }
}

#[test]
fn queued_release_coordinates_alone_cannot_turn_a_click_into_a_drag() {
    let at = (133., 127.);
    let mut p = ViewerPortal::new();
    p.set_geometry(Some(geom()), USERS);
    let target = p
        .activate(geom(), PortalEventKind::Down(0), at, t(1), USERS, vec![])
        .unwrap();
    assert_eq!(
        p.step(up(0, (133., 119.), 20), USERS),
        PortalStep::Route {
            target,
            surrogate: at,
            held: false
        }
    );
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
    assert_close(target, (last.0 - 4. * 2., last.1), 1e-6);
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
    let sample = drag(0, raw, (379., 0.), 60);
    portal.step(sample, USERS);
    assert_eq!(
        portal.pointer_correction(sample.kind, sample.motion, raw, || None),
        None
    );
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
fn a_late_control_hit_recovers_the_unclipped_relative_drag() {
    let mut p = ViewerPortal::new();
    let from = enter_at(&mut p, geom(), PICTURE.mid(), 0);
    p.step(down(0, from, 1), USERS);
    p.grab_window(AGENT_BOUNDS, from);
    for dx in [2., 10., 0.25, -4.] {
        let mut input = drag(0, from, (dx, 0.), 8);
        input.motion = PortalMotion::Relative((dx, 0.));
        p.step(input, USERS);
        assert_eq!(p.target(), Some(from));
    }
    p.release_window();
    let PortalStep::Route { target, .. } = p.step(up(0, from, 45), USERS) else {
        panic!("missing control release")
    };
    assert_eq!(target, (from.0 + 16.5, from.1));
}

#[test]
fn subpoint_motion_inside_the_last_viewer_point_is_not_truncated() {
    let mut p = ViewerPortal::new();
    let start = (739.75, 499.75);
    let first = enter_at(&mut p, geom(), start, 0);
    assert_eq!(p.surrogate(), Some(start));
    p.step(down(0, first, 5), USERS);
    assert_eq!(p.surrogate(), Some(start));
    let mut step = drag(0, first, (0., 0.), 20);
    step.motion = PortalMotion::Relative((0., -4.));
    p.step(step, USERS);
    assert_eq!(p.surrogate(), Some((739.75, 495.75)));
    assert_eq!(p.target(), Some((first.0, first.1 - 7.5)));
    step.motion = PortalMotion::Relative((0.5, 0.));
    p.step(step, USERS);
    let edge = p.surrogate().unwrap();
    assert!(edge.0 >= start.0 && PICTURE.contains(edge));
}

#[test]
fn drag_threshold_counts_motion_beyond_the_clamped_edge() {
    let mut p = ViewerPortal::new();
    let target = enter_at(&mut p, geom(), (738., 300.), 0);
    p.step(down(0, target, 1), USERS);
    let mut step = drag(0, target, (2., 0.), 2);
    step.motion = PortalMotion::Relative((2., 0.));
    assert!(matches!(p.step(step, USERS), PortalStep::Hold { .. }));
    step.timestamp = t(3);
    assert!(matches!(
        p.step(step, USERS),
        PortalStep::Route { held: true, .. }
    ));
    let edge = PICTURE.max_x().next_down();
    assert_eq!(p.surrogate(), Some((edge, 300.)));
    step.motion = PortalMotion::Relative((-1., 0.));
    p.step(step, USERS);
    assert_eq!(p.surrogate(), Some((edge - 1., 300.)));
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
    assert!(matches!(p.step(down(0, first, 5), USERS),
        PortalStep::Route { target,.. } if target == (first.0 + 24., first.1)));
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
fn a_fractional_grab_stays_inside_even_when_appkit_tracks_whole_points() {
    let g = PortalGeometry::new(
        7,
        42,
        Rect::new(338., 246., 1053., 702.),
        Rect::new(1728., -1717., 900., 600.),
        30.,
        true,
    );
    let frame = Rect::new(2198., -1561., 230., 408.);
    let from = (2237.1, -1548.76);
    let start = agent_to_viewer(from, g.display_bounds, g.picture);
    let mut p = ViewerPortal::new();
    enter_at(&mut p, g, start, 0);
    p.step(down(0, from, 1), USERS);
    p.grab_window(frame, from);
    for direction in [-1., 1.] {
        let mut sample = drag(0, from, (0., 0.), 60);
        sample.motion = PortalMotion::Relative((direction * 1600., direction * 1600.));
        p.step(sample, USERS);
        let (x, y) = p.target().unwrap();
        let left = x.round() - (from.0 - frame.x);
        let top = y.round() - (from.1 - frame.y);
        assert!(left >= 1728. && left + frame.width <= 2628., "left {left}");
        assert!(top >= -1687. && top + frame.height <= -1117., "top {top}");
    }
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
            (-1., 0., (bottom_right.0 - 2., bottom_right.1)),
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
