use super::*;
use core::time::Duration;

const USER_SCREEN: Rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
const USERS: &[Rect] = &[USER_SCREEN];
const AGENT_BOUNDS: Rect = Rect::new(1280.0, -800.0, 1280.0, 800.0);
const PICTURE: Rect = Rect::new(100.0, 100.0, 640.0, 400.0);

fn t(ms: u64) -> Stamp {
    Stamp(Duration::from_millis(ms))
}

fn geom() -> PortalGeometry {
    // 24 pt menu bar on 800 pt Agent Display -> 12 pt strip on 400 pt Viewer picture.
    PortalGeometry::new(7, 42, PICTURE, AGENT_BOUNDS, 24.0, true)
}

fn ev(kind: PortalEventKind, raw: Point, delta: Point, ms: u64) -> PortalInput {
    PortalInput {
        kind,
        raw,
        motion: PortalMotion::Quartz(delta),
        timestamp: t(ms),
        any_button_down: matches!(kind, PortalEventKind::Down(_) | PortalEventKind::Drag(_)),
    }
}

fn mv(raw: Point, delta: Point, ms: u64) -> PortalInput {
    ev(PortalEventKind::Move, raw, delta, ms)
}

fn down(btn: u8, raw: Point, ms: u64) -> PortalInput {
    ev(PortalEventKind::Down(btn), raw, (0.0, 0.0), ms)
}

fn drag(btn: u8, raw: Point, delta: Point, ms: u64) -> PortalInput {
    ev(PortalEventKind::Drag(btn), raw, delta, ms)
}

fn up(btn: u8, raw: Point, ms: u64) -> PortalInput {
    ev(PortalEventKind::Up(btn), raw, (0.0, 0.0), ms)
}

fn assert_close(actual: Point, expected: Point, eps: f64) {
    assert!(
        (actual.0 - expected.0).abs() <= eps && (actual.1 - expected.1).abs() <= eps,
        "expected {expected:?} (+/- {eps}), got {actual:?}"
    );
}

fn tablet_raw(user_pt: Point, user_screen: Rect, agent_bounds: Rect) -> Point {
    (
        agent_bounds.x + (user_pt.0 - user_screen.x) * agent_bounds.width / user_screen.width,
        agent_bounds.y + (user_pt.1 - user_screen.y) * agent_bounds.height / user_screen.height,
    )
}

fn enter_at(portal: &mut ViewerPortal, g: PortalGeometry, at: Point, ms: u64) -> Point {
    portal.set_geometry(Some(g), USERS);
    let step = portal.step(mv(at, (0.0, 0.0), ms), USERS);
    assert_eq!(step, PortalStep::ProbeEntry { geometry: g, at });
    portal
        .activate(g, PortalEventKind::Move, at, t(ms), USERS, Vec::new())
        .unwrap()
}

#[test]
fn geometry_validation_and_menubar_trimming() {
    let g = geom();
    assert!(g.is_valid() && g.can_enter());
    assert_eq!(g.entry, Rect::new(100.0, 112.0, 640.0, 388.0));
    assert!(!g.entry.contains((400.0, 105.0)));
    assert!(g.entry.contains((400.0, 112.0)));

    for bad in [
        PortalGeometry::new(1, 2, Rect::new(0., 0., 0.5, 100.), AGENT_BOUNDS, 0., true),
        PortalGeometry::new(1, 2, PICTURE, Rect::new(0., 0., 100., 0.), 0., true),
        PortalGeometry::new(
            1,
            2,
            Rect::new(f64::NAN, 0., 100., 100.),
            AGENT_BOUNDS,
            0.,
            true,
        ),
        PortalGeometry::new(1, 2, PICTURE, AGENT_BOUNDS, f64::INFINITY, true),
        PortalGeometry::new(1, 2, PICTURE, AGENT_BOUNDS, 800., true),
    ] {
        assert!(!bad.is_valid() && !bad.can_enter(), "{bad:?}");
    }

    let ineligible = PortalGeometry {
        eligible: false,
        ..g
    };
    assert!(ineligible.is_valid() && !ineligible.can_enter());
}

#[test]
fn viewer_agent_coordinate_round_trip_stays_strictly_inside_bounds() {
    for pt in [
        (PICTURE.x, PICTURE.y),
        PICTURE.mid(),
        (PICTURE.max_x() - 0.01, PICTURE.max_y() - 0.01),
        (PICTURE.max_x(), PICTURE.max_y()),
        (PICTURE.x - 50.0, PICTURE.y - 50.0),
        (PICTURE.max_x() + 50.0, PICTURE.max_y() + 50.0),
    ] {
        let agent = viewer_to_agent(pt, PICTURE, AGENT_BOUNDS);
        assert!(AGENT_BOUNDS.contains(agent), "{agent:?} outside bounds");
    }

    let interior = (260.0, 300.0);
    let agent = viewer_to_agent(interior, PICTURE, AGENT_BOUNDS);
    assert_close(agent, (1280.0 + 0.25 * 1279.0, -800.0 + 0.5 * 799.0), 1e-9);
    assert_close(
        agent_to_viewer(agent, AGENT_BOUNDS, PICTURE),
        interior,
        1e-9,
    );

    let tiny = Rect::new(500.0, 600.0, 1.0, 1.0);
    let mapped = viewer_to_agent((420.0, 300.0), PICTURE, tiny);
    assert_eq!(mapped, (500.0, 600.0));
    assert!(tiny.contains(mapped));
    assert_eq!(
        agent_to_viewer(mapped, tiny, PICTURE),
        (PICTURE.x, PICTURE.y)
    );
}

#[test]
fn entry_refuses_ineligible_menubar_strip_outside_and_held_buttons() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    let mid = (400.0, 300.0);

    assert_eq!(
        portal.step(mv(mid, (0., 0.), 1), USERS),
        PortalStep::PassThrough
    );

    portal.set_geometry(
        Some(PortalGeometry {
            eligible: false,
            ..g
        }),
        USERS,
    );
    assert_eq!(
        portal.step(mv(mid, (0., 0.), 2), USERS),
        PortalStep::PassThrough
    );

    portal.set_geometry(Some(g), USERS);
    for pt in [(400., 105.), (99., 300.), (740., 300.), (400., 500.)] {
        assert_eq!(
            portal.step(mv(pt, (0., 0.), 3), USERS),
            PortalStep::PassThrough
        );
    }

    // Outside drags (e.g. Handover window drags) must never enter.
    for blocked in [
        PortalInput {
            any_button_down: true,
            ..mv(mid, (2., 0.), 4)
        },
        PortalInput {
            any_button_down: true,
            ..ev(PortalEventKind::Scroll, mid, (0., 0.), 5)
        },
        drag(0, mid, (2., 0.), 6),
        up(0, mid, 7),
    ] {
        assert_eq!(portal.step(blocked, USERS), PortalStep::PassThrough);
    }

    assert_eq!(
        portal.step(down(0, mid, 8), USERS),
        PortalStep::ProbeEntry {
            geometry: g,
            at: mid
        }
    );

    let occ = vec![Rect::new(350.0, 250.0, 100.0, 100.0)];
    assert_eq!(
        portal.activate(g, PortalEventKind::Down(0), mid, t(8), USERS, occ),
        None
    );
    let stale = PortalGeometry { window: 99, ..g };
    assert_eq!(
        portal.activate(stale, PortalEventKind::Move, mid, t(8), USERS, Vec::new()),
        None
    );
    assert!(!portal.is_active());
}

#[test]
fn relative_motion_accumulates_deltas_past_agent_clamp_and_exits_all_four_edges() {
    let g = geom();
    let clamped_raw = (AGENT_BOUNDS.x, AGENT_BOUNDS.y);
    for (start, delta, expected_exit) in [
        ((105.0, 300.0), (-10.0, 0.0), (95.0, 300.0)),
        ((735.0, 300.0), (10.0, 0.0), (745.0, 300.0)),
        ((400.0, 115.0), (0.0, -6.0), (400.0, 109.0)),
        ((400.0, 495.0), (0.0, 10.0), (400.0, 505.0)),
    ] {
        let mut portal = ViewerPortal::new();
        let _ = enter_at(&mut portal, g, start, 10);
        let step = portal.step(mv(clamped_raw, (1.0, 0.0), 15), USERS);
        assert_eq!(portal.motion_mode(), Some(MotionMode::Relative));
        assert!(matches!(
            step,
            PortalStep::Route { surrogate, takes_over: false, held: false, .. }
            if surrogate == (start.0 + 1.0, start.1)
        ));
        let exit = portal.step(mv(clamped_raw, (delta.0 - 1.0, delta.1), 20), USERS);
        assert_eq!(
            exit,
            PortalStep::Exit {
                to: expected_exit,
                rewrite: true
            }
        );
        assert!(!portal.is_active());
    }
}

#[test]
fn relative_motion_excludes_the_entry_warp_from_the_first_delta() {
    let mut portal = ViewerPortal::new();
    let at = (110.0, 300.0);
    let target = enter_at(&mut portal, geom(), at, 10);
    let raw = (target.0 + 2.0, target.1 - 1.0);
    let delta = ((raw.0 - at.0).round(), (raw.1 - at.1).round());
    let step = portal.step(mv(raw, delta, 18), USERS);
    let PortalStep::Route { surrogate, .. } = step else {
        panic!("moving 2pt inside the Viewer lost the cursor: {step:?}");
    };
    assert_close(surrogate, (112.0, 299.0), 0.01);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Relative));
}

#[test]
fn queued_user_move_does_not_turn_the_entry_warp_into_motion() {
    let users = &[Rect::new(0., 0., 1728., 1117.)];
    let picture = Rect::new(338.52, 257., 1051.96, 680.);
    let bounds = Rect::new(1728., -1117., 1728., 1117.);
    let g = PortalGeometry::new(7, 42, picture, bounds, 24., true);
    let mut portal = ViewerPortal::new();
    portal.set_geometry(Some(g), users);
    portal
        .activate(g, PortalEventKind::Move, (340., 712.), t(0), users, vec![])
        .unwrap();
    let mut immediate = portal.clone();
    let step = immediate.step(mv((1730., -370.), (1394., -1081.), 8), users);
    let PortalStep::Route { surrogate, .. } = step else {
        panic!("unexpected exit on first move: {step:?}");
    };
    assert_close(surrogate, (340., 712.), 1.);
    for (raw, delta, ms, x) in [
        ((344., 712.), (4., 0.), 8, 344.),
        ((1734., -370.), (1394., -1081.), 16, 348.),
        ((1739., -370.), (5., 0.), 24, 353.),
    ] {
        let step = portal.step(mv(raw, delta, ms), users);
        let PortalStep::Route { surrogate, .. } = step else {
            panic!("unexpected exit at {ms} ms: {step:?}");
        };
        assert_close(surrogate, (x, 712.), 1.);
    }
    assert_eq!(portal.motion_mode(), Some(MotionMode::Relative));
}

#[test]
fn relative_drag_across_a_shared_display_edge_keeps_its_release() {
    let mut portal = ViewerPortal::new();
    let bounds = Rect::new(1280., 0., 1280., 800.);
    let g = PortalGeometry::new(7, 42, PICTURE, bounds, 24., true);
    let target = enter_at(&mut portal, g, (105., 300.), 10);
    portal.step(mv(target, (-1., 0.), 20), USERS);
    portal.step(down(0, target, 30), USERS);
    let step = portal.step(drag(0, (1272., 400.), (-16., 0.), 50), USERS);
    assert!(
        matches!(
            step,
            PortalStep::Route {
                held: true,
                surrogate: (100., 300.),
                ..
            }
        ),
        "{step:?}"
    );
    let step = portal.step(drag(0, (1285., 400.), (5., 0.), 60), USERS);
    assert!(matches!(
        step,
        PortalStep::Route {
            held: true,
            surrogate: (105., 300.),
            ..
        }
    ));
    assert!(matches!(
        portal.step(up(0, target, 70), USERS),
        PortalStep::Route { held: false, .. }
    ));
}

#[test]
fn absolute_device_auto_classifies_pre_warp_post_warp_and_zero_delta_jumps() {
    let g = geom();
    let start = (420.0, 300.0);

    // 1. Pre-warp delta origin with WindowServer quantization.
    let mut portal = ViewerPortal::new();
    enter_at(&mut portal, g, (563.492_187_5, 398.492_187_5), 10);
    let raw = (1_844.492_187_5, -356.113_281_25);
    let step = portal.step(mv(raw, (1280.0, -754.0), 15), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Absolute));
    let PortalStep::Route {
        target, surrogate, ..
    } = step
    else {
        panic!("expected Route, got {step:?}");
    };
    assert_close(surrogate, (564.492_187_5, 399.498_046_875), 0.01);
    assert_close(
        target,
        viewer_to_agent(surrogate, PICTURE, AGENT_BOUNDS),
        1e-9,
    );

    // 2. Post-warp delta origin (VirtIO reporting delta = raw - entry_target).
    let mut portal = ViewerPortal::new();
    let entry_target = enter_at(&mut portal, g, start, 10);
    let post_raw = tablet_raw((422.0, 301.0), USER_SCREEN, AGENT_BOUNDS);
    let post_delta = (
        (post_raw.0 - entry_target.0).round(),
        (post_raw.1 - entry_target.1).round(),
    );
    let step = portal.step(mv(post_raw, post_delta, 12), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Absolute));
    let PortalStep::Route { surrogate, .. } = step else {
        panic!("expected Route, got {step:?}");
    };
    assert_close(surrogate, (422.0, 301.0), 1e-6);

    // 3. Zero-delta jump where dist(proj(raw), virtual_pos) < dist(raw, last_target).
    let mut portal = ViewerPortal::new();
    enter_at(&mut portal, g, start, 10);
    let jumped_raw = tablet_raw((430.0, 305.0), USER_SCREEN, AGENT_BOUNDS);
    let step = portal.step(mv(jumped_raw, (0.0, 0.0), 12), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Absolute));
    let PortalStep::Route { surrogate, .. } = step else {
        panic!("expected Route, got {step:?}");
    };
    assert_close(surrogate, (430.0, 305.0), 1e-6);

    // 4. Relative move from entry_target never false-classifies as Absolute.
    let mut portal = ViewerPortal::new();
    let entry_target = enter_at(&mut portal, g, start, 10);
    let rel_raw = (entry_target.0 + 3.0, entry_target.1 - 2.0);
    let step = portal.step(mv(rel_raw, (3.0, -2.0), 12), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Relative));
    assert!(matches!(
        step,
        PortalStep::Route {
            surrogate: (423.0, 298.0),
            ..
        }
    ));

    // 5. Relative move across an adjacent edge never false-classifies as Absolute.
    let adjacent = Rect::new(1280.0, 0.0, 1280.0, 720.0);
    let g_adj = PortalGeometry::new(7, 42, Rect::new(640., 100., 640., 400.), adjacent, 0., true);
    let mut portal = ViewerPortal::new();
    enter_at(&mut portal, g_adj, (1279.0, 300.0), 10);
    let _ = portal.step(mv((1281.0, 300.0), (2.0, 0.0), 15), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Relative));
}

#[test]
fn absolute_device_projects_onto_left_user_display() {
    let left_user = Rect::new(-1600.0, 100.0, 1600.0, 900.0);
    let users = [left_user, USER_SCREEN];
    let g = PortalGeometry::new(
        8,
        43,
        Rect::new(-1200., 200., 800., 500.),
        AGENT_BOUNDS,
        0.,
        true,
    );

    let mut portal = ViewerPortal::new();
    portal.set_geometry(Some(g), &users);
    let start = (-805.0, 548.0);
    portal
        .activate(g, PortalEventKind::Move, start, t(10), &users, Vec::new())
        .unwrap();

    let raw = AGENT_BOUNDS.mid();
    let step = portal.step(mv(raw, (raw.0 - start.0, raw.1 - start.1), 15), &users);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Absolute));
    let PortalStep::Route { surrogate, .. } = step else {
        panic!("expected Route, got {step:?}");
    };
    assert_close(surrogate, (-800.0, 550.0), 1e-6);
}

#[test]
fn pre_warp_grace_routes_in_flight_events_and_exits_cleanly_after_grace_or_outside() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    enter_at(&mut portal, g, (400.0, 300.0), 100);

    let in_flight = portal.step(mv((405.0, 302.0), (5.0, 2.0), 130), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Unknown));
    assert_eq!(
        in_flight,
        PortalStep::Route {
            target: viewer_to_agent((405.0, 302.0), PICTURE, AGENT_BOUNDS),
            surrogate: (405.0, 302.0),
            takes_over: false,
            held: false,
        }
    );

    let expired = portal.step(mv((406.0, 302.0), (1.0, 0.0), 141), USERS);
    assert_eq!(
        expired,
        PortalStep::Exit {
            to: (406.0, 302.0),
            rewrite: false
        }
    );
    assert!(!portal.is_active());

    enter_at(&mut portal, g, (400.0, 300.0), 200);
    let left_early = portal.step(mv((50.0, 300.0), (-350.0, 0.0), 210), USERS);
    assert_eq!(
        left_early,
        PortalStep::Exit {
            to: (50.0, 300.0),
            rewrite: false
        }
    );

    let target = enter_at(&mut portal, g, (400.0, 300.0), 300);
    let _ = portal.step(mv(target, (1.0, 0.0), 305), USERS);
    let back_on_user = portal.step(mv((30.0, 30.0), (0.0, 0.0), 310), USERS);
    assert_eq!(
        back_on_user,
        PortalStep::Exit {
            to: (30.0, 30.0),
            rewrite: false
        }
    );
}

#[test]
fn edge_flush_anti_pingpong_clamps_inside_unless_occluded() {
    let flush_pic = Rect::new(640.0, 100.0, 640.0, 400.0);
    let g = PortalGeometry::new(7, 42, flush_pic, AGENT_BOUNDS, 0.0, true);
    let mut portal = ViewerPortal::new();
    let target = enter_at(&mut portal, g, (1278.0, 300.0), 10);

    let step = portal.step(mv(target, (15.0, 0.0), 15), USERS);
    assert!(portal.is_active());
    assert_eq!(
        step,
        PortalStep::Route {
            target: viewer_to_agent((1279.0, 300.0), flush_pic, AGENT_BOUNDS),
            surrogate: (1279.0, 300.0),
            takes_over: false,
            held: false,
        }
    );

    let occ = vec![Rect::new(1270.0, 200.0, 10.0, 200.0)];
    assert_eq!(portal.set_occluders(occ, USERS), Some((1279.0, 300.0)));
    assert!(!portal.is_active());
}

#[test]
fn left_click_slop_swallows_tremors_and_releases_at_press_start() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    let start = (400.0, 300.0);
    let start_target = enter_at(&mut portal, g, start, 10);

    assert_eq!(
        portal.step(down(0, start_target, 15), USERS),
        PortalStep::Route {
            target: start_target,
            surrogate: start,
            takes_over: true,
            held: true,
        }
    );

    let mut held = mv(start_target, (0.25, 0.), 26);
    held.any_button_down = true;
    for event in [
        drag(0, start_target, (1., 1.), 20),
        drag(0, start_target, (1., 0.5), 25),
        held,
    ] {
        assert_eq!(
            portal.step(event, USERS),
            PortalStep::Swallow { surrogate: start }
        );
        assert_eq!(portal.target(), Some(start_target));
    }
    assert_eq!(portal.set_geometry(Some(g), USERS), None);
    assert_eq!(portal.target(), Some(start_target));

    assert_eq!(
        portal.step(up(0, start_target, 30), USERS),
        PortalStep::Route {
            target: start_target,
            surrogate: start,
            takes_over: false,
            held: false,
        }
    );

    assert_eq!(portal.surrogate(), Some(start));
    assert_eq!(portal.target(), Some(start_target));

    // Crossing >= 3pt routes drag and never re-swallows on pullback.
    let _ = portal.step(down(0, start_target, 40), USERS);
    assert!(matches!(
        portal.step(drag(0, start_target, (3.0, 0.0), 45), USERS),
        PortalStep::Route { held: true, .. }
    ));
    assert!(matches!(
        portal.step(drag(0, start_target, (-3.0, 0.0), 50), USERS),
        PortalStep::Route { held: true, .. }
    ));
}

#[test]
fn relative_drag_clamps_to_entry_with_zero_pullback_deadzone() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    let target = enter_at(&mut portal, g, (730.0, 300.0), 10);

    let _ = portal.step(down(0, target, 15), USERS);
    let clamped = portal.step(drag(0, target, (100.0, 0.0), 20), USERS);
    assert!(portal.is_active());
    assert_eq!(
        clamped,
        PortalStep::Route {
            target: viewer_to_agent((739.0, 300.0), PICTURE, AGENT_BOUNDS),
            surrogate: (739.0, 300.0),
            takes_over: false,
            held: true,
        }
    );

    let pulled = portal.step(drag(0, target, (-5.0, 0.0), 25), USERS);
    assert_eq!(
        pulled,
        PortalStep::Route {
            target: viewer_to_agent((734.0, 300.0), PICTURE, AGENT_BOUNDS),
            surrogate: (734.0, 300.0),
            takes_over: false,
            held: true,
        }
    );

    assert!(matches!(
        portal.step(up(0, target, 30), USERS),
        PortalStep::Route { held: false, .. }
    ));
    assert!(portal.is_active());
}

#[test]
fn absolute_drag_tracks_unclamped_and_delivers_then_exits_on_outside_up() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    let start = (420.0, 300.0);
    enter_at(&mut portal, g, start, 10);

    let r1 = tablet_raw((421.0, 300.0), USER_SCREEN, AGENT_BOUNDS);
    let _ = portal.step(mv(r1, (r1.0 - start.0, r1.1 - start.1), 15), USERS);
    assert_eq!(portal.motion_mode(), Some(MotionMode::Absolute));

    let _ = portal.step(down(0, r1, 20), USERS);
    let r_out = tablet_raw((800.0, 300.0), USER_SCREEN, AGENT_BOUNDS);
    let expected_target = viewer_to_agent((800.0, 300.0), PICTURE, AGENT_BOUNDS);
    assert_eq!(
        portal.step(drag(0, r_out, (379.0, 0.0), 25), USERS),
        PortalStep::Route {
            target: expected_target,
            surrogate: (739.0, 300.0),
            takes_over: false,
            held: true,
        }
    );

    assert_eq!(
        portal.step(up(0, r_out, 30), USERS),
        PortalStep::DeliverThenExit {
            target: expected_target,
            exit_to: (800.0, 300.0),
            held: false,
        }
    );
    assert!(!portal.is_active());
}

#[test]
fn occluder_exits_on_hover_and_defers_exit_until_drag_release() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    let target = enter_at(&mut portal, g, (200.0, 300.0), 10);
    assert_eq!(
        portal.set_occluders(vec![Rect::new(400., 100., 400., 400.)], USERS),
        None
    );

    let exit = portal.step(mv(target, (210.0, 0.0), 15), USERS);
    assert_eq!(
        exit,
        PortalStep::Exit {
            to: (410.0, 300.0),
            rewrite: true
        }
    );
    assert!(!portal.is_active());

    let target = enter_at(&mut portal, g, (200.0, 300.0), 20);
    let _ = portal.step(down(0, target, 25), USERS);
    let _ = portal.step(drag(0, target, (10.0, 0.0), 30), USERS);
    assert_eq!(
        portal.set_occluders(vec![Rect::new(150., 250., 100., 100.)], USERS),
        None
    );
    assert!(portal.is_active());
    assert_eq!(
        portal.step(up(0, target, 35), USERS),
        PortalStep::DeliverThenExit {
            target: viewer_to_agent((210.0, 300.0), PICTURE, AGENT_BOUNDS),
            exit_to: (210.0, 300.0),
            held: false,
        }
    );
    assert!(!portal.is_active());
}

#[test]
fn geometry_updates_and_force_exit_cover_all_invalidation_causes() {
    let g = geom();
    let cases = [
        (None, true),
        (
            Some(PortalGeometry {
                eligible: false,
                ..g
            }),
            true,
        ),
        (Some(PortalGeometry { display: 99, ..g }), true),
        (Some(PortalGeometry { window: 99, ..g }), true),
        (
            Some(PortalGeometry::new(
                7,
                42,
                Rect::new(500., 100., 640., 400.),
                AGENT_BOUNDS,
                24.,
                true,
            )),
            true,
        ),
        (
            Some(PortalGeometry::new(
                7,
                42,
                Rect::new(150., 100., 640., 400.),
                AGENT_BOUNDS.offset(100., 0.),
                24.,
                true,
            )),
            false,
        ),
    ];
    for (next, should_exit) in cases {
        let mut portal = ViewerPortal::new();
        enter_at(&mut portal, g, (400.0, 300.0), 10);
        let exited = portal.set_geometry(next, USERS);
        assert_eq!(exited.is_some(), should_exit, "{next:?}");
        assert_eq!(portal.is_active(), !should_exit);
        if should_exit {
            assert_eq!(exited, Some((400.0, 300.0)));
        }
    }

    let mut portal = ViewerPortal::new();
    let target = enter_at(&mut portal, g, (400.0, 300.0), 10);
    let _ = portal.step(down(0, target, 15), USERS);
    let shifted = PortalGeometry::new(
        7,
        42,
        Rect::new(500., 100., 640., 400.),
        AGENT_BOUNDS,
        24.,
        true,
    );
    assert_eq!(portal.set_geometry(Some(shifted), USERS), None);
    assert!(portal.is_active());

    assert_eq!(portal.force_exit(USERS), Some((500.0, 300.0)));
    assert_eq!(portal.force_exit(USERS), None);
    assert!(!portal.is_active());
}

#[test]
fn force_exit_falls_back_when_no_user_display_is_available() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    enter_at(&mut portal, g, (500., 300.), 0);

    // Even when display reconfiguration leaves `users` transiently empty,
    // `force_exit` still returns a finite fallback return point so the runtime
    // always releases `PointerTurn` and re-enables `cursor_guard`.
    assert_eq!(portal.force_exit(&[]), Some((500.0, 300.0)));
    assert!(!portal.is_active());
    assert_eq!(portal.force_exit(&[]), None);
}

#[test]
fn scroll_takes_over_and_multi_button_hold_stays_held_until_last_release() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    let target = enter_at(&mut portal, g, (400.0, 300.0), 10);

    assert_eq!(
        portal.step(ev(PortalEventKind::Scroll, target, (0.0, 0.0), 15), USERS),
        PortalStep::Route {
            target,
            surrogate: (400.0, 300.0),
            takes_over: true,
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
fn non_finite_inputs_never_poison_portal_state() {
    let g = geom();
    let mut portal = ViewerPortal::new();
    portal.set_geometry(Some(g), USERS);
    assert_eq!(
        portal.step(mv((f64::NAN, 300.0), (0.0, 0.0), 10), USERS),
        PortalStep::PassThrough
    );

    let target = enter_at(&mut portal, g, (400.0, 300.0), 20);
    let step = portal.step(mv(target, (f64::NAN, f64::INFINITY), 25), USERS);
    assert!(matches!(
        step,
        PortalStep::Route {
            surrogate: (400.0, 300.0),
            ..
        }
    ));

    let exit = portal.step(mv((f64::NAN, 0.0), (0.0, 0.0), 30), USERS);
    assert_eq!(
        exit,
        PortalStep::Exit {
            to: (400.0, 300.0),
            rewrite: true
        }
    );
    assert!(!portal.is_active());
}
