//! A minimal Quartz v2 mouse packet containing an IOHID pointer and its
//! accelerated child. No device identifiers, timestamps or global event posts.
use super::*;
use agent_screen_model::{model::Rect, viewer_portal::ViewerPortal};
use objc2_core_foundation::{CFData, CFRetained};

const USERS: &[Rect] = &[Rect::new(0., 0., 1440., 900.)];
const IMAGE: Rect = Rect::new(200., 200., 640., 400.);
const DISPLAY: Rect = Rect::new(1440., 0., 1280., 800.);

fn packet(kind: CGEventType, delta: (i32, i32), absolute: bool) -> CFRetained<CGEvent> {
    // Quartz field 0x6d contains a 28-byte header and two 32-byte IOHID events.
    let mut data = vec![0, 0, 0, 2, 0, 1, 0x40, 0x37];
    data.extend(kind.0.to_be_bytes());
    data.extend([0, 92, 0x10, 0x6d]);
    data.extend([0; 24]);
    data.extend(2_i32.to_le_bytes());
    let flags = 16 | i32::from(absolute);
    for word in [
        32,
        17,
        flags,
        0,
        -23 << 16,
        0,
        0,
        0,
        32,
        17,
        flags | (1 << 16),
        1,
        delta.0,
        delta.1,
        0,
        0,
    ] {
        data.extend(word.to_le_bytes());
    }
    CGEvent::from_data(None, Some(&CFData::from_bytes(&data))).expect("decode Quartz event")
}

fn check(at: Point, want: Point) {
    assert!(
        (at.0 - want.0).hypot(at.1 - want.1) < 0.25,
        "{at:?} expected {want:?}"
    );
}

#[test]
fn button_entry_keeps_its_native_press_and_click_slop() {
    let mut portal = ViewerPortal::new();
    let g = PortalGeometry::new(7, 42, IMAGE, DISPLAY, 24., true);
    portal.set_geometry(Some(g), USERS);
    let time = Stamp(Duration::ZERO);
    let down = PortalEventKind::Down(0);
    let target = portal
        .activate(g, down, IMAGE.mid(), time, USERS, vec![])
        .unwrap();
    assert!(portal.has_buttons_held());
    let mut sample = PortalInput {
        kind: PortalEventKind::Drag(0),
        raw: target,
        motion: PortalMotion::Relative((1., 1.)),
        timestamp: time,
        any_button_down: true,
    };
    assert!(matches!(
        portal.step(sample, USERS),
        PortalStep::Hold { .. }
    ));
    sample.kind = PortalEventKind::Up(0);
    sample.motion = PortalMotion::Quartz((0., 0.));
    sample.any_button_down = false;
    assert!(
        matches!(portal.step(sample, USERS), PortalStep::Route { target: up, held: false, .. } if up == target)
    );
}

fn pressed_at(target: Point) -> ViewerPortal {
    let mut portal = ViewerPortal::new();
    let g = PortalGeometry::new(7, 42, IMAGE, DISPLAY, 24., true);
    portal.set_geometry(Some(g), USERS);
    let at = agent_screen_model::viewer_portal::agent_to_viewer(target, DISPLAY, IMAGE);
    portal
        .activate(
            g,
            PortalEventKind::Down(0),
            at,
            Stamp(Duration::ZERO),
            USERS,
            vec![],
        )
        .unwrap();
    portal
}

#[test]
fn relative_drag_keeps_hardware_and_event_aligned_after_a_reversal() {
    let mut hardware = (1800., 250.);
    let mut portal = pressed_at(hardware);
    let mut target = hardware;
    for delta in [(12., 15.), (0., 0.), (-12., -15.), (0., 0.)] {
        hardware = (hardware.0 + delta.0, hardware.1 + delta.1);
        target = (target.0 + delta.0 * 2., target.1 + delta.1 * 2.);
        let input = PortalInput {
            kind: PortalEventKind::Drag(0),
            motion: PortalMotion::Relative(delta),
            raw: hardware,
            timestamp: Stamp(Duration::ZERO),
            any_button_down: true,
        };
        portal.step(input, USERS);
        if let Some(at) =
            portal.pointer_correction(input.kind, input.motion, hardware, || Some(target))
        {
            portal.note_pointer_warp(hardware, at, input.timestamp);
            hardware = at;
        }
        check(hardware, target);
    }
}

#[test]
fn quartz_motion_keeps_its_origin_until_a_seam_or_button_transition() {
    let motion = PortalMotion::Quartz((1., 2.));
    let raw = (1600., 250.);
    let no_sample = || panic!("unnecessary cursor query");
    let target = (1628., 264.);
    let portal = pressed_at(target);
    assert_eq!(
        portal.pointer_correction(PortalEventKind::Move, motion, IMAGE.mid(), no_sample),
        None
    );
    assert_eq!(
        portal.pointer_correction(PortalEventKind::Down(0), motion, IMAGE.mid(), no_sample),
        Some(target)
    );
    for kind in [PortalEventKind::Move, PortalEventKind::Drag(0)] {
        assert_eq!(
            portal.pointer_correction(kind, motion, raw, no_sample),
            None
        );
        assert_eq!(
            portal.pointer_correction(kind, motion, (1439., 250.), no_sample),
            Some(target)
        );
    }
    for kind in [PortalEventKind::Down(0), PortalEventKind::Up(0)] {
        assert_eq!(
            portal.pointer_correction(kind, motion, raw, || Some(raw)),
            Some(target)
        );
        assert_eq!(
            portal.pointer_correction(kind, motion, raw, || Some(target)),
            Some(target)
        );
        assert_eq!(
            portal.pointer_correction(kind, motion, target, no_sample),
            None
        );
    }
    let scroll = PortalEventKind::Scroll;
    assert_eq!(
        portal.pointer_correction(scroll, motion, raw, || Some(raw)),
        Some(target)
    );
    assert_eq!(
        portal.pointer_correction(scroll, motion, raw, || Some(target)),
        None
    );
}

#[test]
fn absolute_samples_do_not_use_relative_acceleration() {
    let event = packet(CGEventType::MouseMoved, (65536, 65536), true);
    assert!(matches!(
        read_motion(PortalEventKind::Move, &event, true),
        PortalMotion::Quartz(_)
    ));
}

fn check_delta(event: &CGEvent, at: Point, target: Point) {
    for (field, expected) in [
        (CGEventField::MouseEventDeltaX, target.0 - at.0),
        (CGEventField::MouseEventDeltaY, target.1 - at.1),
    ] {
        let got = CGEvent::double_value_field(Some(event), field);
        assert!(
            (got - expected).abs() <= 1.,
            "delta {got}, expected {expected}"
        );
    }
}

#[test]
fn fractional_motion_preserves_every_prefix_and_reverses_to_zero() {
    let start = (1752.5, -741.5);
    for kind in [CGEventType::MouseMoved, CGEventType::LeftMouseDragged] {
        let event = packet(kind, (0, 0), false);
        let mut deltas = MotionDeltas::new(start);
        let mut sum = (0., 0.);
        for i in (1..=1000).chain((0..1000).rev()) {
            let travel = f64::from(i) * 0.25 * 1280. / 1_052.800_048_828_125;
            let target = (start.0 + travel, start.1 - travel / 3.);
            deltas.write(&event, portal_event_kind(kind, &event).unwrap(), target);
            let p = CGEvent::location(Some(&event));
            assert!((p.x - target.0).hypot(p.y - target.1) < 0.001);
            sum.0 += CGEvent::double_value_field(Some(&event), CGEventField::MouseEventDeltaX);
            sum.1 += CGEvent::double_value_field(Some(&event), CGEventField::MouseEventDeltaY);
            assert!(
                (sum.0 - (target.0 - start.0)).abs() <= 0.5,
                "step {i}: {sum:?}"
            );
            assert!(
                (sum.1 - (target.1 - start.1)).abs() <= 0.5,
                "step {i}: {sum:?}"
            );
        }
        assert_eq!(sum, (0., 0.));
    }
}

#[test]
fn quartz_window_drag_excludes_delayed_pointer_corrections_from_travel() {
    use objc2_core_graphics::{CGEventField as Field, CGMouseButton};

    let mut portal = ViewerPortal::new();
    let g = PortalGeometry::new(7, 42, IMAGE, DISPLAY, 24., true);
    portal.set_geometry(Some(g), USERS);
    let down = PortalEventKind::Down(0);
    let mut time = Duration::ZERO;
    let start = portal
        .activate(g, down, IMAGE.mid(), Stamp(time), USERS, vec![])
        .unwrap();
    portal.grab_window(Rect::new(start.0 - 100., start.1 - 20., 480., 280.), start);
    let mut deltas = MotionDeltas::new(start);
    let kind = PortalEventKind::Drag(0);
    let mut total = (0, 0);
    let mut previous = 0;
    for (sample, offset) in (1..).zip([4, 8, 12, 20, 28, 36]) {
        time += Duration::from_millis(8);
        let raw = (start.0 + f64::from(offset), start.1);
        let event = CGEvent::new_mouse_event(
            None,
            CGEventType::LeftMouseDragged,
            CGPoint::new(raw.0, raw.1),
            CGMouseButton::Left,
        )
        .unwrap();
        let dx = offset - previous;
        previous = offset;
        CGEvent::set_integer_value_field(Some(&event), Field::MouseEventDeltaX, i64::from(dx));
        CGEvent::set_integer_value_field(Some(&event), Field::MouseEventDeltaY, 0);
        let motion = read_motion(kind, &event, true);
        assert_eq!(motion, PortalMotion::Quartz((f64::from(dx), 0.)));
        let input = PortalInput {
            kind,
            raw,
            motion,
            timestamp: Stamp(time),
            any_button_down: true,
        };
        let PortalStep::Route { target, .. } = portal.step(input, USERS) else {
            panic!("lost window drag at sample {sample}")
        };
        deltas.write(&event, kind, target);
        let at = CGEvent::location(Some(&event));
        let travel = sample * 8;
        check((at.x, at.y), (start.0 + f64::from(travel), start.1));
        total.0 += CGEvent::integer_value_field(Some(&event), Field::MouseEventDeltaX);
        total.1 += CGEvent::integer_value_field(Some(&event), Field::MouseEventDeltaY);
        assert_eq!(total, (i64::from(travel), 0));
        let at = portal
            .pointer_correction(kind, motion, raw, || None)
            .unwrap();
        portal.note_pointer_warp(raw, at, Stamp(time + Duration::from_millis(10)));
    }
}

#[test]
fn moving_the_viewer_during_a_drag_updates_limits_and_preserves_travel() {
    let mut rt = PortalRuntime::new();
    let time = Stamp(Duration::ZERO);
    let g = PortalGeometry::new(7, 42, IMAGE, DISPLAY, 24., true);
    rt.model.set_geometry(Some(g), USERS);
    let start = rt
        .model
        .activate(
            g,
            PortalEventKind::Down(0),
            IMAGE.mid(),
            time,
            USERS,
            vec![],
        )
        .unwrap();
    rt.deltas = MotionDeltas::new(start);
    rt.model
        .grab_window(Rect::new(start.0 - 100., start.1 - 20., 480., 280.), start);
    let kind = PortalEventKind::Drag(0);
    let event = packet(CGEventType::LeftMouseDragged, (0, 0), false);
    let mut total = 0.;
    for (shift, dx, travel) in [(0., 4.125, 8.25), (20., 0.25, -31.25), (20., 500., 260.)] {
        let moved = PortalGeometry::new(7, 42, IMAGE.offset(shift, 0.), DISPLAY, 24., true);
        assert_eq!(rt.model.set_geometry(Some(moved), USERS), None);
        let input = PortalInput {
            kind,
            raw: start,
            motion: PortalMotion::Relative((dx, 0.)),
            timestamp: time,
            any_button_down: true,
        };
        let PortalStep::Route { target, .. } = rt.model.step(input, USERS) else {
            panic!("lost drag")
        };
        check(target, (start.0 + travel, start.1));
        rt.deltas.write(&event, kind, target);
        total += CGEvent::double_value_field(Some(&event), CGEventField::MouseEventDeltaX);
        assert!((total - travel).abs() <= 0.5);
    }
}

#[test]
fn relative_hid_replay_tracks_each_frame_through_drag_reversal_and_exit() {
    // Accelerated 16.16 vectors and independent screen displacements from a Mac mouse.
    let samples = [
        ((-415_564, 692_611), (-6.34, 10.57)),
        ((-443_338, 576_343), (-6.77, 8.79)),
        ((-443_338, 576_343), (-6.77, 8.79)),
        ((-406_585, 447_244), (-6.21, 6.82)),
        ((-406_585, 447_244), (-6.21, 6.82)),
        ((-509_942, 424_955), (-7.78, 6.48)),
        ((-427_052, 310_582), (-6.52, 4.74)),
        ((-528_554, 243_951), (-8.07, 3.72)),
        ((-930_664, 517_033), (-14.20, 7.89)),
        ((-1_795_929, 665_158), (-27.41, 10.15)),
        ((-1_218_747, 110_795), (-18.60, 1.69)),
        ((-1_418_343, 0), (-21.64, 0.)),
        ((-2_641_435, -310_758), (-40.31, -4.74)),
    ];
    for drag in [false, true] {
        let mut portal = ViewerPortal::new();
        let g = PortalGeometry::new(7, 42, IMAGE, DISPLAY, 24., true);
        portal.set_geometry(Some(g), USERS);
        let mut expected = (540., 380.);
        let mut at = portal
            .activate(
                g,
                PortalEventKind::Move,
                expected,
                Stamp(Duration::ZERO),
                USERS,
                vec![],
            )
            .unwrap();
        let mut deltas = MotionDeltas::new(at);
        let mut time = Duration::ZERO;
        let mut step = |kind, raw, motion| {
            time += Duration::from_millis(8);
            portal.step(
                PortalInput {
                    kind,
                    raw,
                    motion,
                    timestamp: Stamp(time),
                    any_button_down: matches!(
                        kind,
                        PortalEventKind::Down(_) | PortalEventKind::Drag(_)
                    ),
                },
                USERS,
            )
        };
        let idle = PortalMotion::Quartz((0., 0.));
        if drag {
            assert!(matches!(
                step(PortalEventKind::Down(0), at, idle),
                PortalStep::Route { held: true, .. }
            ));
        }
        let ty = if drag {
            CGEventType::LeftMouseDragged
        } else {
            CGEventType::MouseMoved
        };
        for dir in [1, -1] {
            for ((dx, dy), (x, y)) in samples {
                let event = packet(ty, (dx * dir, dy * dir), false);
                let kind = portal_event_kind(CGEvent::r#type(Some(&event)), &event).unwrap();
                let dx = x * f64::from(dir);
                let dy = y * f64::from(dir);
                expected = (expected.0 + dx, expected.1 + dy);
                let raw = (at.0 + dx, at.1 + dy);
                CGEvent::set_location(Some(&event), CGPoint::new(raw.0, raw.1));
                CGEvent::set_double_value_field(
                    Some(&event),
                    CGEventField::MouseEventDeltaX,
                    1440. + dx,
                );
                let motion = read_motion(kind, &event, true);
                let route = step(kind, raw, motion);
                let PortalStep::Route {
                    surrogate,
                    target,
                    held,
                    ..
                } = route
                else {
                    panic!("lost cursor at {expected:?}: {route:?}");
                };
                assert_eq!(held, drag);
                check(surrogate, expected);
                check(
                    target,
                    (1440. + 2. * (expected.0 - 200.), 2. * (expected.1 - 200.)),
                );
                deltas.write(&event, kind, target);
                check_delta(&event, at, target);
                let routed = CGEvent::location(Some(&event));
                at = (routed.x, routed.y);
                check(at, target);
            }
        }
        if drag {
            assert!(matches!(
                step(PortalEventKind::Up(0), at, idle),
                PortalStep::Route { held: false, .. }
            ));
        }
        let exit = step(
            PortalEventKind::Move,
            (1441., at.1),
            PortalMotion::Relative((-345., 0.)),
        );
        let PortalStep::Exit { to, rewrite: true } = exit else {
            panic!("{exit:?}")
        };
        check(to, (195., 380.));
        assert!(!portal.is_active());
    }
}

#[test]
fn the_portal_notes_the_users_input_whether_or_not_it_takes_it() {
    let event = packet(CGEventType::MouseMoved, (1, 1), false);
    let (kind, capture) = (CGEventType::MouseMoved, Capture::read(&event));
    let before = real_input::activity_here();
    let routed = handle_hid_event(kind, &event, capture, &mut HitTest::default());
    assert_eq!(routed, None, "no Portal is open");
    assert_eq!(real_input::activity_here(), before + 1);
}
