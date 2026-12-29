use super::*;
use std::collections::VecDeque;

#[test]
fn every_drag_sample_matches_physical_travel_across_scale_latency_and_source_changes() {
    for scale in [0.8, 1., 1.125, 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3., 4.] {
        // Only a device's own deltas tell every place apart while corrections overlap.
        for (hid_every, lags) in [(0, 2), (1, 32), (2, 2), (3, 2), (4, 2), (6, 2)] {
            for lag in 0..=lags {
                for fraction in [1., 0.75] {
                    for includes_warp in [true, false] {
                        replay(scale, lag, hid_every, fraction, includes_warp);
                    }
                }
            }
        }
    }
}

fn replay(scale: f64, lag: u64, hid_every: usize, fraction: f64, includes_warp: bool) {
    let picture = Rect::new(
        0.,
        0.,
        AGENT_BOUNDS.width / scale,
        AGENT_BOUNDS.height / scale,
    );
    let geometry = PortalGeometry::new(7, 42, picture, AGENT_BOUNDS, 24., true);
    let start = picture.mid();
    let (mut portal, from) = visit(geometry, start, 0);
    portal.send(down(0, from, 10));
    portal.title(title_frame(from));
    let mut hardware = from;
    let mut pending = VecDeque::new();
    let mut expected = start;
    let mut ms = 20;
    let path = [
        (5., 3.),
        (6., -2.),
        (-2., 1.),
        (-4., -3.),
        (0., 0.),
        (-5., 1.),
    ];
    let intervals = [4, 5, 3, 2, 8, 10, 16];
    for (i, (dx, dy)) in path.into_iter().cycle().take(120).enumerate() {
        ms += intervals[i % intervals.len()];
        let previous = hardware;
        while let Some((_, at)) = pending.pop_front_if(|(when, _)| *when <= ms) {
            hardware = at;
        }
        let (dx, dy) = (dx * fraction, dy * fraction);
        hardware = (hardware.0 + dx, hardware.1 + dy);
        expected = (expected.0 + dx, expected.1 + dy);
        let delta = if includes_warp {
            (
                (hardware.0 - previous.0).round(),
                (hardware.1 - previous.1).round(),
            )
        } else {
            (dx.round(), dy.round())
        };
        let mut sample = drag(0, hardware, delta, ms);
        sample.motion = PortalMotion::quartz(delta, (dx, dy));
        let device = hid_every != 0 && i % hid_every == 0;
        if device {
            sample.motion = PortalMotion::Relative((dx, dy));
        }
        let Route {
            surrogate,
            target,
            held: true,
        } = portal.prepare(sample, USERS).deliver(
            || None,
            |at| {
                pending.push_back((ms + lag, at));
                Some(t(ms + lag))
            },
        )
        else {
            panic!("lost drag at sample {i}");
        };
        assert_close(surrogate, expected, 1e-6);
        assert_close(
            target,
            (
                from.0 + (expected.0 - start.0) * scale,
                from.1 + (expected.1 - start.1) * scale,
            ),
            1e-6,
        );
    }
    assert_close(portal.target().unwrap(), from, 1e-6);
}

#[test]
fn only_scroll_can_skip_a_correction_based_on_the_live_cursor() {
    let target = (1468., -536.);
    let raw = (1440., -550.);
    let (mut p, _) = visit(geom(), (194., 232.), 0);
    p.send(down(0, target, 1));
    for (kind, at, live, want) in [
        (Down(0), CENTER, None, Some(target)),
        (Scroll, raw, Some(raw), Some(target)),
        (Scroll, raw, Some(target), None),
        (Scroll, target, None, None),
        (Down(0), raw, Some(raw), Some(target)),
        (Down(0), raw, Some(target), Some(target)),
        (Down(0), target, None, None),
        (Up(0), raw, Some(raw), Some(target)),
        (Up(0), raw, Some(target), Some(target)),
        (Up(0), target, None, None),
    ] {
        let mut got = None;
        let mut trial = p.clone();
        let result = trial.prepare(ev(kind, at, STILL, 2), USERS).deliver(
            || {
                assert_eq!(kind, Scroll);
                Some(live.expect("unnecessary cursor query"))
            },
            |point| {
                got = Some(point);
                Some(t(2))
            },
        );
        assert!(matches!(result, Route { .. }), "{result:?}");
        assert_eq!(got, want, "{kind:?} {at:?} {live:?}");
    }
}

#[test]
fn move_and_drag_only_correct_a_quartz_crossing_without_a_window() {
    let target = (1468., -536.);
    let (mut p, _) = visit(geom(), (194., 232.), 0);
    p.prepare(mv(CENTER, (1., 2.), 1), USERS)
        .deliver(|| panic!(), |_| panic!("inside entry"));
    let (mut p, _) = visit(geom(), (194., 232.), 0);
    p.send(device(Move, target, STILL, 1));
    p.send(down(0, target, 2));
    for kind in [Move, Drag(0)] {
        for (x, want) in [(1440., None), (1279., Some((1476., -536.)))] {
            let input = PortalInput {
                any_button_down: true,
                ..ev(kind, (x, -550.), (4., 0.), 3)
            };
            let mut got = None;
            let step = p.clone().prepare(input, USERS).deliver(
                || panic!(),
                |at| {
                    got = Some(at);
                    Some(t(3))
                },
            );
            assert_eq!(step, route((1476., -536.), (198., 232.), true));
            assert_eq!(got, want, "{kind:?} at {x}");
        }
    }
}

#[test]
fn a_failed_correction_never_becomes_a_motion_origin() {
    let (mut p, from) = grabbed();
    let mut attempted = None;
    let first = drag(0, (from.0 + 6., from.1), (6., 0.), 20);
    p.prepare(first, USERS).deliver(
        || None,
        |at| {
            attempted = Some(at);
            None
        },
    );
    assert_eq!(attempted, Some((from.0 + 12., from.1)));
    p.send(drag(0, (from.0 + 15., from.1), (9., 0.), 30));
    assert_eq!(p.surrogate(), Some((435., 300.)));
}

#[test]
fn coalesced_drags_match_hover_at_each_scale_even_when_the_device_counts_change() {
    let path = [
        (5., 3.),
        (7., 0.),
        (0., 0.),
        (0., -4.),
        (-6., 2.),
        (-6., -1.),
    ];
    for scale in [0.8, 1., 1280. / 1052.8, 1.25, 2., 2.5, 4.] {
        let picture = Rect::new(
            0.,
            0.,
            AGENT_BOUNDS.width / scale,
            AGENT_BOUNDS.height / scale,
        );
        let g = PortalGeometry::new(7, 42, picture, AGENT_BOUNDS, 24., true);
        let mut hover = ViewerPortal::new();
        let from = enter_at(&mut hover, g, picture.mid(), 0);
        let mut pressed = hover.clone();
        pressed.send(down(0, from, 10));
        pressed.title(title_frame(from));
        let mut hardware = from;
        let mut previous = from;
        let mut ms = 20;
        for (dx, dy) in path.into_iter().cycle().take(60) {
            let raw = (hardware.0 + dx, hardware.1 + dy);
            let delta = ((raw.0 - previous.0).round(), (raw.1 - previous.1).round());
            previous = raw;
            let movement = device(Move, raw, (dx, dy), ms);
            hover
                .prepare(movement, USERS)
                .deliver(|| None, |_| panic!("hover warp"));
            let mut held = drag(0, raw, delta, ms);
            held.motion = PortalMotion::quartz(delta, (dx * 3., dy * 3.));
            hardware = raw;
            pressed.prepare(held, USERS).deliver(
                || None,
                |at| {
                    hardware = at;
                    Some(t(ms + 21))
                },
            );
            assert_close(
                pressed.surrogate().unwrap(),
                hover.surrogate().unwrap(),
                1e-6,
            );
            assert_close(pressed.target().unwrap(), hover.target().unwrap(), 1e-6);
            ms += 17;
        }
    }
}

pub(super) const LAPTOP: &[Rect] = &[Rect::new(0., 0., 1728., 1117.)];

pub(super) fn enter_laptop(picture: Rect, bounds: Rect, at: Point) -> ViewerPortal {
    let g = PortalGeometry::new(7, 42, picture, bounds, 24., true);
    let mut portal = ViewerPortal::new();
    portal.set_geometry(Some(g), LAPTOP);
    portal.activate(g, Move, at, t(0), LAPTOP, vec![]).unwrap();
    portal
}

#[test]
fn a_button_warp_must_not_become_the_first_drag_delta() {
    let picture = Rect::new(338.1, 268., 1052.8, 658.);
    let bounds = Rect::new(1728., -800., 1280., 800.);
    let global = |(x, y): Point| (bounds.x + x, bounds.y + y);
    for (last, raw, dragged, delta) in [
        (
            (628.994, 364.412),
            (642.383, 370.672),
            (628.422, 364.859),
            (-13., -6.),
        ),
        (
            (677.45, 281.929),
            (665.738, 296.195),
            (676.625, 282.125),
            (11., -14.),
        ),
        (
            (676.914, 298.434),
            (763.648, 270.59),
            (675.398, 299.301),
            (-88., 28.),
        ),
    ] {
        let at = agent_to_viewer(global(last), bounds, picture);
        let mut p = enter_laptop(picture, bounds, at);
        let raw = global(raw);
        let dragged = global(dragged);
        let mut approach = mv(raw, (0., 0.), 0);
        approach.motion = PortalMotion::Relative((0., 0.));
        approach.any_button_down = true;
        p.send_in(approach, LAPTOP);
        let start = p.target().unwrap();
        let mut corrected = None;
        p.prepare(down(0, raw, 0), LAPTOP).deliver(
            || None,
            |at| {
                corrected = Some(at);
                Some(t(0))
            },
        );
        assert_eq!(corrected, Some((start.0.round(), start.1.round())));
        assert_eq!(
            p.send_in(drag(0, dragged, delta, 0), LAPTOP),
            Hold { target: start }
        );
        assert!(matches!(
            p.send_in(up(0, dragged, 0), LAPTOP),
            Route { target, surrogate, .. } if target == start && surrogate == at
        ));
    }
}

pub(super) fn mirrored_laptop(x: f64) -> ViewerPortal {
    enter_laptop(
        Rect::new(338.52, 257., 1051.96, 680.),
        Rect::new(1728., -1117., 1728., 1117.),
        (x, 712.),
    )
}

#[test]
fn whole_point_quartz_motion_keeps_the_first_step_after_a_warp() {
    let mut p = mirrored_laptop(1388.);
    let (x, y) = p.target().unwrap();
    let (x, y) = (x.trunc(), y.trunc());
    for (travel, delta, expected) in [
        (-4., (x - 4. - 1388., y - 712.), 1384.),
        (-9., (-4., 0.), 1379.),
        (-14., (-5., 0.), 1374.),
    ] {
        let (_, surrogate) = routed(p.send_in(mv((x + travel, y), delta, 10), LAPTOP));
        assert_close(surrogate, (expected, 712.), 0.001);
    }
}

#[test]
fn a_stationary_repost_can_rebase_quartz_but_not_device_motion() {
    let mut portal = mirrored_laptop(677.);
    let step = |p: &mut ViewerPortal, raw, motion| {
        let input = PortalInput {
            motion,
            ..mv(raw, (0., 0.), 0)
        };
        let (_, at) = routed(p.send_in(input, LAPTOP));
        at.0
    };
    let quartz = |dx| PortalMotion::quartz((dx, 0.), STILL);
    let check_x = |actual: f64, expected: f64| {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    };
    check_x(step(&mut portal, (2090., -370.), quartz(18.)), 695.);
    let target = portal.target().unwrap();
    for (stale, delta, expected) in [(false, 2., 697.29), (true, -526., 681.)] {
        let mut queued = portal.clone();
        if stale {
            step(&mut queued, (2619., -370.), quartz(-7.));
        }
        step(&mut queued, (2099.29, -369.83), quartz(0.));
        check_x(
            step(&mut queued, (2092.29, -369.83), quartz(delta)),
            expected,
        );
    }
    step(&mut portal, target, quartz(0.));
    let raw = (target.0 + 18., target.1);
    let mut device = portal.clone();
    check_x(step(&mut portal, raw, quartz(243.)), 713.);
    check_x(
        step(&mut device, raw, PortalMotion::Relative((243., 0.))),
        938.,
    );
}

/// Posted events start at the location the last one was delivered at. They
/// carry no device counts, and Quartz rounds their deltas.
#[test]
fn a_posted_drag_keeps_its_travel_through_reversals() {
    let presses = [
        (false, [(1.625, 0.); 2]),
        (true, [(-4.125, 0.), (-4.25, 0.)]),
    ];
    for (scale, (corrected, first)) in [0.8, 1.2167, 2., 3.]
        .into_iter()
        .flat_map(|scale| presses.map(|press| (scale, press)))
    {
        let (width, height) = (AGENT_BOUNDS.width / scale, AGENT_BOUNDS.height / scale);
        let picture = Rect::new(0., 0., width, height);
        let geometry = PortalGeometry::new(7, 42, picture, AGENT_BOUNDS, 24., true);
        let start = picture.mid();
        let (mut portal, from) = visit(geometry, start, 0);
        portal.send(device(Move, (from.0 + 10., from.1), (10., 0.), 10));
        if corrected {
            portal.corrected(down(0, (from.0 + 10., from.1), 20), 21);
        } else {
            portal.send(down(0, portal.target().unwrap(), 20));
        }
        // A correction lands on a whole point, up to half a point from the target.
        let rounding = if corrected { 0.5 } else { 0.01 };
        let mut point = (start.0 + 10., start.1);
        let mut dragging = false;
        let eased = |(dx, dy): Point, count: u32| {
            let part = move |i: u32| {
                let t = f64::from(i) / f64::from(count);
                t * t * (3. - 2. * t)
            };
            (1..=count).map(move |i| {
                let part = part(i) - part(i - 1);
                (dx * part, dy * part)
            })
        };
        let steps = first
            .into_iter()
            .chain(eased((28., 6.), 6))
            .chain([(4., 0.), (-0.25, 0.)])
            .chain(eased((-44., -10.), 7));
        for (time, step) in (30..).step_by(16).zip(steps) {
            let at = portal.target().unwrap();
            let routed = portal.send(PortalInput {
                motion: PortalMotion::quartz((step.0.round(), step.1.round()), STILL),
                ..ev(Drag(0), (at.0 + step.0, at.1 + step.1), STILL, time)
            });
            point = (point.0 + step.0, point.1 + step.1);
            dragging |= (point.0 - start.0 - 10.).hypot(point.1 - start.1) >= 3.;
            assert_eq!(matches!(routed, Hold { .. }), !dragging);
            if !dragging {
                continue;
            }
            let got = portal.surrogate().unwrap();
            assert!(
                (got.0 - point.0).hypot(got.1 - point.1) < rounding,
                "scale {scale}, corrected {corrected}, {time} ms: {got:?} expected {point:?}"
            );
        }
    }
}
