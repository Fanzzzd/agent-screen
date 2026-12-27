use super::*;
use objc2_core_graphics::CGEventField as Field;

fn quartz(
    raw: Point,
    delta: (i64, i64),
    counts: (i64, i64),
    flags: CGEventFlags,
) -> CFRetained<CGEvent> {
    let event = mouse(CGEventType::LeftMouseDragged, raw);
    CGEvent::set_flags(Some(&event), flags);
    set_motion(&event, delta, counts);
    event
}

fn set_motion(event: &CGEvent, delta: (i64, i64), counts: (i64, i64)) {
    for (field, value) in [
        (Field::MouseEventDeltaX, delta.0),
        (Field::MouseEventDeltaY, delta.1),
        (Field::EventUnacceleratedPointerMovementX, counts.0),
        (Field::EventUnacceleratedPointerMovementY, counts.1),
    ] {
        CGEvent::set_integer_value_field(Some(event), field, value);
    }
}

fn after_hid_drag(dx: i32) -> (Replay<'static>, Point) {
    let at = DISPLAY.mid();
    let mut r = Replay::pressed_at(at);
    r.title(Rect::new(at.0 - 120., at.1 - 20., 360., 240.));
    let hid = relative(
        CGEventType::LeftMouseDragged,
        (at.0 + f64::from(dx), at.1),
        (dx << 16, 0),
    );
    r.send(&hid, 20, Some(35));
    let correction = r.pointer.warp.get().unwrap();
    (r, correction)
}

#[test]
fn an_outside_click_retires_the_previous_window_repair() {
    let outside = (40., 40.);
    for button in [CGEventType::LeftMouseDown, CGEventType::RightMouseDown] {
        let (mut portal, to) = after_hid_drag(5);
        let press = portal.rt.model.window_press().unwrap();
        portal.send(&mouse(CGEventType::LeftMouseUp, to), 40, None);
        portal.rt.model.force_exit(USERS);
        let moved = Rect::new(DISPLAY.max_x() - 10., to.1 - 20., 360., 240.);
        let repair = |r: &Replay<'_>| press.repair(&r.rt.model, moved, DISPLAY, to);
        assert_eq!(
            portal.send(&mouse(CGEventType::MouseMoved, outside), 45, None),
            PortalStep::PassThrough
        );
        assert!(repair(&portal).is_some());
        assert_eq!(
            portal.send(&mouse(button, outside), 50, None),
            PortalStep::PassThrough
        );
        assert_eq!(repair(&portal), None, "{button:?}");
    }
}

#[test]
fn first_stationary_packet_after_hid_does_not_replay_a_correction() {
    for flags in [CGEventFlags::empty(), CGEventFlags::MaskNonCoalesced] {
        let (mut portal, to) = after_hid_drag(27);
        let event = quartz(to, (27, 0), (0, 0), flags);
        portal.send(&event, 30, None);
        assert_eq!(portal.target(), to, "flags={flags:?}");
    }
}

#[test]
fn zero_counts_preserve_a_reversal_and_do_not_replay_the_correction() {
    let (x, y) = DISPLAY.mid();
    let flags = CGEventFlags::empty();
    for (raw, delta, expected) in [(8., -2, 6.), (10., 5, 10.)] {
        for first in [
            relative(CGEventType::LeftMouseDragged, (x + 5., y), (5 << 16, 0)),
            quartz((x + 5., y), (5, 0), (0, 0), flags),
        ] {
            let mut portal = Replay::pressed_at((x, y));
            portal.title(Rect::new(x - 120., y - 20., 360., 240.));
            portal.send(&first, 20, Some(35));
            assert_eq!(portal.pointer.warp.get(), Some((x + 10., y)));
            for (ms, at, dx, target) in [
                (30, raw, delta, expected),
                (40, raw - 1., -1, expected - 2.),
            ] {
                let event = quartz((x + at, y), (dx, 0), (0, 0), flags);
                let before = portal.target();
                portal.send(&event, ms, None);
                assert_eq!(portal.target(), (x + target, y), "sample at {ms} ms");
                assert_eq!(
                    CGEvent::double_value_field(Some(&event), Field::MouseEventDeltaX),
                    x + target - before.0
                );
            }
        }
    }
}

#[test]
fn quartz_window_drag_excludes_delayed_pointer_corrections_from_travel() {
    let (x, y) = DISPLAY.mid();
    for (flags, counts) in [
        (CGEventFlags::MaskNonCoalesced, (0, 0)),
        (CGEventFlags::empty(), (4, 0)),
    ] {
        let mut r = Replay::pressed_at((x, y));
        r.title(Rect::new(x - 100., y - 20., 480., 280.));
        let mut total = (0, 0);
        let mut previous = 0;
        for (sample, offset) in (1..).zip([4, 8, 12, 20, 28, 36]) {
            let time = u64::try_from(sample).unwrap() * 8;
            let raw = (x + f64::from(offset), y);
            let event = quartz(raw, (i64::from(offset - previous), 0), counts, flags);
            previous = offset;
            r.send(&event, time, Some(time + 10));
            let travel = sample * 8;
            let target = (x + f64::from(travel), y);
            assert_eq!(r.pointer.warp.get(), Some(target));
            let at = CGEvent::location(Some(&event));
            check((at.x, at.y), target);
            total.0 += CGEvent::integer_value_field(Some(&event), Field::MouseEventDeltaX);
            total.1 += CGEvent::integer_value_field(Some(&event), Field::MouseEventDeltaY);
            assert_eq!(total, (i64::from(travel), 0));
        }
    }
}

#[test]
fn noncoalesced_queued_packet_keeps_travel_in_the_same_direction_as_the_warp() {
    let (mut portal, to) = after_hid_drag(5);
    let event = quartz(
        (to.0 + 2., to.1),
        (7, 0),
        (12, 0),
        CGEventFlags::MaskNonCoalesced,
    );
    portal.send(&event, 30, None);
    assert_eq!(portal.target(), (to.0 + 14., to.1));
}

#[test]
fn same_direction_corrections_do_not_triple_a_two_point_reversal() {
    for capture in [40, 0, 47] {
        let (mut portal, _) = after_hid_drag(5);
        let (x, y) = DISPLAY.mid();
        let point = |dx| (x + dx, y);
        let turn = quartz(point(3.), (-2, 0), (-5, 0), CGEventFlags::MaskNonCoalesced);
        portal.send(&turn, 30, Some(45));
        assert_eq!(portal.pointer.warp.get(), Some(point(6.)));
        assert_eq!(portal.target(), point(6.));
        for (ms, raw, dx, counts, expected) in [(capture, 12., 2, 9, 10.), (50, 6.5, 1, 2, 11.)] {
            let event = quartz(point(raw), (dx, 0), (counts, 0), CGEventFlags::empty());
            portal.send(&event, ms, None);
            assert_eq!(portal.target(), point(expected));
        }
    }
}

#[test]
fn coalesced_window_drag_keeps_each_physical_step_through_a_reversal() {
    // Native displacement from the preceding hardware correction, in 1/256 pt,
    // and unaccelerated X/Y counts from the same Quartz samples.
    let samples = [
        ((-57, -118), (-1, -2)),
        ((0, -149), (0, -2)),
        ((-4, -85), (0, -1)),
        ((0, -46), (0, 0)),
        ((-817, -415), (-9, -5)),
        ((-1417, -480), (-13, -4)),
        ((-1814, -382), (-16, -3)),
        ((-1828, -242), (-16, -2)),
        ((-1499, -87), (-13, -1)),
        ((-942, 0), (-9, 0)),
        ((439, 0), (5, 0)),
        ((794, 0), (8, 0)),
        ((1400, 0), (13, 0)),
        ((1481, 55), (13, 0)),
        ((1103, 102), (11, 1)),
        ((711, 54), (8, 0)),
        ((337, 45), (4, 0)),
    ];
    let (mut portal, mut hardware) = after_hid_drag(-7);
    let mut previous = (DISPLAY.mid().0 - 7., DISPLAY.mid().1);
    let mut expected = portal.rt.model.surrogate().unwrap();
    let mut stamp = 30;
    for ((x, y), counts) in samples {
        let dx = f64::from(x) / 256.;
        let dy = f64::from(y) / 256.;
        let raw = (hardware.0 + dx, hardware.1 + dy);
        let delta = (
            crate::num::round_i64(raw.0 - previous.0),
            crate::num::round_i64(raw.1 - previous.1),
        );
        let event = quartz(raw, delta, counts, CGEventFlags::empty());
        previous = raw;
        let PortalStep::Route { surrogate, .. } = portal.send(&event, stamp, Some(stamp + 21))
        else {
            panic!("lost drag")
        };
        hardware = portal.pointer.warp.get().unwrap_or(raw);
        expected = (expected.0 + dx, expected.1 + dy);
        assert_eq!(surrogate, expected);
        let delivered = CGEvent::location(Some(&event));
        check(
            (delivered.x, delivered.y),
            agent_screen_model::viewer_portal::viewer_to_agent(expected, IMAGE, DISPLAY),
        );
        stamp += 17;
    }
}

#[test]
fn clicks_between_sweeps_never_move_the_pointer_by_their_correction() {
    // The first packet after the press is stamped before its correction (true),
    // or a drag reports the correction and the next move repeats it (false).
    for early in [true, false] {
        for counts in [0, 1] {
            let start = IMAGE.mid();
            let mut portal = Replay::start(start, CGEventType::MouseMoved);
            let mut hardware = portal.target();
            let mut expected = start;
            let mut ms = 100;
            for sweep in 0..10 {
                let step = if sweep % 2 == 0 { -20 } else { 20 };
                for _ in 0..10 {
                    ms += 8;
                    hardware.0 += f64::from(step);
                    expected.0 += f64::from(step);
                    let hid = relative(CGEventType::MouseMoved, hardware, (step << 16, 0));
                    portal.send(&hid, ms, None);
                }
                let old = hardware;
                ms += 60;
                let press = mouse(CGEventType::LeftMouseDown, old);
                portal.send(&press, ms, Some(ms + 5));
                hardware = portal.pointer.warp.get().expect("a click correction");
                let base = crate::num::round_i64(hardware.0 - old.0);
                let stamp = if early { ms + 2 } else { ms + 40 };
                if !early {
                    let still = quartz(hardware, (base, 0), (0, 0), CGEventFlags::empty());
                    portal.send(&still, ms + 20, None);
                }
                portal.send(&mouse(CGEventType::LeftMouseUp, hardware), stamp, None);
                hardware.0 += 1.;
                expected.0 += 1.;
                let first = mouse(CGEventType::MouseMoved, hardware);
                set_motion(&first, (base + 1, 0), (counts, 0));
                portal.send(&first, stamp, None);
                check(portal.rt.model.surrogate().unwrap(), expected);
                ms += 60;
            }
        }
    }
}

#[test]
fn a_drag_queued_before_its_correction_keeps_its_travel_with_every_button() {
    for (number, down, dragged) in [
        (
            1,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseDragged,
        ),
        (
            2,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseDragged,
        ),
    ] {
        let start = IMAGE.mid();
        let mut portal = Replay::start(start, CGEventType::MouseMoved);
        let entry = portal.target();
        let old = (entry.0 + 12., entry.1);
        portal.send(
            &relative(CGEventType::MouseMoved, old, (12 << 16, 0)),
            10,
            None,
        );
        let press = mouse(down, old);
        CGEvent::set_integer_value_field(Some(&press), Field::MouseEventButtonNumber, number);
        portal.send(&press, 20, Some(25));
        assert_eq!(portal.pointer.warp.get(), Some((old.0 + 12., old.1)));
        let queued = mouse(dragged, (old.0 + 8., old.1));
        CGEvent::set_integer_value_field(Some(&queued), Field::MouseEventButtonNumber, number);
        set_motion(&queued, (8, 0), (8, 0));
        portal.send(&queued, 22, None);
        check(
            portal.rt.model.surrogate().unwrap(),
            (start.0 + 20., start.1),
        );
    }
}
