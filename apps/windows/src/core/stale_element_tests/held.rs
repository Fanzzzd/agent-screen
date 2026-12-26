//! What a held button, and a click on a control that UI Automation cannot press in the
//! background, do to the numbers.

use super::*;
use crate::core::backend::HostBackend;
use crate::core::watchdog::reconcile_displays_against_ccd;
use std::time::Instant;

impl Desk {
    fn id(&self) -> u64 {
        u64::try_from(self.display).unwrap()
    }

    fn cancelled(&self) -> Vec<u64> {
        self.core.settle_releases();
        self.backend.state.lock().cancelled_presses.clone()
    }

    /// Press the button, then read both windows, so only what follows can retire a number.
    fn press_and_read(&self) {
        self.call("mouseDown", self.field()).unwrap();
        self.read(FRONT);
        self.read(BEHIND);
    }
}

#[test]
fn a_release_that_fails_still_retires_the_numbers() {
    for failure in [Failure::BeforeFirstEvent, Failure::PartWay] {
        let desk = Desk::open();
        desk.press_and_read();
        desk.fail(Some(failure));
        desk.call("mouseUp", desk.field()).unwrap_err();
        desk.fail(None);
        // The app was told to let go of the button, whether or not the release went out.
        assert_eq!(desk.cancelled(), [FRONT], "{failure:?}");
        refused(desk.type_in(FRONT));
        refused(desk.type_in(BEHIND));
    }
}

#[test]
fn a_move_retires_the_numbers_only_while_it_drags() {
    let desk = Desk::open();
    desk.read(FRONT);
    desk.call("move", desk.field()).unwrap();
    desk.type_in(FRONT).unwrap();

    desk.press_and_read();
    desk.call("move", desk.field()).unwrap();
    refused(desk.type_in(FRONT));
    refused(desk.type_in(BEHIND));
}

#[test]
fn a_press_that_makes_way_retires_the_numbers() {
    let desk = Desk::open();
    desk.press_and_read();
    desk.act(FRONT, FIELD, "click").unwrap_err();
    assert_eq!(desk.cancelled(), [FRONT]);
    assert_eq!(desk.clicks(), 0);
    refused(desk.type_in(BEHIND));
    desk.read(FRONT);
    desk.act(FRONT, FIELD, "click").unwrap();
}

#[test]
fn a_takeover_during_a_held_press_lets_go_and_retires_the_numbers() {
    let desk = Desk::open();
    desk.press_and_read();
    desk.core.set_takeover(desk.id(), true).unwrap();
    assert_eq!(desk.cancelled(), [FRONT]);
    for method in ["move", "mouseUp"] {
        let why = desk.call(method, desk.field()).unwrap_err();
        assert_eq!(why.code, "forbidden", "{method}: {why}");
    }
    desk.core.set_takeover(desk.id(), false).unwrap();
    refused(desk.type_in(FRONT));
    refused(desk.type_in(BEHIND));
    let why = desk.call("mouseUp", desk.field()).unwrap_err();
    assert_eq!(why.code, "not_found", "{why}");
    let state = desk.backend.state.lock();
    assert!(state.post_moves.is_empty());
    assert!(state.post_buttons.iter().all(|button| button.4));
}

/// The gate may have let a window move start whose thread has yet to run.
#[test]
fn a_takeover_stops_the_moves_of_input_that_is_under_way() {
    let desk = Desk::open();
    desk.read(FRONT);
    let stopped = || desk.backend.state.lock().stopped_moves.clone();
    let (hook, began, go) = hold_up_once();
    desk.backend.state.lock().post_hook = Some(hook);
    let input = {
        let desk = desk.clone();
        std::thread::spawn(move || desk.call("move", desk.field()))
    };
    began.recv_timeout(WAIT).unwrap();
    desk.core.set_takeover(desk.id(), true).unwrap();
    assert_eq!(stopped(), [FRONT]);
    go.send(()).unwrap();
    input.join().unwrap().unwrap_err();
    // Nothing is under way any more.
    desk.brief_takeover();
    assert_eq!(stopped(), [FRONT]);
}

/// Input keeps the lock that ending a display waits for, so its moves have to be stopped before.
#[test]
fn a_display_that_ends_first_stops_the_moves_of_input_that_is_under_way() {
    type End = fn(&Desk);
    let ends: [(&str, End); 3] = [
        ("disconnect", |desk| desk.core.release_connection(1)),
        ("close", |desk| {
            desk.core.end_display_from_ui(desk.id()).unwrap();
        }),
        ("disappear", |desk| {
            let backend = &desk.backend;
            backend.state.lock().ccd_displays.retain(|d| d.primary);
            let backend: Arc<dyn HostBackend> = backend.clone();
            let core = &desk.core;
            reconcile_displays_against_ccd(
                &backend,
                &core.registry,
                &core.queue_state,
                &core.elements,
                &core.takeover_displays,
                &core.loan_cancel,
                &core.placement,
            );
        }),
    ];
    for (name, end) in ends {
        let desk = Desk::open();
        desk.read(FRONT);
        let (hook, began, go) = hold_up_once();
        desk.backend.state.lock().post_hook = Some(hook);
        std::thread::scope(|scope| {
            let input = scope.spawn(|| desk.call("move", desk.field()));
            began.recv_timeout(WAIT).unwrap();
            let ending = scope.spawn(|| end(&desk));
            let by = Instant::now() + WAIT / 2;
            while desk.backend.state.lock().stopped_moves.is_empty() && Instant::now() < by {
                std::thread::yield_now();
            }
            let stopped = desk.backend.state.lock().stopped_moves.clone();
            let ended = ending.is_finished();
            go.send(()).unwrap();
            input.join().unwrap().ok();
            ending.join().unwrap();
            assert_eq!(stopped, [FRONT], "{name}");
            assert!(!ended, "{name} waits for the input");
        });
        assert!(desk.core.registry.lock().displays.is_empty(), "{name}");
    }
}

/// Input borrows the core, so the test itself records some that is still under way.
#[test]
fn quitting_stops_the_moves_before_it_lets_go_and_removes_the_display() {
    let desk = Desk::open();
    desk.press_and_read();
    let under_way = (desk.id(), FRONT);
    desk.core.registry.lock().posting.push(under_way);
    let Desk { backend, core, .. } = Arc::into_inner(desk).unwrap();
    assert!(backend.state.lock().ending.is_empty());
    drop(Arc::into_inner(core).unwrap());
    let state = backend.state.lock();
    assert_eq!(state.stopped_moves, [FRONT]);
    assert_eq!(state.ending, ["stop moves", "let go", "remove display"]);
}

/// The app takes its time over posted input, and a user who came and left in that time may have
/// changed what is there.
#[test]
fn a_takeover_stops_posted_input_though_the_user_already_handed_back() {
    let desk = Desk::open();
    for (method, params) in navigating(&desk) {
        if params["realInput"] == true || !params["modifiers"][0].is_null() || method == "holdKey" {
            continue;
        }
        desk.read(FRONT);
        let (hook, began, go) = hold_up_once();
        desk.backend.state.lock().post_hook = Some(hook);
        let input = {
            let (desk, params) = (desk.clone(), params.clone());
            std::thread::spawn(move || desk.call(method, params))
        };
        began.recv_timeout(WAIT).unwrap();
        desk.brief_takeover();
        go.send(()).unwrap();
        let why = input.join().unwrap().unwrap_err();
        assert_eq!(why.code, "forbidden", "{method} {params}: {why}");
    }
    let state = desk.backend.state.lock();
    assert!(state.post_clicks.is_empty() && state.post_buttons.is_empty());
    assert!(state.post_drags.is_empty() && state.post_keys.is_empty());
    assert_eq!(state.post_chars, "");
}

#[test]
fn a_takeover_between_two_steps_ends_an_element_action() {
    // The control is still held down, or the action has another change to make.
    for (clicks, handed_back) in [(true, false), (true, true), (false, false), (false, true)] {
        let desk = Desk::open();
        desk.button(true);
        desk.read(FRONT);
        desk.read(BEHIND);
        let (hook, began, go) = hold_up_once();
        {
            let mut state = desk.backend.state.lock();
            state.uia_clicks = clicks;
            if clicks {
                state.uia_act_hook = Some(hook);
            } else {
                state.uia_step_hook = Some(hook);
            }
        }
        let press = {
            let desk = desk.clone();
            std::thread::spawn(move || desk.act(FRONT, SUBMIT, "press"))
        };
        began.recv_timeout(WAIT).unwrap();
        desk.core.set_takeover(desk.id(), true).unwrap();
        if handed_back {
            desk.core.set_takeover(desk.id(), false).unwrap();
        }
        go.send(()).unwrap();
        let why = press.join().unwrap().unwrap_err();
        let code = if handed_back {
            "stale_element"
        } else {
            "forbidden"
        };
        assert_eq!(why.code, code, "clicks: {clicks}: {why}");
        assert_eq!(desk.actions(), 0);
        let let_go: &[u64] = if clicks { &[FRONT] } else { &[] };
        assert_eq!(desk.cancelled(), let_go);
    }
}

#[test]
fn an_element_action_stopped_after_its_first_step_retires_the_numbers() {
    for clicks in [true, false] {
        let desk = Desk::open();
        desk.read(FRONT);
        desk.read(BEHIND);
        let backend = Arc::downgrade(&desk.backend);
        let hide: Hook = Arc::new(move || {
            let backend = backend.upgrade().unwrap();
            backend.state.lock().windows[0].visible = false;
        });
        {
            let mut state = desk.backend.state.lock();
            state.uia_clicks = clicks;
            if clicks {
                state.uia_act_hook = Some(hide);
            } else {
                state.uia_step_hook = Some(hide);
            }
        }
        refused(desk.act(FRONT, SUBMIT, "press"));
        assert_eq!(desk.actions(), 0, "clicks: {clicks}");
        refused(desk.type_in(BEHIND));
    }
}

#[test]
fn a_stale_number_never_presses_a_classic_control() {
    let desk = Desk::open();
    // A named button, whose number outlives most input.
    desk.button(true);
    desk.backend.state.lock().uia_clicks = true;
    desk.read(FRONT);
    // The row the agent saw shows something else by the time the action finds it.
    let (began, go) = desk.hold_find();
    let press = {
        let desk = desk.clone();
        std::thread::spawn(move || desk.act(FRONT, SUBMIT, "press"))
    };
    began.recv_timeout(WAIT).unwrap();
    let rename = |to: &str| {
        let mut state = desk.backend.state.lock();
        state.uia_trees.get_mut(&FRONT).unwrap().children[SUBMIT - 1].name = to.into();
    };
    rename("Delete all");
    go.send(()).unwrap();
    refused(press.join().unwrap());
    assert_eq!((desk.actions(), desk.clicks()), (0, 0));
    assert!(desk.backend.state.lock().holding.is_empty());

    rename("Submit");
    desk.read(FRONT);
    desk.act(FRONT, SUBMIT, "press").unwrap();
    assert_eq!(desk.actions(), 1);
}

#[test]
fn a_control_that_renames_itself_when_pressed_still_gets_its_release() {
    let desk = Desk::open();
    desk.backend.state.lock().uia_clicks = true;
    desk.read(FRONT);
    desk.read(BEHIND);
    let backend = Arc::downgrade(&desk.backend);
    desk.backend.state.lock().uia_act_hook = Some(Arc::new(move || {
        let backend = backend.upgrade().unwrap();
        let mut state = backend.state.lock();
        state.uia_trees.get_mut(&FRONT).unwrap().children[SUBMIT - 1].name = "Stop".into();
    }));
    desk.act(FRONT, SUBMIT, "press").unwrap();
    assert_eq!(desk.actions(), 1);
    assert_eq!(desk.cancelled(), [0; 0]);
    refused(desk.type_in(BEHIND));
}
