use super::*;

const DISPLAY: Rect = Rect::new(3000.0, 0.0, 1600.0, 1000.0);

/// The picture at `scale` of the display, at (100, 200) on the user's
/// screen.
fn geometry(scale: f64) -> Geometry {
    Geometry {
        picture: Rect::new(100.0, 200.0, 1600.0 * scale, 1000.0 * scale),
        display: DISPLAY,
    }
}

fn ok(holder: Holder) -> Conditions {
    Conditions {
        display: 7,
        holder,
        seen: Seen::default(),
    }
}

fn on_at(p: Point, g: &Geometry) -> State {
    let mut s = State::Off;
    s.enter(p, g, &ok(Holder::Takeover)).unwrap();
    s
}

#[test]
fn the_menu_strip_stays_with_the_viewer_without_rescaling_the_image() {
    for scale in [0.5, 0.75, 1.0] {
        let full = geometry(scale);
        let native = full.below_menu(24.0);
        let strip = Point::new(150.0, full.picture.y + 12.0 * scale);
        assert!(!on_picture(strip, native.picture));
        let center = Point::new(150.0, full.picture.y + 500.0 * scale);
        assert_eq!(map(center, &native), map(center, &full));
        let mut state = State::Off;
        assert_eq!(
            state.input(Input::Press, strip, &native, &ok(Holder::Live)),
            Err(Refusal::NotOnPicture)
        );
    }
}

#[test]
fn a_paint_cannot_override_a_modal_or_a_hand_back() {
    let g = geometry(0.5);
    let p = Picture {
        window: 9,
        frame: g.picture,
        content: [0., 0., 800., 500.],
        display: 7,
        blocked: false,
        menu_height: 24.,
    };
    let mut viewer = Viewer::default();
    let on = on_at(Point::new(300., 400.), &g);
    viewer.publish(State::Off, [(7, Holder::Takeover)].into());
    viewer.paint(State::Off, Some(p), false, |_| DISPLAY);
    assert_eq!(viewer.candidate(None), Some(p));
    viewer.block(Blocker::Modal, true);
    viewer.block(Blocker::GiveMenu, true);
    viewer.block(Blocker::GiveMenu, false);
    assert_eq!(
        viewer.paint(on, Some(p), false, |_| DISPLAY),
        Some(Leave::NotOperable)
    );
    assert_eq!(viewer.candidate(Some(Input::Press)), None);
    viewer.block(Blocker::Modal, false);
    assert_eq!(viewer.hand_back(on, 7), Some(Leave::TakeoverEnded));
    viewer.paint(State::Off, Some(p), false, |_| DISPLAY);
    assert_eq!(viewer.candidate(Some(Input::Press)), None);
    viewer.publish(State::Off, [(7, Holder::Live)].into());
    assert_eq!(viewer.candidate(None), None);
    assert_eq!(viewer.candidate(Some(Input::Press)), Some(p));
    assert_eq!(viewer.publish(on, [(7, Holder::Live)].into()), None);
    viewer.publish(on, [(7, Holder::Takeover)].into());
    assert_eq!(
        viewer.publish(on, [(7, Holder::Live)].into()),
        Some(Leave::TakeoverEnded)
    );
}

fn drawn(s: &State) -> Point {
    match s {
        State::On { drawn, .. } => *drawn,
        State::Off => panic!("off"),
    }
}

fn warp(effects: &[Effect]) -> Point {
    effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::WarpTo(p) => Some(*p),
            _ => None,
        })
        .expect("a warp")
}

fn close(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
}

#[test]
fn drawn_is_the_only_source_of_position() {
    let g = geometry(0.5);
    let mut s = on_at(Point::new(300.0, 400.0), &g);
    for d in [(3.0, -2.0), (-7.5, 4.25), (12.0, 0.0)] {
        let effects = s.motion(Point::new(d.0, d.1), false, &g);
        let at = map(drawn(&s), &g);
        assert_eq!(
            effects,
            vec![
                Effect::SetEventLocation(at),
                Effect::WarpTo(at),
                Effect::DrawCursor(drawn(&s)),
            ]
        );
    }
    let last = drawn(&s);
    assert_eq!(warp(&s.end(Leave::ScreenLocked, &g)), last);
}

#[test]
fn enters_only_when_every_condition_holds() {
    let g = geometry(0.5);
    let p = Point::new(300.0, 400.0);
    let refused = |c: Conditions, at: Point| {
        let mut s = State::Off;
        let r = s.enter(at, &g, &c).unwrap_err();
        assert_eq!(s, State::Off);
        r
    };
    assert_eq!(
        refused(ok(Holder::Live), Point::new(99.0, 400.0)),
        Refusal::NotOnPicture
    );
    assert_eq!(refused(ok(Holder::Blocked), p), Refusal::NotOperable);
    let with = |f: fn(&mut Conditions)| {
        let mut c = ok(Holder::Live);
        f(&mut c);
        c
    };
    assert_eq!(
        refused(with(|c| c.seen.grant = true), p),
        Refusal::InputGrant
    );
    assert_eq!(
        refused(with(|c| c.seen.borrow = true), p),
        Refusal::KeyboardBorrow
    );
    assert_eq!(
        refused(with(|c| c.seen.held = true), p),
        Refusal::ButtonHeld
    );
    assert_eq!(
        refused(with(|c| c.seen.locked = true), p),
        Refusal::ScreenLocked
    );
    for holder in [Holder::Takeover, Holder::Manual, Holder::Review] {
        let mut s = State::Off;
        s.enter(p, &g, &ok(holder)).unwrap();
        assert_eq!(
            s,
            State::On {
                display: 7,
                drawn: p
            }
        );
        assert_eq!(s.enter(p, &g, &ok(holder)), Err(Refusal::AlreadyOn));
    }
}

#[test]
fn hover_over_a_live_display_enters_nothing() {
    let g = geometry(0.5);
    let mut s = State::Off;
    assert_eq!(
        s.enter(Point::new(300.0, 400.0), &g, &ok(Holder::Live)),
        Err(Refusal::LiveAwaitsInput)
    );
    assert_eq!(s, State::Off);
    assert!(s.motion(Point::new(4.0, 4.0), false, &g).is_empty());
}

#[test]
fn hover_over_a_display_the_user_operates_enters() {
    let g = geometry(0.5);
    let p = Point::new(300.0, 400.0);
    let at = map(p, &g);
    for holder in [Holder::Takeover, Holder::Manual, Holder::Review] {
        let mut s = State::Off;
        assert_eq!(
            s.enter(p, &g, &ok(holder)).unwrap(),
            vec![
                Effect::Disassociate,
                Effect::DrawCursor(p),
                Effect::HideSystemCursor,
                Effect::SetEventLocation(at),
                Effect::WarpTo(at),
            ],
            "{holder:?}"
        );
        assert!(s.is_on(), "{holder:?}");
    }
}

#[test]
fn a_press_or_scroll_on_a_live_display_starts_the_takeover_and_arrives() {
    let g = geometry(0.5);
    let p = Point::new(300.0, 400.0);
    let at = map(p, &g);
    for input in [Input::Press, Input::Scroll] {
        let mut s = State::Off;
        assert_eq!(
            s.input(input, p, &g, &ok(Holder::Live)).unwrap(),
            vec![
                Effect::Disassociate,
                Effect::DrawCursor(p),
                Effect::HideSystemCursor,
                Effect::WarpTo(at),
                Effect::StartTakeover(7),
                Effect::Deliver(input, at),
            ],
            "{input:?}"
        );
        assert_eq!(
            s,
            State::On {
                display: 7,
                drawn: p
            }
        );
    }
}

#[test]
fn a_press_on_a_display_the_user_operates_starts_no_takeover() {
    let g = geometry(0.5);
    let p = Point::new(300.0, 400.0);
    let at = map(p, &g);
    for holder in [Holder::Manual, Holder::Review, Holder::Takeover] {
        let mut s = State::Off;
        assert_eq!(
            s.input(Input::Press, p, &g, &ok(holder)).unwrap(),
            vec![
                Effect::Disassociate,
                Effect::DrawCursor(p),
                Effect::HideSystemCursor,
                Effect::WarpTo(at),
                Effect::Deliver(Input::Press, at),
            ],
            "{holder:?}"
        );
    }
}

#[test]
fn an_empty_picture_or_display_refuses() {
    let p = Point::new(100.0, 200.0);
    let empty_picture = Geometry {
        picture: Rect::new(100.0, 200.0, 0.0, 0.0),
        display: DISPLAY,
    };
    let empty_display = Geometry {
        picture: Rect::new(100.0, 200.0, 800.0, 500.0),
        display: Rect::new(3000.0, 0.0, 0.0, 1000.0),
    };
    assert!(!on_picture(p, empty_picture.picture));
    for g in [empty_picture, empty_display] {
        let mut s = State::Off;
        assert_eq!(
            s.enter(p, &g, &ok(Holder::Takeover)),
            Err(Refusal::EmptyGeometry)
        );
        assert_eq!(
            s.input(Input::Press, p, &g, &ok(Holder::Live)),
            Err(Refusal::EmptyGeometry)
        );
        assert_eq!(s, State::Off);
    }
}

#[test]
fn a_picture_that_loses_its_area_ends_on_the_next_move() {
    let g = geometry(0.5);
    let p = Point::new(300.0, 400.0);
    let mut s = on_at(p, &g);
    let collapsed = Geometry {
        picture: Rect::new(100.0, 200.0, 0.0, 0.0),
        display: DISPLAY,
    };
    let effects = s.motion(Point::new(1.0, 0.0), false, &collapsed);
    assert_eq!(s, State::Off);
    assert_eq!(warp(&effects), Point::new(301.0, 400.0), "no jump");
    // The same with a button held, and with the display gone.
    let mut s = on_at(p, &g);
    let effects = s.motion(Point::new(1.0, 0.0), true, &collapsed);
    assert_eq!(s, State::Off);
    assert_eq!(warp(&effects), Point::new(301.0, 400.0));
    let gone = Geometry {
        picture: g.picture,
        display: Rect::new(0.0, 0.0, 0.0, 0.0),
    };
    let mut s = on_at(p, &g);
    let effects = s.motion(Point::new(1.0, 0.0), false, &gone);
    assert_eq!(s, State::Off);
    assert_eq!(warp(&effects), Point::new(301.0, 400.0));
    assert_eq!(warp_back(p, Rect::new(0.0, 0.0, 0.0, 0.0)), p);
}

#[test]
fn a_press_enters_only_when_every_condition_holds() {
    let g = geometry(0.5);
    let p = Point::new(300.0, 400.0);
    let mut c = ok(Holder::Live);
    c.seen.grant = true;
    let mut s = State::Off;
    assert_eq!(s.input(Input::Press, p, &g, &c), Err(Refusal::InputGrant));
    assert_eq!(
        s.input(Input::Press, p, &g, &ok(Holder::Blocked)),
        Err(Refusal::NotOperable)
    );
    assert_eq!(s, State::Off);
    let mut s = on_at(p, &g);
    assert_eq!(
        s.input(Input::Press, p, &g, &ok(Holder::Takeover)),
        Err(Refusal::AlreadyOn)
    );
}

#[test]
fn speed_is_the_same_at_every_picture_scale() {
    for scale in [0.25, 0.5, 1.0] {
        let g = geometry(scale);
        let ratio = 1.0 / scale;
        let start = Point::new(100.0 + 400.0 * scale, 200.0 + 300.0 * scale);
        let mut s = on_at(start, &g);
        let before = map(start, &g);
        let delta = Point::new(9.0, -4.0);
        s.motion(delta, false, &g);
        let after = drawn(&s);
        assert!(close(after, Point::new(start.x + 9.0, start.y - 4.0)));
        let moved = map(after, &g);
        assert!(close(
            Point::new(moved.x - before.x, moved.y - before.y),
            Point::new(delta.x * ratio, delta.y * ratio)
        ));
    }
}

#[test]
fn display_point_stays_one_point_inside_the_display() {
    let g = geometry(0.5);
    let p = &g.picture;
    assert_eq!(map(Point::new(p.x, p.y), &g), Point::new(3001.0, 1.0));
    assert_eq!(
        map(Point::new(p.max_x(), p.max_y()), &g),
        Point::new(4599.0, 999.0)
    );
    assert_eq!(
        map(Point::new(p.x + 400.0, p.y + 250.0), &g),
        Point::new(3800.0, 500.0)
    );
}

#[test]
fn leaving_the_picture_warps_back_to_the_edge_it_crossed() {
    let g = geometry(0.5);
    // Picture is x 100..900, y 200..700.
    let mut s = on_at(Point::new(890.0, 400.0), &g);
    let effects = s.motion(Point::new(60.0, 5.0), false, &g);
    assert_eq!(s, State::Off);
    let back = Point::new(901.0, 405.0);
    // The tapped move goes to the user's screen where the cursor lands.
    assert_eq!(
        effects,
        vec![
            Effect::SetEventLocation(back),
            Effect::WarpTo(back),
            Effect::Reassociate,
            Effect::ShowSystemCursor,
            Effect::ClearDrawnCursor,
        ]
    );

    let mut s = on_at(Point::new(105.0, 210.0), &g);
    let effects = s.motion(Point::new(-0.5, -40.0), false, &g);
    assert_eq!(warp(&effects), Point::new(104.5, 199.0));

    // Just past the edge: still a full point clear of it.
    let mut s = on_at(Point::new(899.0, 400.0), &g);
    let effects = s.motion(Point::new(1.25, 0.0), false, &g);
    assert_eq!(warp(&effects), Point::new(901.0, 400.0));
    assert!(!on_picture(warp(&effects), g.picture));

    // Out past a corner: a point clear on both axes.
    let mut s = on_at(Point::new(102.0, 202.0), &g);
    let effects = s.motion(Point::new(-2.25, -30.0), false, &g);
    assert_eq!(warp(&effects), Point::new(99.0, 199.0));
}

#[test]
fn a_held_button_keeps_the_pointer_on_the_picture_until_release() {
    let g = geometry(0.5);
    let mut s = on_at(Point::new(890.0, 400.0), &g);
    let effects = s.motion(Point::new(60.0, 0.0), true, &g);
    assert!(s.is_on());
    assert_eq!(drawn(&s), Point::new(900.0, 400.0));
    assert_eq!(warp(&effects), map(Point::new(900.0, 400.0), &g));
    assert!(s.release(&g).iter().all(|e| *e != Effect::Reassociate));
    assert!(s.is_on(), "release on the edge stays on");
    let effects = s.motion(Point::new(3.0, 0.0), false, &g);
    assert_eq!(s, State::Off);
    assert_eq!(warp(&effects), Point::new(901.0, 400.0));
}

#[test]
fn every_forced_end_takes_the_one_exit_path() {
    let g = geometry(0.5);
    let p = Point::new(321.5, 456.25);
    for why in [
        Leave::DisplayEnded,
        Leave::NotOperable,
        Leave::ViewerCollapsed,
        Leave::ViewerSwitched,
        Leave::TakeoverEnded,
        Leave::InputGrant,
        Leave::KeyboardBorrow,
        Leave::ScreenLocked,
    ] {
        let mut s = on_at(p, &g);
        assert_eq!(
            s.end(why, &g),
            vec![
                Effect::WarpTo(p),
                Effect::Reassociate,
                Effect::ShowSystemCursor,
                Effect::ClearDrawnCursor,
            ],
            "{why:?}"
        );
        assert_eq!(s, State::Off);
    }
}

#[test]
fn a_forced_end_warps_to_drawn_whatever_the_picture_became() {
    let g = geometry(0.5);
    let p = Point::new(321.5, 456.25);
    let empty = Geometry {
        picture: Rect::new(100.0, 200.0, 0.0, 0.0),
        display: DISPLAY,
    };
    let moved = Geometry {
        picture: Rect::new(1500.0, 900.0, 400.0, 250.0),
        display: DISPLAY,
    };
    for (why, after) in [
        (Leave::ViewerCollapsed, empty),
        (Leave::ViewerSwitched, moved),
        (Leave::TakeoverEnded, moved),
    ] {
        let mut s = on_at(p, &g);
        assert_eq!(warp(&s.end(why, &after)), p, "{why:?}");
    }
}

#[test]
fn off_does_nothing() {
    let g = geometry(0.5);
    let mut s = State::Off;
    assert!(s.motion(Point::new(5.0, 5.0), false, &g).is_empty());
    assert!(s.release(&g).is_empty());
    assert!(s.end(Leave::ScreenLocked, &g).is_empty());
    assert_eq!(s.display(), None);
    assert_eq!(on_at(Point::new(300.0, 400.0), &g).display(), Some(7));
}

#[test]
fn holder_follows_the_display() {
    // An ended display is a Review Display, whoever had it.
    assert_eq!(Holder::of(true, true, true), Holder::Review);
    assert_eq!(Holder::of(true, false, false), Holder::Review);
    // Made from Peek: no Agent Session.
    assert_eq!(Holder::of(false, false, false), Holder::Manual);
    assert_eq!(Holder::of(false, true, true), Holder::Takeover);
    assert_eq!(Holder::of(false, true, false), Holder::Live);
    // Hover enters every one of them but a live display.
    assert!(Holder::of(false, true, false).operable());
}
