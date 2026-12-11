mod refusal_tests {
    #[test]
    fn an_unpiped_page_has_no_promise_of_existing_login_or_a_new_drag_capability() {
        let message = super::super::refused_message("Dia");
        assert!(message.contains("does not keep the user's existing login session"));
        assert!(message.contains("keep this window and call request_help"));
        assert!(message.contains("will not add a pipe to this window"));
        assert!(message.contains("won't press the user's own mouse button"));
    }
}

mod drag_tests {
    use super::super::{Drag, DragWire};
    use serde_json::{Value, json};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Records every call a drag makes, and fails the ones named.
    struct Wire {
        log: Rc<RefCell<Vec<String>>>,
        fail: Vec<&'static str>,
        started: RefCell<Option<Value>>,
    }

    impl Wire {
        fn call(&self, step: &str) -> Result<(), String> {
            self.log.borrow_mut().push(step.to_string());
            if self.fail.contains(&step) {
                Err(format!("{step} failed"))
            } else {
                Ok(())
            }
        }
    }

    impl DragWire for Wire {
        fn mouse(&self, kind: &str, _: (f64, f64), _: i64, _: i64) -> Result<(), String> {
            self.call(kind)
        }
        fn drag_event(&self, kind: &str, _: (f64, f64), _: i64, _: &Value) -> Result<(), String> {
            self.call(kind)
        }
        fn intercept_drags(&self, enabled: bool) -> Result<(), String> {
            self.call(if enabled {
                "interceptOn"
            } else {
                "interceptOff"
            })
        }
        fn take_intercepted(&self) -> Option<Value> {
            self.started.borrow_mut().take()
        }
        fn forget_intercepted(&self) {}
    }

    fn wire(fail: &[&'static str], started: bool) -> (Wire, Rc<RefCell<Vec<String>>>) {
        let log = Rc::new(RefCell::new(Vec::new()));
        let wire = Wire {
            log: log.clone(),
            fail: fail.to_vec(),
            started: RefCell::new(started.then(|| json!({ "items": [] }))),
        };
        (wire, log)
    }

    fn steps(log: &Rc<RefCell<Vec<String>>>) -> Vec<String> {
        log.borrow().clone()
    }

    const AT: (f64, f64) = (1.0, 2.0);

    fn pressed(fail: &[&'static str], started: bool) -> (Drag<Wire>, Rc<RefCell<Vec<String>>>) {
        let (wire, log) = wire(fail, started);
        let drag = Drag::begin(wire, AT, 0).expect("the press");
        log.borrow_mut().clear();
        (drag, log)
    }

    #[test]
    fn a_press_that_fails_lets_go_and_stops_intercepting() {
        let (w, log) = wire(&["mousePressed"], false);
        let err = Drag::begin(w, AT, 0).err();
        assert_eq!(err.as_deref(), Some("mousePressed failed"));
        assert_eq!(
            steps(&log),
            [
                "interceptOn",
                "mousePressed",
                "mouseReleased",
                "interceptOff"
            ]
        );
    }

    #[test]
    fn a_press_whose_interception_fails_turns_it_off_and_sends_no_press() {
        let (w, log) = wire(&["interceptOn"], false);
        assert!(Drag::begin(w, AT, 0).is_err());
        assert_eq!(steps(&log), ["interceptOn", "interceptOff"]);
    }

    #[test]
    fn a_drag_event_failing_on_the_last_move_is_cancelled_and_released() {
        let (drag, log) = pressed(&["dragEnter"], true);
        assert_eq!(drag.release(AT).err().as_deref(), Some("dragEnter failed"));
        assert_eq!(
            steps(&log),
            ["dragEnter", "dragCancel", "mouseReleased", "interceptOff"]
        );
    }

    #[test]
    fn a_failed_drag_over_still_cancels_releases_and_stops_intercepting() {
        let (drag, log) = pressed(&["dragOver"], true);
        assert_eq!(drag.release(AT).err().as_deref(), Some("dragOver failed"));
        assert_eq!(
            steps(&log),
            [
                "dragEnter",
                "dragOver",
                "dragCancel",
                "mouseReleased",
                "interceptOff"
            ]
        );
    }

    #[test]
    fn a_failed_drop_still_cancels_releases_and_stops_intercepting() {
        let (drag, log) = pressed(&["drop"], true);
        assert_eq!(drag.release(AT).err().as_deref(), Some("drop failed"));
        assert_eq!(
            steps(&log),
            [
                "dragEnter",
                "dragOver",
                "drop",
                "dragCancel",
                "mouseReleased",
                "interceptOff"
            ]
        );
    }

    #[test]
    fn a_failed_release_reports_it_and_still_stops_intercepting() {
        let (drag, log) = pressed(&["mouseReleased"], false);
        assert_eq!(
            drag.release(AT).err().as_deref(),
            Some("mouseReleased failed")
        );
        assert_eq!(steps(&log), ["mouseReleased", "interceptOff"]);
    }

    #[test]
    fn a_drop_reports_the_first_error_when_the_release_fails_too() {
        let (drag, log) = pressed(&["drop", "mouseReleased"], true);
        assert_eq!(drag.release(AT).err().as_deref(), Some("drop failed"));
        assert_eq!(steps(&log).last().map(String::as_str), Some("interceptOff"));
    }

    #[test]
    fn a_normal_release_drops_once_and_the_drop_of_the_drag_adds_nothing() {
        let (drag, log) = pressed(&[], true);
        assert!(drag.release(AT).is_ok());
        assert_eq!(
            steps(&log),
            [
                "dragEnter",
                "dragOver",
                "drop",
                "mouseReleased",
                "interceptOff"
            ]
        );
    }

    #[test]
    fn a_release_without_an_html5_drag_is_one_release() {
        let (drag, log) = pressed(&[], false);
        assert!(drag.release(AT).is_ok());
        assert_eq!(steps(&log), ["mouseReleased", "interceptOff"]);
    }

    #[test]
    fn a_failed_drag_enter_on_a_move_is_still_cancelled() {
        let (mut drag, log) = pressed(&["dragEnter"], true);
        assert_eq!(drag.move_to(AT).err().as_deref(), Some("dragEnter failed"));
        drag.cancel();
        assert_eq!(
            steps(&log),
            [
                "mouseMoved",
                "dragEnter",
                "dragCancel",
                "mouseReleased",
                "interceptOff"
            ]
        );
    }

    #[test]
    fn a_failed_drag_enter_on_a_move_is_cancelled_when_the_drag_is_dropped() {
        let (mut drag, log) = pressed(&["dragEnter"], true);
        assert!(drag.move_to(AT).is_err());
        drop(drag);
        assert_eq!(
            steps(&log),
            [
                "mouseMoved",
                "dragEnter",
                "dragCancel",
                "mouseReleased",
                "interceptOff"
            ]
        );
    }

    #[test]
    fn a_failed_move_then_a_drop_lets_go_once() {
        let (mut drag, log) = pressed(&["mouseMoved"], false);
        assert!(drag.move_to(AT).is_err());
        drop(drag);
        assert_eq!(steps(&log), ["mouseMoved", "mouseReleased", "interceptOff"]);
    }

    #[test]
    fn a_cancel_cancels_the_page_drag_and_the_drop_after_it_adds_nothing() {
        let (mut drag, log) = pressed(&[], true);
        drag.move_to(AT).expect("the move");
        drag.cancel();
        assert_eq!(
            steps(&log),
            [
                "mouseMoved",
                "dragEnter",
                "dragCancel",
                "mouseReleased",
                "interceptOff"
            ]
        );
    }

    #[test]
    fn a_cancel_with_every_step_failing_still_tries_each_once() {
        let (mut drag, log) = pressed(&["dragCancel", "mouseReleased", "interceptOff"], true);
        drag.move_to(AT).expect("the move");
        log.borrow_mut().clear();
        drag.cancel();
        assert_eq!(steps(&log), ["dragCancel", "mouseReleased", "interceptOff"]);
    }

    #[test]
    fn a_drag_dropped_mid_flight_lets_go() {
        let (mut drag, log) = pressed(&[], false);
        drag.move_to(AT).expect("the move");
        drop(drag);
        assert_eq!(steps(&log), ["mouseMoved", "mouseReleased", "interceptOff"]);
    }

    #[test]
    fn a_failed_move_with_queued_interception_cancels_the_drag_on_cleanup() {
        let (mut drag, log) = pressed(&["mouseMoved"], true);
        assert_eq!(drag.move_to(AT).err().as_deref(), Some("mouseMoved failed"));
        drop(drag);
        assert_eq!(
            steps(&log),
            ["mouseMoved", "dragCancel", "mouseReleased", "interceptOff"]
        );
    }

    #[test]
    fn release_surfaces_error_when_disabling_drag_interception_fails() {
        let (drag, log) = pressed(&["interceptOff"], false);
        assert_eq!(
            drag.release(AT).err().as_deref(),
            Some("interceptOff failed")
        );
        assert_eq!(steps(&log), ["mouseReleased", "interceptOff"]);
    }
}
