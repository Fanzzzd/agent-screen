use super::*;
use crate::mac::passthrough::{Blocker, Guard, guard_sample, tap};
use objc2_core_graphics::CGScrollEventUnit;

#[test]
fn moving_into_the_drawn_menu_returns_the_next_press_to_the_viewer() {
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    let g = s.geometry().expect("picture");
    let start = Point::new(300.0, g.picture.y + 2.0);
    hover_in(&mut os, &mut s, start).expect("hover");
    let at = Point::new(start.x, start.y - 3.0);
    let moved = mouse(CGEventType::MouseMoved, (at.x, at.y));
    CGEvent::set_double_value_field(Some(&moved), CGEventField::MouseEventDeltaY, -3.0);
    let now = Instant::now();
    let effects = on_event(&mut os, &mut s, CGEventType::MouseMoved, &moved, &g, now);
    super::super::effects::apply(&mut os, &mut s, &effects, Some(&moved), now);
    assert!(!s.state.is_on());
    assert!(has(&os, "warp 300,231"));
    let down = mouse(CGEventType::LeftMouseDown, (at.x, at.y));
    for holder in [Holder::Live, Holder::Takeover] {
        s.viewer.publish(s.state, [(D, holder)].into());
        assert_eq!(
            try_enter(
                &mut os,
                &mut s,
                &entry(Some(Input::Press), at),
                CGEventType::LeftMouseDown,
                &down,
                now
            ),
            None
        );
    }
    assert!(os.delivered_stopped.is_empty() && os.main_queue.is_empty());
}

#[test]
fn the_obstruction_snapshot_decides_entry_after_the_viewer_moves() {
    for input in [None, Some(Input::Press), Some(Input::Scroll)] {
        let mut s = shared_with(Holder::Takeover);
        let mut os = Fake::default();
        let at = Point::new(300.0, 400.0);
        let mut candidate = entry(input, at);
        candidate.frame.x += 300.0;
        let (kind, event) = match input {
            None => (
                CGEventType::MouseMoved,
                mouse(CGEventType::MouseMoved, (at.x, at.y)),
            ),
            Some(Input::Press) => (
                CGEventType::LeftMouseDown,
                mouse(CGEventType::LeftMouseDown, (at.x, at.y)),
            ),
            Some(Input::Scroll) => (CGEventType::ScrollWheel, scroll(2, 1)),
        };
        assert_eq!(
            try_enter(&mut os, &mut s, &candidate, kind, &event, Instant::now()),
            None
        );
        assert_eq!(
            s.viewer.picture().expect("new frame").frame,
            candidate.frame
        );
        assert!(!s.state.is_on() && os.log.is_empty());
    }
}

#[test]
fn a_new_picture_in_the_same_window_invalidates_the_lookup() {
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    let at = Point::new(300.0, 400.0);
    let old = entry(Some(Input::Press), at);
    let mut next = old.picture;
    next.display += 1;
    s.viewer
        .publish(s.state, [(next.display, Holder::Review)].into());
    s.viewer.paint(s.state, Some(next), false, bounds);
    let down = mouse(CGEventType::LeftMouseDown, (at.x, at.y));
    assert_eq!(
        try_enter(
            &mut os,
            &mut s,
            &old,
            CGEventType::LeftMouseDown,
            &down,
            Instant::now()
        ),
        None
    );
    assert_eq!(s.viewer.picture(), Some(next));
    assert!(os.log.is_empty());
}

#[test]
fn a_modal_ends_hover_and_blocks_the_exposed_picture_until_close() {
    let mut s = shared_with(Holder::Takeover);
    let mut os = Fake::default();
    let at = Point::new(300.0, 400.0);
    hover_in(&mut os, &mut s, at).expect("hover");
    let old = entry(Some(Input::Press), at);
    s.set_blocker(&mut os, Blocker::Modal, true);
    assert!(!s.state.is_on() && has(&os, "warp 300,400"));
    os.log.clear();
    s.set_blocker(&mut os, Blocker::GiveMenu, true);
    s.set_blocker(&mut os, Blocker::GiveMenu, false);
    let down = mouse(CGEventType::LeftMouseDown, (at.x, at.y));
    assert_eq!(
        try_enter(
            &mut os,
            &mut s,
            &old,
            CGEventType::LeftMouseDown,
            &down,
            Instant::now()
        ),
        None
    );
    assert_eq!(hover_in(&mut os, &mut s, at), None);
    assert!(os.log.is_empty() && os.delivered_stopped.is_empty());
    s.set_blocker(&mut os, Blocker::Modal, false);
    hover_in(&mut os, &mut s, at).expect("hover after close");
}

pub(super) fn scroll(phase: i64, dy: i32) -> CFRetained<CGEvent> {
    let event = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, dy, 0, 0)
        .expect("unposted scroll");
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::ScrollWheelEventScrollPhase,
        phase,
    );
    event
}

#[test]
fn resting_fingers_never_take_over_a_live_display() {
    let mut os = Fake::default();
    let mut s = shared_with(Holder::Live);
    let at = Point::new(300.0, 400.0);
    let enter = entry(Some(Input::Scroll), at);
    for (phase, delta) in [(128, 1), (128, 0), (1, 0), (2, 0), (4, 0), (8, 0)] {
        assert_eq!(
            try_enter(
                &mut os,
                &mut s,
                &enter,
                CGEventType::ScrollWheel,
                &scroll(phase, delta),
                Instant::now()
            ),
            None
        );
        assert!(!s.state.is_on() && os.main_queue.is_empty() && os.log.is_empty());
    }
    assert!(tap::scroll_moves(&scroll(2, 1)));
}

#[test]
fn a_card_or_menu_appearing_after_hover_returns_input_to_the_visible_point() {
    for why in ["a window covers it", "a menu is open"] {
        let mut s = shared_with(Holder::Review);
        let mut os = Fake::default();
        hover_in(&mut os, &mut s, Point::new(300.0, 400.0)).expect("entered");
        let old = s.viewer.picture().expect("picture");
        os.log.clear();
        tap::check_target(&mut os, &mut s, old, Err(why));
        assert!(!s.state.is_on());
        assert!(has(&os, "warp 300,400"));
        assert!(os.delivered_stopped.is_empty());
        assert!(s.pressed.is_none());
    }
}

#[test]
fn only_a_sample_from_before_leave_on_the_departed_display_is_stale() {
    let sampled = Instant::now();
    let left = sampled + Duration::from_millis(1);
    let fresh = left + Duration::from_millis(1);
    let mut s = shared_with(Holder::Takeover);
    s.last_leave = Some((left, D, Point::new(100.0, 200.0)));
    let classify = |at, time| guard_sample(&s, at, time);
    assert!(matches!(
        classify((3100.0, 80.0), sampled),
        Some(Guard::Left(_))
    ));
    assert!(classify((3100.0, 80.0), fresh).is_none());
    assert!(classify((140.0, 90.0), fresh).is_none());
    // Crossing straight onto a different hidden display goes through the guard.
    for time in [sampled, fresh] {
        assert!(classify((4700.0, 80.0), time).is_none());
    }
}
