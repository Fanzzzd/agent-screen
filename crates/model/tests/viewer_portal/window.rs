use super::*;
use WindowHit::{Control, Sheet, Title, Unclassified};

fn press(p: &mut ViewerPortal, frame: Rect, hit: WindowHit) -> WindowPress {
    let at = p.target().unwrap();
    p.send(down(0, at, 10));
    p.press_window(frame, hit).unwrap()
}

fn move_by(p: &mut ViewerPortal, dx: f64) -> Point {
    let from = p.target().unwrap();
    routed(p.send(device(Drag(0), from, (dx, 0.), 20))).0
}

#[test]
fn stale_title_and_frame_do_not_touch_a_second_live_press() {
    let (mut p, _) = visit(geom(), CENTER, 0);
    let old = press(&mut p, AGENT_BOUNDS, Unclassified);
    let at = move_by(&mut p, 12.);
    p.send(up(0, at, 25));
    assert!(old.released(&p));
    let escaped = AGENT_BOUNDS.offset(12., 0.);
    assert_eq!(
        old.repair(&p, escaped, AGENT_BOUNDS, at),
        Some(AGENT_BOUNDS)
    );
    assert_eq!(old.repair(&p, AGENT_BOUNDS, AGENT_BOUNDS, at), None);
    let resized = Rect {
        height: 752.,
        ..escaped
    };
    assert_eq!(old.repair(&p, resized, AGENT_BOUNDS, at), None);
    let current = press(&mut p, AGENT_BOUNDS, Unclassified);
    assert_ne!(old, current);
    assert!(!old.released(&p));
    assert_eq!(old.repair(&p, escaped, AGENT_BOUNDS, at), None);
    assert_eq!(move_by(&mut p, 12.), at);
    p.window_hit(old, Sheet);
    p.window_frame(old, None, true);
    assert_eq!(p.window_press(), Some(current));
    assert_eq!(move_by(&mut p, 4.), at);
    p.window_hit(current, Control);
    p.window_hit(old, Title);
    p.window_frame(old, Some(AGENT_BOUNDS.offset(12., 0.)), true);
    assert_eq!(move_by(&mut p, 1.), (at.0 + 34., at.1));
    assert_eq!(p.surrogate(), Some((CENTER.0 + 17., CENTER.1)));
}

#[test]
fn unchanged_frame_releases_the_first_guard_but_can_still_confirm_a_custom_title() {
    for live in [
        Some(AGENT_BOUNDS),
        Some(Rect {
            width: 600.,
            ..AGENT_BOUNDS
        }),
        None,
    ] {
        let (mut p, _) = visit(geom(), CENTER, 0);
        let press = press(&mut p, AGENT_BOUNDS, Unclassified);
        p.window_hit(press, Unclassified);
        let at = p.target().unwrap();
        assert_eq!(move_by(&mut p, 12.), at);
        assert!(press.sampling(&p, false));
        p.window_frame(press, live, false);
        assert_eq!(p.window_press().is_some(), live == Some(AGENT_BOUNDS));
        assert!(!press.sampling(&p, false));
        assert_eq!(move_by(&mut p, 1.), (at.0 + 26., at.1));
        p.window_frame(press, Some(AGENT_BOUNDS.offset(12., 0.)), true);
        if live == Some(AGENT_BOUNDS) {
            assert_eq!(move_by(&mut p, 1.), at);
        } else {
            assert_eq!(move_by(&mut p, 1.), (at.0 + 28., at.1));
        }
    }
}

#[test]
fn sheet_cancels_title_and_controls_keep_their_first_drag() {
    for hit in [Sheet, Control] {
        let (mut p, _) = visit(geom(), CENTER, 0);
        let at = p.target().unwrap();
        p.send(down(0, at, 5));
        assert!(p.press_window(AGENT_BOUNDS, hit).is_none());
        assert!(
            p.press_window(Rect::new(at.0, at.1, 200., 80.), Title)
                .is_none()
        );
        assert_eq!(move_by(&mut p, 4.), (at.0 + 8., at.1));
    }
    let (mut p, _) = visit(geom(), CENTER, 0);
    let press = press(&mut p, AGENT_BOUNDS, Unclassified);
    let at = move_by(&mut p, 10.);
    p.window_hit(press, Title);
    p.window_hit(press, Control);
    assert_eq!(move_by(&mut p, 4.), at);
    p.window_hit(press, Sheet);
    assert_eq!(move_by(&mut p, 1.), (at.0 + 30., at.1));
}

#[test]
fn release_check_survives_immediate_exit_but_not_a_new_press_or_preemption() {
    for next_button in [Some(0), Some(1), None] {
        let (mut p, _) = visit(geom(), CENTER, 0);
        let id = press(&mut p, AGENT_BOUNDS, Title);
        let at = move_by(&mut p, 4.);
        p.send(up(0, at, 30));
        p.force_exit(USERS);
        p.send(mv((0., 0.), (0., 0.), 40));
        assert!(id.released(&p));
        if let Some(button) = next_button {
            p.send(down(button, CENTER, 45));
        } else {
            p.cancel_window_press();
        }
        assert!(!id.released(&p));
    }
}
