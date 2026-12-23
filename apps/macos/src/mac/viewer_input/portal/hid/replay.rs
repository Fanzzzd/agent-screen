//! A minimal Quartz v2 mouse packet containing an IOHID pointer and its
//! accelerated child. No device identifiers, timestamps or global event posts.
use super::*;
use agent_screen_model::viewer_portal::{MotionMode, WindowHit};
use objc2_core_foundation::{CFData, CFRetained};
use objc2_core_graphics::CGMouseButton;
use std::cell::Cell;

mod drag;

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

fn mouse(kind: CGEventType, raw: Point) -> CFRetained<CGEvent> {
    CGEvent::new_mouse_event(None, kind, CGPoint::new(raw.0, raw.1), CGMouseButton::Left).unwrap()
}

fn begin<'a>(rt: &mut PortalRuntime, cg: &'a CGEvent, ms: u64) -> PointerEvent<'a> {
    let capture = Capture {
        decoded: Ok(Stamp(Duration::from_millis(ms))),
    };
    PointerEvent::begin(rt, CGEvent::r#type(Some(cg)), cg, capture).unwrap()
}

struct Replay<'a> {
    rt: PortalRuntime,
    pointer: Pointer<'a>,
}

struct Pointer<'a> {
    users: &'a [Rect],
    warp: Cell<Option<Point>>,
    completion: Option<Stamp>,
}

impl PointerIo for Pointer<'_> {
    fn with_users<R>(&self, f: impl FnOnce(&[Rect]) -> R) -> R {
        f(self.users)
    }

    fn button_down(&self, _: Option<u8>) -> bool {
        false
    }
    fn live(&self) -> Option<Point> {
        None
    }

    fn warp(&self, at: Point) -> Option<Stamp> {
        assert!(self.warp.replace(Some(at)).is_none());
        self.completion
    }
}

impl<'a> Replay<'a> {
    fn enter(g: PortalGeometry, users: &'a [Rect], at: Point, cg: &CGEvent) -> Self {
        let mut rt = PortalRuntime::new();
        rt.model.set_geometry(Some(g), users);
        CGEvent::set_location(Some(cg), CGPoint::new(at.0, at.1));
        let event = begin(&mut rt, cg, 0);
        let target = rt
            .model
            .activate(g, event.kind, at, event.timestamp(), users, vec![])
            .unwrap();
        event.entered(&mut rt, target, event.timestamp());
        Self {
            rt,
            pointer: Pointer {
                users,
                warp: Cell::new(None),
                completion: None,
            },
        }
    }

    fn start(at: Point, kind: CGEventType) -> Self {
        let g = PortalGeometry::new(7, 42, IMAGE, DISPLAY, 24., true);
        Self::enter(g, USERS, at, &mouse(kind, at))
    }

    fn pressed_at(target: Point) -> Self {
        let at = agent_screen_model::viewer_portal::agent_to_viewer(target, DISPLAY, IMAGE);
        Self::start(at, CGEventType::LeftMouseDown)
    }

    fn send(&mut self, event: &CGEvent, ms: u64, completed: Option<u64>) -> PortalStep {
        self.pointer.warp.set(None);
        self.pointer.completion = completed.map(|t| Stamp(Duration::from_millis(t)));
        begin(&mut self.rt, event, ms).step(&mut self.rt, false, &self.pointer)
    }

    fn title(&mut self, frame: Rect) {
        self.rt.model.press_window(frame, WindowHit::Title).unwrap();
    }

    fn target(&self) -> Point {
        self.rt.model.target().unwrap()
    }
}

fn relative(kind: CGEventType, raw: Point, delta: (i32, i32)) -> CFRetained<CGEvent> {
    let event = packet(kind, delta, false);
    CGEvent::set_location(Some(&event), CGPoint::new(raw.0, raw.1));
    event
}

#[test]
fn button_entry_keeps_its_native_press_and_click_slop() {
    let target = DISPLAY.mid();
    let mut replay = Replay::pressed_at(target);
    assert!(replay.rt.model.has_buttons_held());
    let dragged = relative(
        CGEventType::LeftMouseDragged,
        (target.0 + 1., target.1 + 1.),
        (1 << 16, 1 << 16),
    );
    assert_eq!(replay.send(&dragged, 2, None), PortalStep::Hold { target });
    assert_eq!(CGEvent::r#type(Some(&dragged)), CGEventType::MouseMoved);
    check_delta(&dragged, target, target);
    let up = mouse(CGEventType::LeftMouseUp, target);
    assert!(
        matches!(replay.send(&up, 3, None), PortalStep::Route { target: at, held: false, .. } if at == target)
    );
}

#[test]
fn click_slop_and_reversal_use_the_press_as_the_delta_origin() {
    let mut r = Replay::start(IMAGE.mid(), CGEventType::MouseMoved);
    let hover = relative(CGEventType::MouseMoved, DISPLAY.mid(), (139_264, 0));
    r.send(&hover, 5, None);
    let from = r.target();
    r.send(&mouse(CGEventType::LeftMouseDown, from), 10, None);
    let mut at = from;
    for (ms, dx, delta) in [(15, 131_072, 0), (20, 77_824, 6), (25, -208_896, -6)] {
        let raw = (at.0 + f64::from(dx) / 65536., at.1);
        let event = relative(CGEventType::LeftMouseDragged, raw, (dx, 0));
        r.send(&event, ms, Some(ms + 1));
        let expected_kind = if ms == 15 {
            CGEventType::MouseMoved
        } else {
            CGEventType::LeftMouseDragged
        };
        assert_eq!(CGEvent::r#type(Some(&event)), expected_kind);
        assert_eq!(
            CGEvent::integer_value_field(Some(&event), CGEventField::MouseEventDeltaX),
            delta
        );
        at = r.target();
        let p = CGEvent::location(Some(&event));
        check((p.x, p.y), at);
    }
    check(at, from);
    assert!(matches!(
        r.send(&mouse(CGEventType::LeftMouseUp, at), 30, None),
        PortalStep::Route { held: false, .. }
    ));
}

#[test]
fn relative_drag_keeps_hardware_and_event_aligned_after_a_reversal() {
    let mut hardware = (1800., 250.);
    let mut r = Replay::pressed_at(hardware);
    let mut target = hardware;
    for (dx, dy) in [(12, 15), (0, 0), (-12, -15), (0, 0)] {
        hardware = (hardware.0 + f64::from(dx), hardware.1 + f64::from(dy));
        target = (target.0 + 2. * f64::from(dx), target.1 + 2. * f64::from(dy));
        let event = relative(
            CGEventType::LeftMouseDragged,
            hardware,
            (dx << 16, dy << 16),
        );
        r.send(&event, 0, Some(0));
        hardware = r.pointer.warp.get().unwrap_or(hardware);
        check(hardware, target);
        check(r.target(), target);
    }
}

#[test]
fn absolute_pointer_takes_precedence_over_an_accelerated_child() {
    let event = packet(CGEventType::MouseMoved, (65536, 65536), true);
    let mut r = Replay::start(IMAGE.mid(), CGEventType::MouseMoved);
    let at = r.target();
    CGEvent::set_location(Some(&event), CGPoint::new(at.0, at.1));
    r.send(&event, 10, None);
    assert_eq!(r.rt.model.motion_mode(), Some(MotionMode::Absolute));
}

#[test]
fn absolute_pointer_travels_at_the_same_speed_over_a_title_and_while_dragging_it() {
    let screen = &[Rect::new(0., 0., 1280., 720.)];
    let picture = Rect::new(252.8, 131., 774.4, 484.);
    let display = Rect::new(1280., -1200., 1920., 1200.);
    let g = PortalGeometry::new(7, 42, picture, display, 24., true);
    let start = (649., 400.);
    for held in [true, false] {
        let entry = if held {
            packet(CGEventType::MouseMoved, (0, 0), true)
        } else {
            mouse(CGEventType::MouseMoved, start)
        };
        let mut r = Replay::enter(g, screen, start, &entry);
        let from = r.target();
        if held {
            r.send(
                &mouse(CGEventType::LeftMouseDown, (2253.48, -533.35)),
                150,
                None,
            );
            r.title(Rect::new(from.0 - 180., from.1 - 24., 230., 410.));
        }
        for i in 1_u32..=6 {
            let expected = (start.0 + f64::from(i) * 16., start.1);
            let raw = (display.x + expected.0 * 1.5, -533.347_656_25);
            // WindowServer can omit the HID payload from every drag event.
            let event = if held {
                mouse(CGEventType::LeftMouseDragged, raw)
            } else {
                packet(CGEventType::MouseMoved, (0, 0), true)
            };
            CGEvent::set_location(Some(&event), CGPoint::new(raw.0, raw.1));
            let (x, y) = if i == 1 { (1628, -932) } else { (24, 0) };
            CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventDeltaX, x);
            CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventDeltaY, y);
            let PortalStep::Route {
                surrogate, target, ..
            } = r.send(&event, u64::from(i) * 260, None)
            else {
                panic!("lost pointer at step {i}")
            };
            assert!(r.pointer.warp.get().is_none());
            check(surrogate, expected);
            check(
                target,
                agent_screen_model::viewer_portal::viewer_to_agent(expected, picture, display),
            );
        }
    }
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
fn moving_the_viewer_during_a_drag_updates_limits_and_preserves_travel() {
    let start = DISPLAY.mid();
    let mut r = Replay::pressed_at(start);
    r.title(Rect::new(start.0 - 100., start.1 - 20., 480., 280.));
    let mut total = 0.;
    for (shift, dx, travel) in [
        (0., 270_336, 8.25),
        (20., 16_384, -31.25),
        (20., 500 << 16, 260.),
    ] {
        let moved = PortalGeometry::new(7, 42, IMAGE.offset(shift, 0.), DISPLAY, 24., true);
        assert_eq!(r.rt.model.set_geometry(Some(moved), USERS), None);
        let event = relative(CGEventType::LeftMouseDragged, start, (dx, 0));
        let PortalStep::Route { target, .. } = r.send(&event, 0, None) else {
            panic!("lost drag")
        };
        check(target, (start.0 + travel, start.1));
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
        let mut expected = (540., 380.);
        let mut r = Replay::start(expected, CGEventType::MouseMoved);
        let mut at = r.target();
        let mut ms = 0;
        if drag {
            assert!(matches!(
                r.send(&mouse(CGEventType::LeftMouseDown, at), ms, None),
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
                ms += 8;
                let route = r.send(&event, ms, None);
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
                check_delta(&event, at, target);
                let routed = CGEvent::location(Some(&event));
                at = (routed.x, routed.y);
                check(at, target);
            }
        }
        if drag {
            assert!(matches!(
                r.send(&mouse(CGEventType::LeftMouseUp, at), ms + 8, None),
                PortalStep::Route { held: false, .. }
            ));
        }
        let exit = r.send(
            &relative(CGEventType::MouseMoved, (1441., at.1), (-345 << 16, 0)),
            ms + 16,
            None,
        );
        let PortalStep::Exit { to, rewrite: true } = exit else {
            panic!("{exit:?}")
        };
        check(to, (195., 380.));
        assert!(!r.rt.model.is_active());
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
