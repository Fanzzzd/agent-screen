mod refusal_tests {
    #[test]
    fn an_unpiped_page_has_no_promise_of_existing_login_or_a_new_drag_capability() {
        let message = super::super::refused_message("Dia");
        for expected in [
            "does not keep the user's existing login session",
            "keep this window and call request_help",
            "will not add a pipe to this window",
            "won't press the user's own mouse button",
        ] {
            assert!(
                message.contains(expected),
                "{expected} missing in {message}"
            );
        }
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
        expected_move: ((f64, f64), i64, i64),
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
        fn mouse(
            &self,
            kind: &str,
            at: (f64, f64),
            modifiers: i64,
            buttons: i64,
        ) -> Result<(), String> {
            if kind == "mouseMoved" {
                assert_eq!((at, modifiers, buttons), self.expected_move);
            }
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
            expected_move: (AT, 0, 1),
        };
        (wire, log)
    }

    fn steps(log: &Rc<RefCell<Vec<String>>>) -> Vec<String> {
        log.borrow().clone()
    }

    const AT: (f64, f64) = (1.0, 2.0);

    #[test]
    fn hover_sends_only_a_move_with_modifiers_and_no_buttons() {
        let (mut wire, log) = wire(&[], false);
        wire.expected_move = (AT, 12, 0);
        wire.hover(AT, 12).unwrap();
        assert_eq!(steps(&log), ["mouseMoved"]);
    }

    fn pressed(fail: &[&'static str], started: bool) -> (Drag<Wire>, Rc<RefCell<Vec<String>>>) {
        let (wire, log) = wire(fail, started);
        let drag = Drag::begin(wire, AT, 0).expect("the press");
        log.borrow_mut().clear();
        (drag, log)
    }

    fn assert_begin(fail: &'static str, want: &[&str]) {
        let (w, log) = wire(&[fail], false);
        assert_eq!(Drag::begin(w, AT, 0).err(), Some(format!("{fail} failed")));
        assert_eq!(steps(&log), want);
    }

    fn assert_release(fail: Option<&'static str>, started: bool, want: &[&str]) {
        let fails = match &fail {
            Some(step) => std::slice::from_ref(step),
            None => &[],
        };
        let (drag, log) = pressed(fails, started);
        assert_eq!(drag.release(AT).err(), fail.map(|s| format!("{s} failed")));
        assert_eq!(steps(&log), want);
    }

    #[derive(Clone, Copy)]
    enum End {
        Cancel,
        Drop,
    }

    fn assert_move(fail: Option<&'static str>, started: bool, end: End, want: &[&str]) {
        let fails = match &fail {
            Some(step) => std::slice::from_ref(step),
            None => &[],
        };
        let (mut drag, log) = pressed(fails, started);
        assert_eq!(drag.move_to(AT).err(), fail.map(|s| format!("{s} failed")));
        match end {
            End::Cancel => drag.cancel(),
            End::Drop => drop(drag),
        }
        assert_eq!(steps(&log), want);
    }

    #[test]
    fn a_press_that_fails_lets_go_and_stops_intercepting() {
        assert_begin(
            "mousePressed",
            &[
                "interceptOn",
                "mousePressed",
                "mouseReleased",
                "interceptOff",
            ],
        );
    }

    #[test]
    fn a_press_whose_interception_fails_turns_it_off_and_sends_no_press() {
        assert_begin("interceptOn", &["interceptOn", "interceptOff"]);
    }

    #[test]
    fn a_drag_event_failing_on_the_last_move_is_cancelled_and_released() {
        let want = &["dragEnter", "dragCancel", "mouseReleased", "interceptOff"];
        assert_release(Some("dragEnter"), true, want);
    }

    #[test]
    fn a_failed_drag_over_still_cancels_releases_and_stops_intercepting() {
        let want = &[
            "dragEnter",
            "dragOver",
            "dragCancel",
            "mouseReleased",
            "interceptOff",
        ];
        assert_release(Some("dragOver"), true, want);
    }

    #[test]
    fn a_failed_drop_still_cancels_releases_and_stops_intercepting() {
        let want = &[
            "dragEnter",
            "dragOver",
            "drop",
            "dragCancel",
            "mouseReleased",
            "interceptOff",
        ];
        assert_release(Some("drop"), true, want);
    }

    #[test]
    fn a_failed_release_reports_it_and_still_stops_intercepting() {
        assert_release(
            Some("mouseReleased"),
            false,
            &["mouseReleased", "interceptOff"],
        );
    }

    #[test]
    fn a_drop_reports_the_first_error_when_the_release_fails_too() {
        let (drag, log) = pressed(&["drop", "mouseReleased"], true);
        assert_eq!(drag.release(AT).err().as_deref(), Some("drop failed"));
        assert_eq!(steps(&log).last().map(String::as_str), Some("interceptOff"));
    }

    #[test]
    fn a_normal_release_drops_once_and_the_drop_of_the_drag_adds_nothing() {
        let want = &[
            "dragEnter",
            "dragOver",
            "drop",
            "mouseReleased",
            "interceptOff",
        ];
        assert_release(None, true, want);
    }

    #[test]
    fn a_release_without_an_html5_drag_is_one_release() {
        assert_release(None, false, &["mouseReleased", "interceptOff"]);
    }

    #[test]
    fn a_failed_drag_enter_on_a_move_is_still_cancelled() {
        let want = &[
            "mouseMoved",
            "dragEnter",
            "dragCancel",
            "mouseReleased",
            "interceptOff",
        ];
        assert_move(Some("dragEnter"), true, End::Cancel, want);
    }

    #[test]
    fn a_failed_drag_enter_on_a_move_is_cancelled_when_the_drag_is_dropped() {
        let want = &[
            "mouseMoved",
            "dragEnter",
            "dragCancel",
            "mouseReleased",
            "interceptOff",
        ];
        assert_move(Some("dragEnter"), true, End::Drop, want);
    }

    #[test]
    fn a_failed_move_then_a_drop_lets_go_once() {
        assert_move(
            Some("mouseMoved"),
            false,
            End::Drop,
            &["mouseMoved", "mouseReleased", "interceptOff"],
        );
    }

    #[test]
    fn a_cancel_cancels_the_page_drag_and_the_drop_after_it_adds_nothing() {
        let want = &[
            "mouseMoved",
            "dragEnter",
            "dragCancel",
            "mouseReleased",
            "interceptOff",
        ];
        assert_move(None, true, End::Cancel, want);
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
        assert_move(
            None,
            false,
            End::Drop,
            &["mouseMoved", "mouseReleased", "interceptOff"],
        );
    }

    #[test]
    fn a_failed_move_with_queued_interception_cancels_the_drag_on_cleanup() {
        let want = &["mouseMoved", "dragCancel", "mouseReleased", "interceptOff"];
        assert_move(Some("mouseMoved"), true, End::Drop, want);
    }

    #[test]
    fn release_surfaces_error_when_disabling_drag_interception_fails() {
        assert_release(
            Some("interceptOff"),
            false,
            &["mouseReleased", "interceptOff"],
        );
    }
}

mod pipe_tests {
    use super::super::channel::ends;
    use parking_lot::Mutex;
    use std::fs::File;
    use std::io::{PipeReader, Read as _, Write as _};
    use std::os::fd::OwnedFd;
    use std::time::Duration;

    fn pipe() -> (PipeReader, Mutex<File>, File) {
        let (far, writer) = std::io::pipe().unwrap();
        let reader = far.try_clone().unwrap();
        (
            far,
            Mutex::new(OwnedFd::from(writer).into()),
            OwnedFd::from(reader).into(),
        )
    }

    #[test]
    fn a_browser_that_stopped_reading_holds_up_neither_the_restart_nor_the_others() {
        const MORE_THAN_A_PIPE_HOLDS: usize = 1 << 20;
        let (mut far, stuck, stuck_reader) = pipe();
        let (_far, healthy, healthy_reader) = pipe();
        let pipes = [(&stuck, &stuck_reader), (&healthy, &healthy_reader)];
        let kept = |wait| {
            ends(&pipes, wait)
                .iter()
                .map(Option::is_some)
                .collect::<Vec<_>>()
        };
        std::thread::scope(|scope| {
            let writes = scope.spawn(|| stuck.lock().write_all(&vec![1; MORE_THAN_A_PIPE_HOLDS]));
            far.read_exact(&mut [0]).unwrap();
            assert_eq!(kept(Duration::from_millis(20)), [false, true]);
            // The other one is in the middle of a message, and gets there.
            let busy = healthy.lock();
            let waits = scope.spawn(|| kept(Duration::from_secs(2)));
            std::thread::sleep(Duration::from_millis(20));
            drop(busy);
            assert_eq!(waits.join().unwrap(), [false, true]);
            far.read_exact(&mut vec![0; MORE_THAN_A_PIPE_HOLDS - 1])
                .unwrap();
            writes.join().unwrap().unwrap();
        });
        assert_eq!(kept(Duration::from_secs(20)), [true, true]);
    }

    #[test]
    fn a_live_pipe_alone_finds_the_agents_browser_on_its_own_profile() {
        use super::super::{channel::attach, is_piped_agents, mark_agents, piped_agents};
        // No process has this pid, so no process list can name it.
        const NO_PROCESS: i32 = i32::MAX - 1;
        let profile = std::path::Path::new("/tmp/agents profile");
        let argument = format!("--user-data-dir={}", profile.display());
        let (_far, writer, _) = pipe();
        let (browser, answers) = {
            let (far, near) = std::io::pipe().unwrap();
            (near, File::from(OwnedFd::from(far)))
        };
        // An ended browser of another profile had the pid.
        mark_agents(NO_PROCESS, "--user-data-dir=/tmp/ended");
        attach(NO_PROCESS, writer.into_inner(), answers, 1).unwrap();
        assert!(!is_piped_agents(NO_PROCESS));
        mark_agents(NO_PROCESS, &argument);
        assert!(is_piped_agents(NO_PROCESS));
        assert_eq!(piped_agents(profile), Some((NO_PROCESS, vec![argument])));
        assert_eq!(piped_agents(std::path::Path::new("/tmp/agents")), None);
        drop(browser);
        let closed = (0..1000).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            piped_agents(profile).is_none()
        });
        assert!(closed, "an ended browser is still found");
    }
}
