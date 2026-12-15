use super::*;
use crate::mac::passthrough::{Guard, GuardView, guard_sample, tap};
use objc2_core_graphics::CGScrollEventUnit;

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
        let old = s.picture.expect("picture");
        os.log.clear();
        tap::check_target(&mut os, &mut s, old, &Err(why.into()));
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
    let view = GuardView {
        on: None,
        last_leave: Some((left, D, Point::new(100.0, 200.0))),
    };
    let classify = |at, time| guard_sample(view, at, time, bounds);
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
