use super::*;

#[test]
fn only_the_last_release_ends_a_multi_button_hold() {
    assert!(Scroll.takes_over() && Down(0).takes_over());
    assert!(!Up(0).takes_over() && !Move.takes_over());
    let (mut p, at) = visit(geom(), CENTER, 10);
    for (kind, held) in [
        (Scroll, false),
        (Down(0), true),
        (Down(1), true),
        (Up(0), true),
        (Up(1), false),
    ] {
        assert_eq!(
            p.send(ev(kind, at, STILL, 15)),
            route(at, CENTER, held),
            "{kind:?}"
        );
        assert_eq!(p.has_buttons_held(), held);
    }
}

#[test]
fn first_reversal_after_click_uses_the_actual_correction() {
    let raw = (1768., -733.);
    for (x, origin, travel) in [(336.125, 1752., 12.), (336.25, 1753., 11.)] {
        let at = (x, 129.25);
        let (mut p, target) = visit(geom(), at, 0);
        p.send(device(Move, raw, STILL, 10));
        let corrected = p.corrected(down(0, raw, 20), 25);
        assert_eq!(corrected, (origin, -742.));
        let mut queued = p.clone();
        assert_eq!(
            queued.send(drag(0, (1769., -733.), (1., 0.), 21)),
            Hold { target }
        );
        queued.send(drag(0, (1764., -742.), (-5., -9.), 30));
        assert_eq!(queued.surrogate(), Some((x + 1. + travel, at.1)));

        assert_eq!(p.send(up(0, corrected, 220)), route(target, at, false));
        for repost in [false, true] {
            let mut released = p.clone();
            if repost {
                assert_eq!(released.send(mv(raw, STILL, 226)), route(target, at, false));
            }
            released.send(mv((1764., -742.), (-4., -9.), 239));
            assert_eq!(released.surrogate(), Some((x + travel, at.1)));
        }
    }
}

#[test]
fn hardware_drag_keeps_queued_travel_and_consumes_each_correction_once() {
    let (mut p, from) = grabbed();
    let point = |x| (from.0 + x, from.1);
    let sample = |x, delta, counts, ms| PortalInput {
        motion: PortalMotion::quartz((delta, 0.), (counts, 0.)),
        ..drag(0, point(x), (delta, 0.), ms)
    };
    assert_eq!(p.corrected(sample(5., 5., 8., 20), 35), point(10.));
    let mut still = p.clone();
    still.send(sample(5.125, 0., 0., 40));
    assert_eq!(still.target(), Some(point(10.25)));
    assert_eq!(p.corrected(sample(7., 2., 5., 30), 45), point(14.));
    for (ms, x, dx, next, want) in [
        (40, 16., 6., 14.5, 26.),
        (0, 16., 6., 14.5, 26.),
        (47, 16., 6., 14.5, 26.),
        (40, 18., 11., 18.5, 22.),
    ] {
        let mut queued = p.clone();
        queued
            .prepare(sample(x, dx, 9., ms), USERS)
            .deliver(|| None, |_| None);
        assert_eq!(queued.target(), Some(point(want)), "stamp {ms}, x {x}");
        queued.send(sample(next, 1., 2., 50));
        assert_eq!(queued.target(), Some(point(want + 1.)), "stamp {ms}, x {x}");
    }
}

#[test]
fn queued_window_drag_keeps_a_constant_speed_across_pointer_corrections() {
    let (mut p, from) = grabbed();
    let (mut hardware, mut last, mut pending) = (from, from, None);
    let mut distance = 0.;
    let travel = [4.; 12].into_iter().chain([0., 0.]).chain([-4.; 12]);
    for (ms, dx) in (20..).step_by(8).zip(travel) {
        let raw = (hardware.0 + dx, hardware.1);
        let input = from_base(Drag(0), raw, last, (dx, 0.), ms);
        hardware = pending.take().unwrap_or(raw);
        let step = p.prepare(input, USERS).deliver(
            || None,
            |at| {
                pending = Some(at);
                Some(t(ms + 10))
            },
        );
        last = raw;
        distance += dx;
        let target = (from.0 + 2. * distance, from.1);
        assert_eq!(
            step,
            route(target, (CENTER.0 + distance, CENTER.1), true),
            "stamp {ms}"
        );
    }
    assert_eq!(p.send(up(0, from, 260)), route(from, CENTER, false));
}

#[test]
fn quarter_point_steps_cross_click_slop_after_three_points() {
    let (mut p, from) = grabbed();
    for i in 1_u32..=12 {
        let raw = (from.0 + f64::from(i) / 4., from.1);
        let step = p.send(drag(0, raw, STILL, 10 + u64::from(i)));
        if i < 12 {
            assert_eq!(step, Hold { target: from });
            assert_eq!(p.surrogate(), Some(CENTER));
        } else {
            assert_eq!(step, route((from.0 + 6., from.1), (423., 300.), true));
        }
    }
}

#[test]
fn queued_subpoint_motion_survives_quartz_rounding() {
    let (mut p, from) = grabbed();
    let point = |x| (from.0 + x, from.1);
    assert_eq!(
        p.corrected(drag(0, point(3.75), (4., 0.), 20), 30),
        point(8.)
    );
    assert_eq!(p.target(), Some(point(7.5)));
    p.corrected(drag(0, point(4.), STILL, 25), 40);
    assert_eq!(p.target(), Some(point(8.)));
    p.send(drag(0, point(4.), STILL, 35));
    assert_eq!(p.target(), Some(from));
}

#[test]
fn a_drag_uses_only_the_latest_correction_at_sample_time() {
    let (mut p, from) = grabbed();
    let point = |x| (from.0 + x, from.1);
    for (ms, x) in [(20, 4.), (22, 8.), (24, 12.)] {
        let input = device(Drag(0), point(x), (4., 0.), ms);
        assert_eq!(p.corrected(input, ms + 10), point(2. * x));
    }
    assert_eq!(
        p.corrected(
            from_base(Drag(0), point(13.), point(12.), (-3., 0.), 32),
            42
        ),
        point(18.)
    );
    p.send(from_base(Drag(0), point(22.), point(13.), (-2., 0.), 40));
    assert_eq!(p.target(), Some(point(14.)));
}

#[test]
fn tiny_drag_after_cursor_correction_keeps_its_direction() {
    let g = PortalGeometry::new(
        7,
        42,
        Rect::new(338.1, 268., 1052.8, 658.),
        Rect::new(1728., -800., 1280., 800.),
        30.,
        true,
    );
    let start = agent_to_viewer((2250.5, -450.5), g.display_bounds, g.picture);
    let (mut p, first) = visit(g, start, 0);
    p.send(device(Move, first, STILL, 5));
    p.send(down(0, first, 10));
    let input = device(Drag(0), (2255.5, -450.5), (5., 0.), 20);
    assert_eq!(p.corrected(input, 21), (2257., -451.));
    let (x, y) = p.target().unwrap();
    p.send(drag(0, (x + 0.25, y - 0.125), STILL, 42));
    assert_close(
        p.surrogate().unwrap(),
        (start.0 + 5.25, start.1 - 0.125),
        1e-6,
    );
}

#[test]
fn quartz_drag_keeps_fractional_motion_across_a_hold_and_a_warp() {
    let at = (418.25, 340.5);
    let (mut p, first) = visit(geom(), at, 0);
    p.send(device(Move, first, STILL, 10));
    p.send(down(0, first, 20));
    let small = (first.0 + 0.75, first.1 + 0.25);
    assert_eq!(p.send(drag(0, small, (1., 0.), 30)), Hold { target: first });
    let next = (first.0 + 2.315, first.1 + 0.426);
    p.corrected(device(Drag(0), next, (2.315, 0.426), 40), 41);
    assert_close(p.surrogate().unwrap(), (421.315, 341.176), 1e-6);
    let (x, y) = p.target().unwrap();
    p.send(drag(0, (x + 5.787, y + 1.065), (6., 1.), 50));
    assert_close(p.surrogate().unwrap(), (427.102, 342.241), 1e-6);
}

#[test]
fn moving_the_picture_preserves_the_press_and_remaps_the_next_input() {
    let at = (173., 141.);
    let (mut base, from) = visit(geom(), at, 0);
    let stale = (170., 136.);
    for input in [down(0, stale, 5), up(0, stale, 8)] {
        assert_eq!(routed(base.send(input)), (from, at));
    }
    let shifted = PortalGeometry::new(7, 42, PICTURE.offset(10., 0.), AGENT_BOUNDS, 24., true);
    for pressed in [false, true] {
        let mut p = base.clone();
        if pressed {
            p.send(down(0, from, 10));
        }
        assert_eq!(p.set_geometry(Some(shifted), USERS), None);
        assert_eq!(p.target(), Some(from));
        if pressed {
            assert_eq!(p.send(up(0, from, 15)), route(from, at, false));
        }
        let mut click = p.clone();
        for input in [down(0, from, 45), up(0, from, 60)] {
            assert_eq!(routed(click.send(input)), ((from.0 - 20., from.1), at));
        }
        assert_eq!(
            p.send(mv(from, (1., 0.), 30)),
            route((from.0 - 18., from.1), (174., 141.), false)
        );
    }
}

#[test]
fn late_control_detection_restores_clicks_and_unclipped_drags() {
    let at = (133., 127.);
    let (mut p, target) = visit(geom(), at, 0);
    p.send(device(Move, target, STILL, 10));
    let frame = Rect::new(target.0 - 16., target.1 - 14., 1100., 700.);
    for ms in (100..=500).step_by(100) {
        p.send(down(0, target, ms));
        let id = p.press_window(frame, WindowHit::Unclassified).unwrap();
        p.window_hit(id, WindowHit::Control);
        assert_eq!(p.send(drag(0, target, (0., -1.), ms + 10)), Hold { target });
        assert_eq!(
            p.send(up(0, (1278., 300.), ms + 80)),
            route(target, at, false)
        );
        assert_eq!(p.window_press(), None);
    }
    let (mut p, from) = visit(geom(), CENTER, 0);
    p.send(down(0, from, 1));
    let id = p
        .press_window(AGENT_BOUNDS, WindowHit::Unclassified)
        .unwrap();
    for (ms, dx) in (8..).zip([2., 10., 0.25, -4.]) {
        p.send(device(Drag(0), from, (dx, 0.), ms));
        assert_eq!(p.target(), Some(from));
    }
    p.window_hit(id, WindowHit::Control);
    assert_eq!(
        p.send(up(0, from, 45)),
        route((from.0 + 16.5, from.1), (428.25, 300.), false)
    );
}

#[test]
fn a_native_window_can_shift_its_grab_point_when_leaving_a_screen_edge() {
    let (mut p, from) = visit(geom(), CENTER, 0);
    p.send(down(0, from, 5));
    let id = p.title(Rect::new(from.0 - 295., from.1 - 190., 640., 488.));
    let (at, _) = routed(p.send(device(Drag(0), from, (10., 0.), 60)));
    p.window_frame(
        id,
        Some(Rect::new(at.0 - 124., at.1 - 190., 640., 488.)),
        true,
    );
    let (target, _) = routed(p.send(device(Drag(0), at, (500., 0.), 80)));
    assert_eq!(target, (2044., from.1));
}

#[test]
fn seam_crossings_keep_the_relative_window_target_through_release() {
    let (mut p, from) = grabbed();
    p.send(device(Drag(0), from, (-12., 0.), 20));
    let seam = (1278., 300.);
    let target = (from.0 - 32., from.1);
    let at = (404., 300.);
    assert_eq!(
        p.send(drag(0, seam, (-4., 0.), 55)),
        route(target, at, true)
    );
    for kind in [Scroll, Down(1), Up(1), Move] {
        let input = PortalInput {
            any_button_down: true,
            ..ev(kind, seam, STILL, 56)
        };
        assert_eq!(p.send(input), route(target, at, true), "{kind:?}");
    }
    assert_eq!(p.send(up(0, seam, 60)), route(target, at, false));
    let (mut p, from) = click_entry(CENTER, 0);
    p.title(title_frame(from));
    assert_eq!(
        p.send(drag(0, seam, (-5., 0.), 55)),
        route((from.0 - 10., from.1), (415., 300.), true)
    );
}

#[test]
fn absolute_window_drag_keeps_the_window_inside_and_exits_at_the_device() {
    for delayed in [false, true] {
        let (mut p, _) = visit(geom(), CENTER, 0);
        let raw = tablet_raw((421., 300.));
        p.send(mv(raw, (raw.0 - CENTER.0, raw.1 - CENTER.1), 5));
        assert_eq!(p.motion_mode(), Some(MotionMode::Absolute));
        let (from, _) = routed(p.send(down(0, raw, 10)));
        let frame = title_frame(from);
        let hit = if delayed {
            WindowHit::Unclassified
        } else {
            WindowHit::Title
        };
        let id = p.press_window(frame, hit).unwrap();
        if delayed {
            p.send(drag(0, tablet_raw((425., 300.)), (4., 0.), 20));
            p.window_frame(id, Some(frame), false);
        }
        let outside = (800., 300.);
        let raw = tablet_raw(outside);
        let input = drag(0, raw, (379., 0.), 60);
        let step = p
            .prepare(input, USERS)
            .deliver(|| None, |_| panic!("tablet correction"));
        let target = (2180., from.1);
        if delayed {
            p.window_hit(id, WindowHit::Title);
        } else {
            assert_eq!(routed(step).0, target);
        }
        assert_eq!(
            p.send(up(0, raw, 70)),
            DeliverThenExit {
                target,
                exit_to: outside
            }
        );
        assert!(!p.is_active());
    }
}

#[test]
fn subpoint_motion_inside_the_last_viewer_point_is_not_truncated() {
    let start = (739.75, 499.75);
    let (mut p, first) = visit(geom(), start, 0);
    assert_eq!(p.surrogate(), Some(start));
    assert_eq!(p.send(down(0, first, 5)), route(first, start, true));
    assert_eq!(
        p.send(device(Drag(0), first, (0., -4.), 20)),
        route((first.0, first.1 - 7.5), (739.75, 495.75), true)
    );
    p.send(device(Drag(0), first, (0.5, 0.), 21));
    assert_eq!(p.surrogate(), Some((740_f64.next_down(), 495.75)));
}

#[test]
fn drag_threshold_counts_motion_beyond_the_clamped_edge() {
    let (mut p, target) = visit(geom(), (738., 300.), 0);
    p.send(down(0, target, 1));
    let sample = |dx, ms| device(Drag(0), target, (dx, 0.), ms);
    assert_eq!(p.send(sample(2., 2)), Hold { target });
    assert!(matches!(p.send(sample(2., 3)), Route { held: true, .. }));
    let edge = PICTURE.max_x().next_down();
    assert_eq!(p.surrogate(), Some((edge, 300.)));
    p.send(sample(-1., 4));
    assert_eq!(p.surrogate(), Some((edge - 1., 300.)));
}

#[test]
fn rejected_wallpaper_motion_keeps_the_previous_delivery() {
    let (mut p, first) = visit(geom(), CENTER, 0);
    p.send(down(0, first, 1));
    p.step_discarded(drag(0, first, (12., 0.), 2), USERS);
    p.step_discarded(up(0, first, 3), USERS);
    assert_eq!(p.target(), Some(first));
    assert!(!p.has_buttons_held());
    assert_eq!(p.surrogate(), Some((432., 300.)));
    assert_eq!(
        p.send(down(0, first, 5)),
        route((first.0 + 24., first.1), (432., 300.), true)
    );
}

fn click_entry(at: Point, ms: u64) -> (ViewerPortal, Point) {
    let mut p = ViewerPortal::new();
    p.set_geometry(Some(geom()), USERS);
    let target = p
        .activate(geom(), Down(0), at, t(ms), USERS, vec![])
        .unwrap();
    (p, target)
}

#[test]
fn a_queued_release_alone_never_turns_a_click_into_a_drag() {
    let at = (133., 127.);
    let (mut p, target) = click_entry(at, 1);
    assert_eq!(p.send(up(0, (133., 119.), 20)), route(target, at, false));

    let at = (574.5, 318.5);
    let (mut p, target) = click_entry(at, 100);
    p.note_entry_warp(t(280), PortalMotion::STILL);
    assert_eq!(p.send(up(0, at, 180)), route(target, at, false));
    assert!(p.is_active());
    assert_eq!(p.send(mv(at, STILL, 321)), exit(at, false));
}

#[test]
fn queued_drag_retains_its_original_delta_and_expires_after_the_warp() {
    let start = (400., 300.);
    let (mut p, from) = visit(geom(), start, 10);
    p.note_entry_warp(t(200), PortalMotion::STILL);
    assert_eq!(p.send(down(0, start, 80)), route(from, start, true));
    let end = (410., 300.);
    let target = (1900., -400.);
    assert_eq!(
        p.send(drag(0, end, (10., 0.), 120)),
        route(target, end, true)
    );
    assert_eq!(p.send(up(0, end, 160)), route(target, end, false));
    assert_eq!(p.send(mv(end, STILL, 240)), route(target, end, false));
    assert_eq!(p.send(mv(end, STILL, 241)), exit(end, false));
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
    let (mut p, _) = visit(g, start, 0);
    p.send(down(0, from, 1));
    p.title(frame);
    for distance in [-1600., 1600.] {
        let ((x, y), _) = routed(p.send(device(Drag(0), from, (distance, distance), 60)));
        let left = x.round() - (from.0 - frame.x);
        let top = y.round() - (from.1 - frame.y);
        assert!(left >= 1728. && left + frame.width <= 2628., "left {left}");
        assert!(top >= -1687. && top + frame.height <= -1117., "top {top}");
    }
}

#[test]
fn window_edges_hold_through_reversal_and_up_without_limiting_the_next_drag() {
    for hardware in [true, false] {
        let (mut p, mut last) = grabbed();
        let id = p.window_press().unwrap();
        let path = [
            ((1000., 1000.), (2180., -264.), (550., 368.)),
            ((-1., 0.), (2178., -264.), (549., 368.)),
            ((-1000., 1000.), (1380., -264.), (150., 368.)),
            ((-1000., -1000.), (1380., -760.), (150., 120.)),
            ((1000., -1000.), (2180., -760.), (550., 120.)),
            ((0., 1000.), (2180., -264.), (550., 368.)),
        ];
        for (ms, (delta, target, at)) in (60..).zip(path) {
            let input = if hardware {
                device(Drag(0), last, delta, ms)
            } else {
                drag(0, last, delta, ms)
            };
            assert_eq!(
                p.send(input),
                route(target, at, true),
                "stamp {ms}, hardware {hardware}"
            );
            last = target;
        }
        assert_eq!(p.send(up(0, last, 120)), route(last, (550., 368.), false));
        assert!(id.released(&p));
        p.send(down(0, last, 125));
        assert_eq!(p.window_press(), None);
        assert_eq!(
            p.send(device(Drag(0), last, (8., 0.), 140)),
            route((2196., -264.), (558., 368.), true)
        );
    }
}

/// Click after a long sweep, with the hardware `lag` points behind the target.
fn click_after_sweep() -> (ViewerPortal, Point, Point, Point) {
    let mut p = drag::enter_laptop(
        Rect::new(338.1, 268., 1052.8, 658.),
        Rect::new(1728., -800., 1280., 800.),
        (1097.1, 457.),
    );
    let entry = p.target().unwrap();
    let old = (entry.0.round() - 365., entry.1.round() + 187.);
    p.send_in(device(Move, old, (-365., 187.), 10), drag::LAPTOP);
    let rest = p.surrogate().unwrap();
    let mut corrected = None;
    p.prepare(down(0, old, 20), drag::LAPTOP).deliver(
        || None,
        |at| {
            corrected = Some(at);
            Some(t(25))
        },
    );
    let at = corrected.unwrap();
    assert_eq!((at.0 - old.0, at.1 - old.1), (-79., 40.));
    (p, rest, old, at)
}

fn from_base(
    kind: PortalEventKind,
    raw: Point,
    base: Point,
    counts: Point,
    ms: u64,
) -> PortalInput {
    let delta = (raw.0 - base.0, raw.1 - base.1);
    PortalInput {
        motion: PortalMotion::quartz(delta, counts),
        ..ev(kind, raw, delta, ms)
    }
}

#[test]
fn motion_stamped_before_a_click_correction_excludes_it() {
    for counts in [STILL, (3., 1.)] {
        for kind in [Move, Drag(0)] {
            let (mut p, rest, old, at) = click_after_sweep();
            if kind == Move {
                p.send_in(up(0, at, 21), drag::LAPTOP);
            }
            let raw = (at.0 + 4., at.1 + 1.);
            p.send_in(from_base(kind, raw, old, counts, 22), drag::LAPTOP);
            assert_close(p.surrogate().unwrap(), (rest.0 + 4., rest.1 + 1.), 1e-6);
            let next = (raw.0 + 5., raw.1);
            p.send_in(from_base(kind, next, raw, counts, 30), drag::LAPTOP);
            assert_close(p.surrogate().unwrap(), (rest.0 + 9., rest.1 + 1.), 1e-6);
        }
    }
}

#[test]
fn a_shaky_click_keeps_its_correction_out_of_the_first_move() {
    for shake in [STILL, (1., 0.)] {
        let (mut p, rest, old, at) = click_after_sweep();
        let shaken = (at.0 + shake.0, at.1 + shake.1);
        p.send_in(from_base(Drag(0), shaken, old, shake, 30), drag::LAPTOP);
        p.send_in(up(0, shaken, 40), drag::LAPTOP);
        let before = p.surrogate().unwrap();
        assert_close(before, rest, 1e-6);
        let raw = (shaken.0 + 3., shaken.1 + 1.);
        p.send_in(from_base(Move, raw, old, (3., 1.), 60), drag::LAPTOP);
        assert_close(p.surrogate().unwrap(), (rest.0 + 3., rest.1 + 1.), 1e-6);
    }
}

#[test]
fn motion_queued_before_a_click_correction_keeps_its_travel() {
    // 50 of the 79 points towards the correction, so only the direction tells them apart.
    for (travel, counts) in [((-10., 5.), STILL), ((-50., 25.), (-9., 4.))] {
        let (mut p, rest, old, at) = click_after_sweep();
        p.send_in(up(0, at, 21), drag::LAPTOP);
        let raw = (old.0 + travel.0, old.1 + travel.1);
        p.send_in(from_base(Move, raw, old, counts, 22), drag::LAPTOP);
        let queued = (rest.0 + travel.0, rest.1 + travel.1);
        assert_close(p.surrogate().unwrap(), queued, 1e-6);
        let landed = (at.0 + 2., at.1);
        p.send_in(from_base(Move, landed, raw, (2., 0.), 30), drag::LAPTOP);
        assert_close(p.surrogate().unwrap(), (queued.0 + 2., queued.1), 1e-6);
    }
}

#[test]
fn queued_device_motion_leaves_the_correction_for_quartz() {
    let (mut p, rest, old, at) = click_after_sweep();
    p.send_in(up(0, at, 21), drag::LAPTOP);
    let raw = (old.0 - 50., old.1 + 25.);
    p.send_in(device(Move, raw, (-50., 25.), 22), drag::LAPTOP);
    let landed = (at.0 + 2., at.1);
    p.send_in(from_base(Move, landed, raw, (2., 0.), 30), drag::LAPTOP);
    let want = (rest.0 - 48., rest.1 + 25.);
    assert_close(p.surrogate().unwrap(), want, 1e-6);
}

#[test]
fn a_stationary_repost_after_a_shaky_click_keeps_the_correction_out() {
    let (mut p, rest, old, at) = click_after_sweep();
    p.send_in(from_base(Drag(0), at, old, STILL, 30), drag::LAPTOP);
    p.send_in(up(0, at, 40), drag::LAPTOP);
    p.send_in(from_base(Move, at, at, STILL, 50), drag::LAPTOP);
    let raw = (at.0 + 3., at.1 + 1.);
    p.send_in(from_base(Move, raw, old, (3., 1.), 60), drag::LAPTOP);
    assert_close(p.surrogate().unwrap(), (rest.0 + 3., rest.1 + 1.), 1e-6);
}

#[test]
fn a_packet_two_places_explain_equally_moves_the_pointer_the_shorter_way() {
    // 90 points along the same line pass the 79-point correction.
    let (mut p, rest, old, at) = click_after_sweep();
    p.send_in(up(0, at, 21), drag::LAPTOP);
    let raw = (old.0 - 90., old.1 + 46.);
    p.send_in(from_base(Move, raw, old, (-9., 4.), 22), drag::LAPTOP);
    assert_close(p.surrogate().unwrap(), (rest.0 - 11., rest.1 + 6.), 1e-6);
}

#[test]
fn a_later_correction_is_weighed_against_the_one_already_landed() {
    let (mut p, from) = visit(geom(), CENTER, 0);
    let point = |x| (from.0 + x, from.1);
    p.send(device(Move, point(50.), (50., 0.), 10));
    p.send(down(1, point(100.), 12));
    let hardware = |x| point(100. + x);
    assert_eq!(
        p.corrected(device(Drag(1), hardware(0.), (50., 0.), 20), 25),
        hardware(100.)
    );
    p.send(from_base(
        Drag(1),
        hardware(-8.),
        hardware(0.),
        (-8., 0.),
        22,
    ));
    assert_eq!(p.corrected(up(1, hardware(-8.), 24), 30), hardware(84.));
    let before = p.surrogate().unwrap();
    p.send(from_base(Move, hardware(95.), hardware(-8.), (-5., 0.), 27));
    assert_eq!(p.surrogate(), Some((before.0 - 5., before.1)));
}

#[test]
fn a_move_measured_from_the_release_correction_keeps_its_direction() {
    for counts in [(4., 0.), STILL] {
        let (mut p, from) = visit(geom(), CENTER, 0);
        let point = |x| (from.0 + x, from.1);
        p.send(device(Move, point(12.), (12., 0.), 10));
        assert_eq!(p.corrected(down(1, point(12.), 12), 15), point(24.));
        p.send(from_base(Drag(1), point(18.), point(24.), (-6., 0.), 20));
        assert_eq!(p.corrected(up(1, point(18.), 25), 30), point(12.));
        let before = p.surrogate().unwrap();
        p.send(from_base(Move, point(16.), point(12.), counts, 28));
        assert_eq!(p.surrogate(), Some((before.0 + 4., before.1)));
        p.send(from_base(Move, point(17.), point(16.), counts, 40));
        assert_eq!(p.surrogate(), Some((before.0 + 5., before.1)));
    }
}
