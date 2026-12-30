#![cfg(test)]

mod drag;
mod posted;
mod presses;
mod timelines;
mod window;

use PortalEventKind::{Down, Drag, Move, Scroll, Up};
use PortalStep::{DeliverThenExit, Exit, Hold, PassThrough, ProbeEntry, Route};
use agent_screen_model::{model::Rect, pointer_turn::Stamp, viewer_portal::*};
use core::time::Duration;

const USER_SCREEN: Rect = Rect::new(0., 0., 1280., 720.);
const USERS: &[Rect] = &[USER_SCREEN];
const AGENT_BOUNDS: Rect = Rect::new(1280., -800., 1280., 800.);
const PICTURE: Rect = Rect::new(100., 100., 640., 400.);
const CENTER: Point = (420., 300.);
const STILL: Point = (0., 0.);

fn t(ms: u64) -> Stamp {
    Stamp(Duration::from_millis(ms))
}

fn geom() -> PortalGeometry {
    PortalGeometry::new(7, 42, PICTURE, AGENT_BOUNDS, 24., true)
}

fn ev(kind: PortalEventKind, raw: Point, delta: Point, ms: u64) -> PortalInput {
    PortalInput {
        kind,
        raw,
        motion: PortalMotion::quartz(delta, STILL),
        timestamp: t(ms),
        any_button_down: matches!(kind, Drag(_)),
    }
}

fn mv(raw: Point, delta: Point, ms: u64) -> PortalInput {
    ev(Move, raw, delta, ms)
}

fn down(btn: u8, raw: Point, ms: u64) -> PortalInput {
    ev(Down(btn), raw, STILL, ms)
}

fn drag(btn: u8, raw: Point, delta: Point, ms: u64) -> PortalInput {
    ev(Drag(btn), raw, delta, ms)
}

fn up(btn: u8, raw: Point, ms: u64) -> PortalInput {
    ev(Up(btn), raw, STILL, ms)
}

fn device(kind: PortalEventKind, raw: Point, delta: Point, ms: u64) -> PortalInput {
    PortalInput {
        motion: PortalMotion::Relative(delta),
        ..ev(kind, raw, delta, ms)
    }
}

trait Gesture {
    fn send(&mut self, input: PortalInput) -> PortalStep;
    fn send_in(&mut self, input: PortalInput, users: &[Rect]) -> PortalStep;
    #[track_caller]
    fn corrected(&mut self, input: PortalInput, ms: u64) -> Point;
    #[track_caller]
    fn title(&mut self, frame: Rect) -> WindowPress;
}

impl Gesture for ViewerPortal {
    fn send(&mut self, input: PortalInput) -> PortalStep {
        self.send_in(input, USERS)
    }

    fn send_in(&mut self, input: PortalInput, users: &[Rect]) -> PortalStep {
        self.prepare(input, users)
            .deliver(|| None, |_| Some(input.timestamp))
    }

    fn corrected(&mut self, input: PortalInput, ms: u64) -> Point {
        let mut correction = None;
        self.prepare(input, USERS).deliver(
            || None,
            |at| {
                correction = Some(at);
                Some(t(ms))
            },
        );
        correction.expect("expected a hardware correction")
    }

    fn title(&mut self, frame: Rect) -> WindowPress {
        self.press_window(frame, WindowHit::Title)
            .expect("title press")
    }
}

#[track_caller]
fn assert_close(actual: Point, expected: Point, eps: f64) {
    assert!(
        (actual.0 - expected.0).abs() <= eps && (actual.1 - expected.1).abs() <= eps,
        "expected {expected:?} (+/- {eps}), got {actual:?}"
    );
}

fn tablet_raw(at: Point) -> Point {
    (
        AGENT_BOUNDS.x + at.0,
        AGENT_BOUNDS.y + at.1 * AGENT_BOUNDS.height / USER_SCREEN.height,
    )
}

fn exit(to: Point, rewrite: bool) -> PortalStep {
    Exit { to, rewrite }
}

fn route(target: Point, surrogate: Point, held: bool) -> PortalStep {
    Route {
        target,
        surrogate,
        held,
    }
}

#[track_caller]
fn routed(step: PortalStep) -> (Point, Point) {
    let Route {
        target, surrogate, ..
    } = step
    else {
        panic!("expected a route, got {step:?}")
    };
    (target, surrogate)
}

#[track_caller]
fn enter_at(p: &mut ViewerPortal, g: PortalGeometry, at: Point, ms: u64) -> Point {
    p.set_geometry(Some(g), USERS);
    assert_eq!(p.send(mv(at, STILL, ms)), ProbeEntry { geometry: g, at });
    p.activate(g, Move, at, t(ms), USERS, vec![]).unwrap()
}

#[track_caller]
fn visit(g: PortalGeometry, at: Point, ms: u64) -> (ViewerPortal, Point) {
    let mut p = ViewerPortal::new();
    let target = enter_at(&mut p, g, at, ms);
    (p, target)
}

fn title_frame(at: Point) -> Rect {
    Rect::new(at.0 - 100., at.1 - 16., 480., 280.)
}

fn grabbed() -> (ViewerPortal, Point) {
    let (mut p, from) = visit(geom(), CENTER, 0);
    p.send(down(0, from, 10));
    p.title(title_frame(from));
    (p, from)
}

#[test]
fn geometry_validation_and_menubar_trimming() {
    let g = geom();
    assert!(g.is_valid() && g.can_enter());
    assert_eq!(g.entry, Rect::new(100., 112., 640., 388.));
    assert!(!g.entry.contains((400., 105.)));
    assert!(g.entry.contains((400., 112.)));
    let invalid = |picture, bounds, menu| PortalGeometry::new(1, 2, picture, bounds, menu, true);
    for bad in [
        invalid(Rect::new(0., 0., 0.5, 100.), AGENT_BOUNDS, 0.),
        invalid(PICTURE, Rect::new(0., 0., 100., 0.), 0.),
        invalid(Rect::new(f64::NAN, 0., 100., 100.), AGENT_BOUNDS, 0.),
        invalid(PICTURE, AGENT_BOUNDS, f64::INFINITY),
        invalid(PICTURE, AGENT_BOUNDS, 800.),
    ] {
        assert!(!bad.is_valid() && !bad.can_enter(), "{bad:?}");
    }
    let blocked = PortalGeometry {
        eligible: false,
        ..g
    };
    assert!(blocked.is_valid() && !blocked.can_enter());
}

#[test]
fn resizing_the_display_preserves_the_menu_in_display_points() {
    let g = PortalGeometry {
        window_origin: (42., 87.),
        ..geom()
    };
    let resized = g.with_display_bounds(Rect::new(1280., -1600., 2560., 1600.));
    assert_eq!(resized.entry, Rect::new(100., 106., 640., 394.));
    assert_eq!(resized.with_display_bounds(AGENT_BOUNDS), g);
}

#[test]
fn visible_clip_blocks_clipped_displays_and_keeps_projection_scale() {
    let laptop = Rect::new(0., 0., 500., 800.);
    let external = Rect::new(500., 0., 1200., 800.);
    let users = [laptop, external];

    // Window stranded on laptop Space while its card is wholly on the external display.
    let stranded = PortalGeometry::new(
        1,
        2,
        Rect::new(520., 100., 640., 400.),
        AGENT_BOUNDS,
        24.,
        true,
    )
    .with_visible_clip(Some(laptop));
    assert!(!stranded.is_valid());
    assert!(!stranded.can_enter());
    let mut portal = ViewerPortal::new();
    portal.set_geometry(Some(stranded), &users);
    assert_eq!(portal.send(mv((700., 300.), STILL, 1)), PassThrough);

    // Window straddling the seam (x=100..740), clipped to laptop (x=0..500):
    // visible half enters with unclipped picture scaling, crossing x=500 exits cleanly.
    let straddling = geom().with_visible_clip(Some(laptop));
    assert_eq!(straddling.active_entry(), Rect::new(100., 112., 400., 388.));
    assert_eq!(
        straddling
            .with_display_bounds(Rect::new(1280., -1600., 2560., 1600.))
            .active_entry(),
        Rect::new(100., 106., 400., 394.)
    );
    portal.set_geometry(Some(straddling), &users);
    assert_eq!(portal.send(mv((600., 300.), STILL, 2)), PassThrough);
    let inside = (490., 300.);
    assert_eq!(
        portal.send(mv(inside, STILL, 3)),
        ProbeEntry {
            geometry: straddling,
            at: inside
        }
    );
    let target = portal
        .activate(straddling, Move, inside, t(3), &users, vec![])
        .expect("visible half activates");
    // Unclipped picture x=100..740 maps x=490 -> 1280 + (390/640)*1280 = 2060.
    assert_close(target, (2060., -400.), 1e-9);
    // Moving 20 pt right across the seam exits at x=510 on the external display.
    assert_eq!(
        portal.send(mv(target, (20., 0.), 4)),
        Exit {
            to: (510., 300.),
            rewrite: true
        }
    );

    // Clip tightening past the active cursor forces exit when unheld, and clamps when held.
    let inside = (490., 300.);
    let _ = portal
        .activate(straddling, Move, inside, t(5), &users, vec![])
        .expect("re-enters on visible half");
    let tighter = geom().with_visible_clip(Some(Rect::new(0., 0., 400., 800.)));
    assert_eq!(portal.set_geometry(Some(tighter), &users), Some(inside));
    assert!(!portal.is_active());

    portal.set_geometry(Some(straddling), &users);
    let held_target = portal
        .activate(straddling, Down(0), inside, t(6), &users, vec![])
        .expect("enters with primary button held");
    let _ = held_target;
    assert_eq!(portal.set_geometry(Some(tighter), &users), None);
    assert!(portal.is_active());
}

#[test]
fn a_held_button_is_released_on_the_agent_display_after_the_picture_disappears() {
    let laptop = Rect::new(0., 0., 500., 720.);
    let shown = geom().with_visible_clip(Some(laptop));
    let gone = geom().with_visible_clip(Some(Rect::default()));
    let inside = (300., 300.);
    let from = (1680., -400.);

    // Hovering ends the visit at once.
    let (mut p, _) = visit(shown, inside, 0);
    assert_eq!(p.set_geometry(Some(gone), USERS), Some(inside));

    // A click.
    enter_at(&mut p, shown, inside, 10);
    p.send(down(0, from, 20));
    assert_eq!(p.set_geometry(Some(gone), USERS), None);
    let released = DeliverThenExit {
        target: from,
        exit_to: inside,
    };
    assert_eq!(p.send(up(0, from, 30)), released);
    assert_eq!(p.send(mv(inside, STILL, 40)), PassThrough);

    // A drag goes on in the part last shown.
    enter_at(&mut p, shown, inside, 50);
    p.send(down(0, from, 60));
    assert_eq!(p.set_geometry(Some(gone), USERS), None);
    let (at, _) = routed(p.send(drag(0, from, (50., 0.), 70)));
    assert_eq!(at, (1780., -400.));
    let released = DeliverThenExit {
        target: at,
        exit_to: (350., 300.),
    };
    assert_eq!(p.send(up(0, at, 80)), released);

    // An Agent window's drag keeps its recovery.
    enter_at(&mut p, shown, inside, 90);
    p.send(down(0, from, 100));
    let press = p.title(title_frame(from));
    p.send(drag(0, from, (50., 0.), 110));
    assert_eq!(p.set_geometry(Some(gone), USERS), None);
    let at = p.target().unwrap();
    assert!(matches!(p.send(up(0, at, 120)), DeliverThenExit { .. }));
    assert!(press.released(&p) && !p.is_active());

    // Shown again before the release, the visit goes on.
    enter_at(&mut p, shown, inside, 130);
    p.send(down(0, from, 140));
    p.set_geometry(Some(gone), USERS);
    p.set_geometry(Some(shown), USERS);
    assert_eq!(p.send(up(0, from, 150)), route(from, inside, false));
}

#[test]
fn viewer_agent_coordinate_round_trip_stays_strictly_inside_bounds() {
    let project = |at| viewer_to_agent(at, PICTURE, AGENT_BOUNDS);
    for (at, expected) in [
        ((100., 100.), (1280., -800.)),
        (CENTER, AGENT_BOUNDS.mid()),
        ((739.99, 499.99), (2559., -1.)),
        ((739.9, 499.9), (2559., -1.)),
        ((740., 500.), (2559., -1.)),
        ((50., 50.), (1280., -800.)),
        ((790., 550.), (2559., -1.)),
    ] {
        assert_eq!(project(at), expected, "at {at:?}");
    }
    let at = (260., 300.);
    let agent = project(at);
    assert_close(agent, (1600., -400.), 1e-9);
    assert_close(agent_to_viewer(agent, AGENT_BOUNDS, PICTURE), at, 1e-9);
    let tiny = Rect::new(500., 600., 1., 1.);
    let only = viewer_to_agent(CENTER, PICTURE, tiny);
    assert_eq!(only, (500., 600.));
    assert_eq!(agent_to_viewer(only, tiny, PICTURE), (100., 100.));
}

#[test]
fn entry_requires_an_unobstructed_picture_and_no_prior_button() {
    let mut p = ViewerPortal::new();
    let g = geom();
    let at = (400., 300.);
    for blocked in [
        None,
        Some(PortalGeometry {
            eligible: false,
            ..g
        }),
    ] {
        p.set_geometry(blocked, USERS);
        assert_eq!(p.send(mv(at, STILL, 1)), PassThrough);
    }
    p.set_geometry(Some(g), USERS);
    for point in [(400., 105.), (99., 300.), (740., 300.), (400., 500.)] {
        assert_eq!(p.send(mv(point, STILL, 3)), PassThrough, "{point:?}");
    }
    for mut sample in [
        mv(at, (2., 0.), 4),
        ev(Scroll, at, STILL, 5),
        down(1, CENTER, 5),
    ] {
        sample.any_button_down = true;
        assert_eq!(p.send(sample), PassThrough, "{sample:?}");
    }
    assert_eq!(p.send(drag(0, at, (2., 0.), 6)), PassThrough);
    assert_eq!(p.send(up(0, at, 7)), PassThrough);
    assert_eq!(p.send(down(0, at, 8)), ProbeEntry { geometry: g, at });
    let cover = vec![Rect::new(350., 250., 100., 100.)];
    assert_eq!(p.activate(g, Down(0), at, t(8), USERS, cover), None);
    let stale = PortalGeometry { window: 99, ..g };
    assert_eq!(p.activate(stale, Move, at, t(8), USERS, vec![]), None);
    assert!(!p.is_active());
}

#[test]
fn relative_motion_has_no_dead_zone_at_the_four_display_edges() {
    let raw = (1280., -800.);
    for (start, delta, to) in [
        ((105., 300.), (-11., 0.), (95., 300.)),
        ((735., 300.), (9., 0.), (745., 300.)),
        ((400., 115.), (-1., -6.), (400., 109.)),
        ((400., 495.), (-1., 10.), (400., 505.)),
    ] {
        let (mut p, from) = visit(geom(), start, 10);
        let step = p.send(mv(raw, (1., 0.), 15));
        assert_eq!(p.motion_mode(), Some(MotionMode::Relative));
        assert_eq!(
            step,
            route((from.0 + 2., from.1), (start.0 + 1., start.1), false)
        );
        assert_eq!(p.send(mv(raw, delta, 20)), Exit { to, rewrite: true });
        assert!(!p.is_active());
    }
}

#[test]
fn first_move_distinguishes_entry_warps_tablets_and_relative_motion() {
    use MotionMode::{Absolute, Relative};
    let post = tablet_raw((422., 301.));
    let delta = ((post.0 - 1920.).round(), (post.1 + 400.).round());
    let cases = [
        (
            (110., 300.),
            (1302., -401.),
            (1192., -701.),
            18,
            Relative,
            (112., 299.),
            0.01,
        ),
        (
            (563.492_187_5, 398.492_187_5),
            (1_844.492_187_5, -356.113_281_25),
            (1280., -754.),
            15,
            Absolute,
            (564.492_187_5, 399.498_046_875),
            0.01,
        ),
        (CENTER, post, delta, 12, Absolute, (422., 301.), 1e-6),
        (
            CENTER,
            tablet_raw((430., 305.)),
            STILL,
            12,
            Absolute,
            (430., 305.),
            1e-6,
        ),
        (
            CENTER,
            (1923., -402.),
            (3., -2.),
            12,
            Relative,
            (423., 298.),
            0.,
        ),
    ];
    for (start, raw, d, ms, mode, expected, tolerance) in cases {
        let (mut p, _) = visit(geom(), start, 10);
        let (target, at) = routed(p.send(mv(raw, d, ms)));
        assert_eq!(p.motion_mode(), Some(mode), "{raw:?}");
        assert_close(at, expected, tolerance);
        assert_close(
            target,
            (1280. + 2. * (at.0 - 100.), -800. + 2. * (at.1 - 100.)),
            1e-9,
        );
    }
    let adjacent = Rect::new(1280., 0., 1280., 720.);
    let g = PortalGeometry::new(7, 42, Rect::new(640., 100., 640., 400.), adjacent, 0., true);
    let (mut p, _) = visit(g, (1279., 300.), 10);
    p.send(mv((1281., 300.), (2., 0.), 15));
    assert_eq!(p.motion_mode(), Some(Relative));
}

#[test]
fn absolute_device_projects_onto_left_user_display() {
    let users = &[Rect::new(-1600., 100., 1600., 900.), USER_SCREEN];
    let g = PortalGeometry::new(
        8,
        43,
        Rect::new(-1200., 200., 800., 500.),
        AGENT_BOUNDS,
        0.,
        true,
    );
    let mut p = ViewerPortal::new();
    p.set_geometry(Some(g), users);
    p.activate(g, Move, (-805., 548.), t(10), users, vec![])
        .unwrap();
    let (_, at) = routed(p.send_in(mv(AGENT_BOUNDS.mid(), (2725., -948.), 15), users));
    assert_eq!(p.motion_mode(), Some(MotionMode::Absolute));
    assert_close(at, (-800., 550.), 1e-6);
}

#[test]
fn queued_move_and_immediate_arrival_both_exclude_the_entry_warp() {
    let mut p = drag::mirrored_laptop(340.);
    let mut immediate = p.clone();
    let (_, at) = routed(immediate.send_in(mv((1730., -370.), (1394., -1081.), 8), drag::LAPTOP));
    assert_close(at, (340., 712.), 1.);
    for (raw, delta, ms, x) in [
        ((344., 712.), (4., 0.), 8, 344.),
        ((1734., -370.), (1394., -1081.), 16, 348.),
        ((1739., -370.), (5., 0.), 24, 353.),
    ] {
        let (_, at) = routed(p.send_in(mv(raw, delta, ms), drag::LAPTOP));
        assert_close(at, (x, 712.), 1.);
    }
    assert_eq!(p.motion_mode(), Some(MotionMode::Relative));
}

#[test]
fn reentry_ignores_the_last_click_on_the_previous_display() {
    let mut p = drag::enter_laptop(
        Rect::new(338.1, 268., 1052.8, 658.),
        Rect::new(1728., -800., 1280., 800.),
        (718.25, 496.125),
    );
    for (raw, d, want) in [
        ((2166., -534.), (413., 207.), (694.25, 484.125)),
        ((2142., -546.), (-23., -11.), (670.25, 472.125)),
    ] {
        assert_eq!(routed(p.send_in(mv(raw, d, 130), drag::LAPTOP)).1, want);
    }
}

#[test]
fn relative_drag_across_a_shared_edge_keeps_its_release() {
    let g = PortalGeometry::new(7, 42, PICTURE, Rect::new(1280., 0., 1280., 800.), 24., true);
    let (mut p, target) = visit(g, (105., 300.), 10);
    p.send(mv(target, (-1., 0.), 20));
    p.send(down(0, target, 30));
    for (x, dx, ms, want) in [(1272., -16., 50, 100.), (1285., 5., 60, 105.)] {
        let moved = p.send(drag(0, (x, 400.), (dx, 0.), ms));
        assert_eq!(
            moved,
            route((1280. + 2. * (want - 100.), 400.), (want, 300.), true)
        );
    }
    assert!(matches!(
        p.send(up(0, target, 70)),
        Route { held: false, .. }
    ));
}

#[test]
fn entry_grace_ends_on_expiry_outside_the_picture_or_after_arrival() {
    let start = (400., 300.);
    let (mut p, _) = visit(geom(), start, 100);
    assert_eq!(
        p.send(mv((405., 302.), (5., 2.), 130)),
        route((1890., -396.), (405., 302.), false)
    );
    assert_eq!(p.motion_mode(), Some(MotionMode::Unknown));
    let expired = (406., 302.);
    assert_eq!(p.send(mv(expired, (1., 0.), 141)), exit(expired, false));
    assert!(!p.is_active());
    enter_at(&mut p, geom(), start, 200);
    let outside = (50., 300.);
    assert_eq!(p.send(mv(outside, (-350., 0.), 210)), exit(outside, false));
    let target = enter_at(&mut p, geom(), start, 300);
    p.send(mv(target, (1., 0.), 305));
    assert_eq!(p.send(mv((30., 30.), STILL, 310)), exit((30., 30.), false));
}

#[test]
fn a_flush_picture_clips_motion_until_the_edge_is_covered() {
    let g = PortalGeometry::new(
        7,
        42,
        Rect::new(640., 100., 640., 400.),
        AGENT_BOUNDS,
        0.,
        true,
    );
    let (mut p, target) = visit(g, (1278., 300.), 10);
    let edge = (1279., 300.);
    assert_eq!(
        p.send(mv(target, (15., 0.), 15)),
        route((2558., -400.), edge, false)
    );
    assert!(p.is_active());
    assert_eq!(
        p.set_occluders(vec![Rect::new(1270., 200., 10., 200.)], USERS),
        Some(edge)
    );
    assert!(!p.is_active());
}

#[test]
fn tremor_keeps_both_cursors_at_the_click_until_three_points() {
    let start = (400., 300.);
    let g = geom();
    let (mut p, target) = visit(g, start, 10);
    assert_eq!(p.send(down(0, target, 15)), route(target, start, true));
    let mut held = mv(target, (0.25, 0.), 26);
    held.any_button_down = true;
    for event in [
        drag(0, target, (1., 1.), 20),
        drag(0, target, (1., 0.5), 25),
        held,
    ] {
        assert_eq!(p.send(event), Hold { target });
        assert_eq!((p.surrogate(), p.target()), (Some(start), Some(target)));
    }
    assert_eq!(p.set_geometry(Some(g), USERS), None);
    assert_eq!(p.target(), Some(target));
    assert_eq!(p.send(up(0, target, 30)), route(target, start, false));
    assert_eq!((p.surrogate(), p.target()), (Some(start), Some(target)));
    p.send(down(0, target, 40));
    for (dx, ms) in [(3., 45), (-3., 50)] {
        assert!(matches!(
            p.send(drag(0, target, (dx, 0.), ms)),
            Route { held: true, .. }
        ));
    }
}

#[test]
fn relative_drag_reverses_immediately_at_the_picture_edge() {
    let (mut p, target) = visit(geom(), (730., 300.), 10);
    p.send(down(0, target, 15));
    let edge = 740_f64.next_down();
    for (ms, dx, x, want) in [(20, 100., edge, 2559.), (25, -5., edge - 5., 2550.)] {
        let (to, at) = routed(p.send(drag(0, target, (dx, 0.), ms)));
        assert_close(to, (want, -400.), 1e-9);
        assert_eq!(at, (x, 300.));
        assert!(p.is_active() && p.has_buttons_held());
    }
    assert!(matches!(
        p.send(up(0, target, 30)),
        Route { held: false, .. }
    ));
    assert!(p.is_active());
}

#[test]
fn absolute_drag_delivers_the_clipped_target_then_exits_at_the_device() {
    let (mut p, _) = visit(geom(), CENTER, 10);
    let first = tablet_raw((421., 300.));
    p.send(mv(first, (first.0 - CENTER.0, first.1 - CENTER.1), 15));
    assert_eq!(p.motion_mode(), Some(MotionMode::Absolute));
    p.send(down(0, first, 20));
    let exit_to = (800., 300.);
    let raw = tablet_raw(exit_to);
    let target = (2559., -400.);
    assert_eq!(
        p.send(drag(0, raw, (379., 0.), 25)),
        route(target, (740_f64.next_down(), 300.), true)
    );
    assert_eq!(p.send(up(0, raw, 30)), DeliverThenExit { target, exit_to });
    assert!(!p.is_active());
}

#[test]
fn occlusion_returns_hover_now_and_drag_after_release() {
    let (mut p, target) = visit(geom(), (200., 300.), 10);
    let cover = |x| vec![Rect::new(x, 100., 400., 400.)];
    assert_eq!(p.set_occluders(cover(400.), USERS), None);
    assert_eq!(p.send(mv(target, (210., 0.), 15)), exit((410., 300.), true));
    assert!(!p.is_active());
    let target = enter_at(&mut p, geom(), (200., 300.), 20);
    p.send(down(0, target, 25));
    p.send(drag(0, target, (10., 0.), 30));
    assert_eq!(p.set_occluders(cover(150.), USERS), None);
    assert!(p.is_active());
    let release = DeliverThenExit {
        target: (1500., -400.),
        exit_to: (210., 300.),
    };
    assert_eq!(p.send(up(0, target, 35)), release);
    assert!(!p.is_active());
}

#[test]
fn geometry_changes_end_a_visit_only_when_the_target_is_no_longer_valid() {
    let g = geom();
    let start = (400., 300.);
    let moved =
        |x, bounds| PortalGeometry::new(7, 42, Rect::new(x, 100., 640., 400.), bounds, 24., true);
    let away = moved(500., AGENT_BOUNDS);
    for next in [
        None,
        Some(PortalGeometry {
            eligible: false,
            ..g
        }),
        Some(PortalGeometry { display: 99, ..g }),
        Some(PortalGeometry { window: 99, ..g }),
        Some(away),
    ] {
        let (mut p, _) = visit(g, start, 10);
        assert_eq!(p.set_geometry(next, USERS), Some(start), "{next:?}");
        assert!(!p.is_active());
    }
    let (mut p, _) = visit(g, start, 10);
    let near = moved(150., AGENT_BOUNDS.offset(100., 0.));
    assert_eq!(p.set_geometry(Some(near), USERS), None);
    assert!(p.is_active());

    let (mut held, target) = visit(g, start, 10);
    held.send(down(0, target, 15));
    assert_eq!(held.set_geometry(Some(away), USERS), None);
    assert!(held.is_active());
    assert_eq!(held.force_exit(USERS), Some((500., 300.)));
    assert_eq!(held.force_exit(USERS), None);
    assert!(!held.is_active());
}

#[test]
fn force_exit_falls_back_when_no_user_display_is_available() {
    let at = (500., 300.);
    let (mut p, _) = visit(geom(), at, 0);
    assert_eq!(p.force_exit(&[]), Some(at));
    assert!(!p.is_active());
    assert_eq!(p.force_exit(&[]), None);
}

#[test]
fn non_finite_inputs_never_poison_portal_state() {
    let mut p = ViewerPortal::new();
    p.set_geometry(Some(geom()), USERS);
    assert_eq!(p.send(mv((f64::NAN, 300.), STILL, 10)), PassThrough);
    let at = (400., 300.);
    let target = enter_at(&mut p, geom(), at, 20);
    let bad = mv(target, (f64::NAN, f64::INFINITY), 25);
    assert_eq!(p.send(bad), route(target, at, false));
    assert_eq!(p.send(mv((f64::NAN, 0.), STILL, 30)), exit(at, true));
    assert!(!p.is_active());
}
