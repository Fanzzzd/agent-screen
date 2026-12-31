//! Windows whose app hangs while it moves, and requests that wait for a move.

use super::handover::Transfer;
use super::handover_tests::{HOME, give, given_window, map, pause_once, take_back, typed};
use super::input_semantic_tests::held_display;
use super::tests::create_default_display;
use crate::win::ccd::ScreenRect;
use crate::win::windows::WindowInfo;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn a_window_that_hangs_during_take_back_is_out_of_reach_until_it_moves() {
    let (backend, core, id) = given_window();
    let choice = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    backend.state.lock().hangs_on_move = Some(choice.hwnd);
    core.transfer_window(id, Transfer::TakeBack, &choice)
        .unwrap_err();
    assert_eq!(backend.state.lock().queued_moves, [HOME]);
    assert!(core.agent_windows().unwrap().is_empty());
    assert!(core.dispatch(1, "type", &typed(id, "hi")).is_err());
    backend.state.lock().windows[0].bounds = HOME;
    backend.state.lock().unresponsive = None;
    assert_eq!(core.agent_windows().unwrap().len(), 1);
    core.end_display_from_ui(id).unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn a_window_that_hangs_while_it_is_given_goes_back() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    take_back(&core, id);
    backend.state.lock().hangs_on_move = Some(hwnd);
    give(&core, id).unwrap_err();
    let queued = backend.state.lock().queued_moves.clone();
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[1], HOME);
    for bounds in queued {
        assert!(core.agent_windows().unwrap().is_empty());
        backend.state.lock().windows[0].bounds = bounds;
    }
    assert!(core.agent_windows().unwrap().is_empty());
    {
        let mut st = backend.state.lock();
        (st.unresponsive, st.hangs_on_move) = (None, None);
    }
    give(&core, id).unwrap();
    assert_eq!(core.agent_windows().unwrap().len(), 1);
}

#[test]
fn take_back_waits_until_a_hung_app_has_taken_the_last_action() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    core.dispatch(1, "windowState", &window).unwrap();
    let (hook, _entered, release) = pause_once();
    backend.state.lock().uia_act_hook = Some(hook);
    core.dispatch(1, "elementAction", &press).unwrap();
    let choice = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    let given = choice.bounds;
    backend.state.lock().unresponsive = Some(hwnd);
    core.transfer_window(id, Transfer::TakeBack, &choice)
        .unwrap_err();
    assert_eq!(backend.state.lock().windows[0].bounds, given);
    // The app answers again and works off what it was sent.
    backend.state.lock().unresponsive = None;
    let app = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        release.send(()).unwrap();
    });
    take_back(&core, id);
    assert_eq!(backend.state.lock().uia_actions.len(), 1);
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    app.join().unwrap();
}

#[test]
fn an_agent_cannot_place_a_window_the_user_took_while_it_waited() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let place = map(json!({"displayId": id, "windowId": hwnd, "x": 0.0, "y": 0.0}));
    let held = core.placement.read();
    let agent = {
        let core = Arc::clone(&core);
        std::thread::spawn(move || core.dispatch(1, "placeWindow", &place))
    };
    std::thread::sleep(Duration::from_millis(200));
    backend.state.lock().windows[0].bounds = HOME;
    drop(held);
    assert!(agent.join().unwrap().is_err());
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn a_display_that_disappears_keeps_its_windows_until_the_move_can_start() {
    let (backend, core, id) = given_window();
    let target = core.registry.lock().displays[&id].target_id;
    backend
        .state
        .lock()
        .ccd_displays
        .retain(|d| d.target_id != target);
    let moving = core.placement.read();
    let evicting = std::thread::spawn({
        let core = Arc::clone(&core);
        let backend: Arc<dyn super::backend::HostBackend> = backend.clone();
        move || {
            super::watchdog::reconcile_displays_against_ccd(
                &backend,
                &core.registry,
                &core.queue_state,
                &core.elements,
                &core.takeover_displays,
                &core.loan_cancel,
                &core.placement,
            );
        }
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(core.registry.lock().displays.contains_key(&id));
    drop(moving);
    evicting.join().unwrap();
    assert!(core.registry.lock().displays.is_empty());
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn an_element_action_that_opens_a_dialog_leaves_the_window_to_the_user() {
    for started in [true, false] {
        let (backend, core, id) = given_window();
        let hwnd = backend.state.lock().windows[0].hwnd;
        let window = map(json!({"displayId": id, "windowId": hwnd}));
        let press =
            map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
        core.dispatch(1, "windowState", &window).unwrap();
        let (hook, entered, release) = pause_once();
        {
            let mut st = backend.state.lock();
            if started {
                st.uia_act_hook = Some(hook);
            } else {
                st.uia_find_hook = Some(hook);
            }
        }
        let reply = core.dispatch(1, "elementAction", &press);
        assert_eq!(reply.is_ok(), started);
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        take_back(&core, id);
        assert_eq!(backend.state.lock().windows[0].bounds, HOME);
        release.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(backend.state.lock().uia_actions.len(), usize::from(started));
    }
}

#[test]
fn a_text_that_was_never_written_is_not_reported_as_under_way() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    let insert = map(json!({
        "displayId": id, "windowId": hwnd, "element": 1, "action": "insert_text", "value": "more",
    }));
    core.dispatch(1, "windowState", &window).unwrap();
    // The app hangs while it is asked what the control holds.
    let (hook, entered, release) = pause_once();
    backend.state.lock().uia_find_hook = Some(hook);
    let late = core.dispatch(1, "elementAction", &insert).unwrap_err();
    assert!(late.message.contains("did not answer"), "{}", late.message);
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(backend.state.lock().uia_actions.is_empty());
}

#[test]
fn an_element_action_changes_nothing_after_its_time_ran_out() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    core.dispatch(
        1,
        "windowState",
        &map(json!({"displayId": id, "windowId": hwnd})),
    )
    .unwrap();
    let (hook, entered, release) = pause_once();
    backend.state.lock().uia_step_hook = Some(hook);
    core.dispatch(1, "elementAction", &press).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(backend.state.lock().uia_actions.is_empty());
}

#[test]
fn an_element_action_changes_nothing_after_take_back() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    core.dispatch(
        1,
        "windowState",
        &map(json!({"displayId": id, "windowId": hwnd})),
    )
    .unwrap();
    let (hook, entered, release) = pause_once();
    backend.state.lock().uia_step_hook = Some(hook);
    let acting = std::thread::spawn({
        let core = Arc::clone(&core);
        move || core.dispatch(1, "elementAction", &press)
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    take_back(&core, id);
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    release.send(()).unwrap();
    acting.join().unwrap().ok();
    assert!(backend.state.lock().uia_actions.is_empty());
}

#[test]
fn an_element_action_changes_nothing_when_the_user_takes_over_during_its_last_check() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    core.dispatch(1, "windowState", &window).unwrap();
    let (hook, entered, release) = pause_once();
    let shared = Arc::clone(&backend);
    backend.state.lock().uia_find_hook = Some(Arc::new(move || {
        shared.state.lock().inspect_hook = Some(Arc::clone(&hook));
    }));
    let acting = std::thread::spawn({
        let core = Arc::clone(&core);
        move || core.dispatch(1, "elementAction", &press)
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    core.set_takeover(id, true).unwrap();
    release.send(()).unwrap();
    let err = acting.join().unwrap().unwrap_err();
    assert!(err.message.contains("takeover"), "{err}");
    let mut state = backend.state.lock();
    assert!(state.uia_actions.is_empty());
    state.uia_find_hook = None;
}

#[test]
fn input_stops_when_the_app_moves_its_window_to_the_user() {
    let (backend, core, id) = given_window();
    let (hook, entered, release) = pause_once();
    backend.state.lock().post_hook = Some(hook);
    let typing = std::thread::spawn({
        let core = Arc::clone(&core);
        move || core.dispatch(1, "type", &typed(id, "hi"))
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    backend.state.lock().windows[0].bounds = HOME;
    release.send(()).unwrap();
    let err = typing.join().unwrap().unwrap_err();
    assert!(err.message.contains("left this display"), "{err}");
    assert!(backend.state.lock().post_texts.is_empty());
}

#[test]
fn an_element_action_that_ran_out_of_time_before_its_first_change_failed() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    core.dispatch(
        1,
        "windowState",
        &map(json!({"displayId": id, "windowId": hwnd})),
    )
    .unwrap();
    let (hook, _entered, release) = pause_once();
    // The action has passed its checks and waits for the app.
    backend.state.lock().uia_find_hook = Some(hook);
    core.dispatch(1, "elementAction", &press).unwrap_err();
    release.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(backend.state.lock().uia_actions.is_empty());
}

#[test]
fn a_press_ends_when_its_display_changes_size() {
    let (backend, core, id) = given_window();
    let (hwnd, window) = {
        let st = backend.state.lock();
        (st.windows[0].hwnd, st.windows[0].bounds)
    };
    let (target, display) = {
        let registry = core.registry.lock();
        (
            registry.displays[&id].target_id,
            registry.displays[&id].bounds,
        )
    };
    let at = map(json!({
        "displayId": id,
        "x": window.x - display.x + 20,
        "y": window.y - display.y + 20,
        "modifiers": [],
        "realInput": false,
    }));
    core.dispatch(1, "mouseDown", &at).unwrap();
    let above = hwnd + 50;
    {
        let mut st = backend.state.lock();
        for shown in &mut st.ccd_displays {
            if shown.target_id == target {
                shown.bounds.width -= 10;
            }
        }
        let mut window = st.windows[0].clone();
        window.hwnd = above;
        st.windows.insert(0, window);
    }
    core.dispatch(1, "move", &at).unwrap();
    let st = backend.state.lock();
    assert_eq!(st.cancelled_presses, [hwnd]);
    let moved: Vec<u64> = st.post_moves.iter().map(|m| m.0).collect();
    assert_eq!(moved, [above]);
}

/// Focus a field in the second of two windows, then type. Where the text went.
fn typed_after_focus(hangs: bool) -> (u64, u64, Vec<(u64, String)>) {
    let (backend, core, id) = given_window();
    let first = backend.state.lock().windows[0].hwnd;
    let second = first + 50;
    {
        let mut st = backend.state.lock();
        let mut window = st.windows[0].clone();
        window.hwnd = second;
        st.windows.push(window);
        let page = st.uia_trees[&first].clone();
        st.uia_trees.insert(second, page);
    }
    core.registry
        .lock()
        .displays
        .get_mut(&id)
        .unwrap()
        .focused_window = Some(first);
    let window = map(json!({"displayId": id, "windowId": second}));
    core.dispatch(1, "windowState", &window).unwrap();
    let (hook, _entered, release) = pause_once();
    if hangs {
        backend.state.lock().uia_act_hook = Some(hook);
    }
    let focus = map(json!({"displayId": id, "windowId": second, "element": 2, "action": "focus"}));
    let done = core.dispatch(1, "elementAction", &focus).unwrap();
    assert_eq!(done.contains_key("note"), hangs);
    core.dispatch(1, "type", &typed(id, "hi")).unwrap();
    release.send(()).ok();
    let texts = backend.state.lock().post_texts.clone();
    (first, second, texts)
}

#[test]
fn typing_follows_the_field_the_agent_focused_once_it_has_the_focus() {
    let (_, second, texts) = typed_after_focus(false);
    assert_eq!(texts, [(second, "hi".into())]);
    let (first, _, texts) = typed_after_focus(true);
    assert_eq!(texts, [(first, "hi".into())]);
}

#[test]
fn placing_a_window_lets_go_of_its_title_bar() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let held = backend.state.lock().windows[0].bounds;
    let display = core.registry.lock().displays[&id].bounds;
    let title = map(json!({
        "displayId": id, "modifiers": [], "realInput": false,
        "x": held.x - display.x + 40, "y": held.y - display.y + 5,
    }));
    core.dispatch(1, "mouseDown", &title).unwrap();
    let place = map(json!({"displayId": id, "windowId": hwnd, "x": 50, "y": 60}));
    core.dispatch(1, "placeWindow", &place).unwrap();
    assert_eq!(backend.state.lock().cancelled_presses, [hwnd]);
    assert!(core.registry.lock().displays[&id].pressed.is_none());
}

#[test]
fn a_release_never_reaches_a_window_that_got_no_press() {
    let (backend, core, id) = given_window();
    let (hwnd, held) = {
        let state = backend.state.lock();
        (state.windows[0].hwnd, state.windows[0].bounds)
    };
    let display = core.registry.lock().displays[&id].bounds;
    let at = map(json!({
        "displayId": id, "modifiers": [], "realInput": false,
        "x": held.x - display.x + 100, "y": held.y - display.y + 100,
    }));
    core.dispatch(1, "mouseDown", &at).unwrap();
    {
        let mut state = backend.state.lock();
        let mut below = state.windows[0].clone();
        below.hwnd = hwnd + 1;
        state.windows[0].bounds = ScreenRect::new(0, 0, 400, 300);
        state.windows.push(below);
    }
    core.dispatch(1, "mouseUp", &at).unwrap_err();
    core.dispatch(1, "mouseUp", &at).unwrap_err();
    let state = backend.state.lock();
    assert_eq!(state.cancelled_presses, [hwnd]);
    assert_eq!(state.post_buttons.len(), 1);
    assert_ne!(
        core.registry.lock().displays[&id].focused_window,
        Some(hwnd + 1)
    );
}

#[test]
fn a_scroll_ends_a_press_whose_window_left_the_display() {
    let (backend, core, first, at) = held_display("first");
    let second = create_default_display(&core, 8, "second")["displayId"]
        .as_u64()
        .unwrap();
    core.dispatch(9, "mouseDown", &map(at.clone())).unwrap();
    {
        let bounds = |id: u64| core.registry.lock().displays[&id].bounds;
        let (from, to) = (bounds(first), bounds(second));
        let mut state = backend.state.lock();
        let mut left = state.windows[0].clone();
        left.bounds.x += to.x - from.x;
        left.bounds.y += to.y - from.y;
        state.windows[0].hwnd += 1;
        state.windows.push(left);
    }
    core.dispatch(9, "scroll", &map(at)).unwrap();
    assert!(core.registry.lock().displays[&first].pressed.is_none());
    let state = backend.state.lock();
    assert_eq!(state.scrolls_held, [None]);
    assert_eq!(state.cancelled_presses.len(), 1);
}

#[test]
fn a_window_the_app_moved_answers_only_its_newest_press() {
    let (backend, core, first, at) = held_display("first");
    let second = create_default_display(&core, 8, "second")["displayId"]
        .as_u64()
        .unwrap();
    core.dispatch(9, "mouseDown", &map(at.clone())).unwrap();
    {
        let bounds = |id: u64| core.registry.lock().displays[&id].bounds;
        let (from, to) = (bounds(first), bounds(second));
        let mut state = backend.state.lock();
        let window = &mut state.windows[0].bounds;
        window.x += to.x - from.x;
        window.y += to.y - from.y;
    }
    let mut there = at.clone();
    there["displayId"] = json!(second);
    core.dispatch(8, "mouseDown", &map(there.clone())).unwrap();
    assert_eq!(backend.state.lock().cancelled_presses.len(), 1);

    core.dispatch(9, "mouseUp", &map(at)).unwrap_err();
    assert_eq!(backend.state.lock().cancelled_presses.len(), 1);
    core.dispatch(8, "mouseUp", &map(there)).unwrap();
    let state = backend.state.lock();
    let downs: Vec<bool> = state.post_buttons.iter().map(|b| b.4).collect();
    assert_eq!(downs, [true, true, false]);
}

#[test]
fn takeover_does_not_wait_for_a_slow_release_but_the_next_press_does() {
    let (backend, core, id, at) = held_display("slow");
    core.dispatch(9, "mouseDown", &map(at.clone())).unwrap();
    backend.state.lock().cancel_takes = Duration::from_millis(300);
    core.set_takeover(id, true).unwrap();
    assert!(backend.state.lock().cancelled_presses.is_empty());
    core.set_takeover(id, false).unwrap();
    core.dispatch(9, "mouseDown", &map(at.clone())).unwrap();
    assert_eq!(backend.state.lock().cancelled_presses.len(), 1);
    core.dispatch(9, "mouseUp", &map(at)).unwrap();
    assert_eq!(backend.state.lock().cancelled_presses.len(), 1);
}

#[test]
fn a_window_the_user_moves_during_a_slow_release_stays_with_them() {
    let (backend, core, id) = given_window();
    let (hwnd, held) = {
        let state = backend.state.lock();
        (state.windows[0].hwnd, state.windows[0].bounds)
    };
    let display = core.registry.lock().displays[&id].bounds;
    let title = map(json!({
        "displayId": id, "modifiers": [], "realInput": false,
        "x": held.x - display.x + 40, "y": held.y - display.y + 5,
    }));
    core.dispatch(1, "mouseDown", &title).unwrap();
    backend.state.lock().cancel_takes = Duration::from_millis(500);
    let place = map(json!({"displayId": id, "windowId": hwnd, "x": 50, "y": 60}));
    let placing = {
        let core = Arc::clone(&core);
        std::thread::spawn(move || core.dispatch(1, "placeWindow", &place))
    };
    while core.registry.lock().displays[&id].pressed.is_some() {
        std::thread::sleep(Duration::from_millis(1));
    }
    backend.state.lock().windows[0].bounds = HOME;
    assert_eq!(placing.join().unwrap().unwrap_err().code, "forbidden");
    let state = backend.state.lock();
    assert_eq!(state.windows[0].bounds, HOME);
    assert_eq!(state.cancelled_presses, [hwnd]);
}

#[test]
fn typing_stops_when_the_window_is_hidden_or_minimized() {
    for hide in [
        |w: &mut WindowInfo| w.visible = false,
        |w: &mut WindowInfo| w.minimized = true,
        |w: &mut WindowInfo| w.cloaked = true,
    ] {
        let (backend, core, id) = given_window();
        let shared = Arc::clone(&backend);
        backend.state.lock().char_hook = Some(Arc::new(move || {
            let mut state = shared.state.lock();
            if state.post_chars == "ab" {
                hide(&mut state.windows[0]);
            }
        }));
        let err = core.dispatch(1, "type", &typed(id, "abcd")).unwrap_err();
        assert!(err.message.contains("was hidden"), "{err}");
        let mut state = backend.state.lock();
        assert_eq!(state.post_chars, "ab");
        state.char_hook = None;
    }
}

#[test]
fn a_window_stays_until_a_late_element_click_has_let_go() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    core.dispatch(1, "windowState", &window).unwrap();
    let (hook, entered, release) = pause_once();
    {
        let mut st = backend.state.lock();
        st.uia_act_hook = Some(hook);
        st.uia_clicks = true;
    }
    core.dispatch(1, "elementAction", &press).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    std::thread::scope(|scope| {
        let back = scope.spawn(|| take_back(&core, id));
        std::thread::sleep(Duration::from_millis(900));
        assert_ne!(backend.state.lock().windows[0].bounds, HOME);
        release.send(()).unwrap();
        back.join().unwrap();
    });
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn an_element_click_that_let_go_and_hangs_later_does_not_keep_the_window() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    core.dispatch(1, "windowState", &window).unwrap();
    let (hook, entered, release) = pause_once();
    {
        let mut st = backend.state.lock();
        st.uia_step_hook = Some(hook);
        st.uia_clicks = true;
    }
    core.dispatch(1, "elementAction", &press).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            take_back(&core, id);
            done.send(()).unwrap();
        });
        let returned = ended.recv_timeout(Duration::from_secs(3));
        release.send(()).unwrap();
        returned.unwrap();
    });
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn a_window_is_not_placed_while_a_late_element_click_holds_its_button() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    let place = map(json!({"displayId": id, "windowId": hwnd, "x": 10, "y": 20}));
    core.dispatch(1, "windowState", &window).unwrap();
    let (hook, entered, release) = pause_once();
    {
        let mut st = backend.state.lock();
        st.uia_act_hook = Some(hook);
        st.uia_clicks = true;
    }
    core.dispatch(1, "elementAction", &press).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let before = backend.state.lock().windows[0].bounds;
    let refused = core.dispatch(1, "placeWindow", &place).unwrap_err();
    assert!(refused.message.contains("a button is held"), "{refused}");
    assert_eq!(backend.state.lock().windows[0].bounds, before);
    release.send(()).unwrap();
    let start = Instant::now();
    while core.elements.lock().holds_button(backend.as_ref(), hwnd)
        && start.elapsed() < Duration::from_secs(5)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    core.dispatch(1, "placeWindow", &place).unwrap();
}

#[test]
fn the_next_press_waits_until_a_late_element_click_has_let_go() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let click = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    let press = {
        let at = backend.state.lock().windows[0].bounds;
        let display = core.registry.lock().displays[&id].bounds;
        let (x, y) = (at.x - display.x + 20, at.y - display.y + 20);
        map(json!({"displayId": id, "x": x, "y": y, "modifiers": [], "realInput": false}))
    };
    core.dispatch(1, "windowState", &window).unwrap();
    let (hook, entered, release) = pause_once();
    {
        let mut st = backend.state.lock();
        st.uia_act_hook = Some(hook);
        st.uia_clicks = true;
    }
    core.dispatch(1, "elementAction", &click).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    std::thread::scope(|scope| {
        let pressing = scope.spawn(|| core.dispatch(1, "mouseDown", &press));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!pressing.is_finished());
        assert!(backend.state.lock().post_buttons.is_empty());
        release.send(()).unwrap();
        pressing.join().unwrap().unwrap();
    });
    assert_eq!(backend.state.lock().post_buttons.len(), 1);
}

#[test]
fn a_late_element_click_counts_for_the_window_its_control_moved_to() {
    for asks in ["take back", "place", "press"] {
        let (backend, core, id) = given_window();
        let (hwnd, from) = {
            let mut st = backend.state.lock();
            let mut other = st.windows[0].clone();
            let hwnd = other.hwnd;
            other.hwnd += 1;
            let page = st.uia_trees[&hwnd].clone();
            st.uia_trees.insert(other.hwnd, page);
            let from = other.hwnd;
            st.windows.push(other);
            (hwnd, from)
        };
        let click =
            map(json!({"displayId": id, "windowId": from, "element": 1, "action": "press"}));
        let window = map(json!({"displayId": id, "windowId": from}));
        core.dispatch(1, "windowState", &window).unwrap();
        let (hook, entered, release) = pause_once();
        {
            let mut st = backend.state.lock();
            st.uia_act_hook = Some(hook);
            st.uia_clicks = true;
            st.held_in = Some(hwnd);
        }
        core.dispatch(1, "elementAction", &click).unwrap();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        if asks == "place" {
            let place = map(json!({"displayId": id, "windowId": hwnd, "x": 10, "y": 20}));
            let refused = core.dispatch(1, "placeWindow", &place).unwrap_err();
            assert!(refused.message.contains("a button is held"), "{refused}");
            release.send(()).unwrap();
            continue;
        }
        std::thread::scope(|scope| {
            let waits = scope.spawn(|| match asks {
                "press" => core.make_way(id, hwnd).unwrap(),
                _ => take_back(&core, id),
            });
            std::thread::sleep(Duration::from_millis(900));
            assert!(!waits.is_finished(), "{asks}");
            release.send(()).unwrap();
            waits.join().unwrap();
        });
    }
}

#[test]
fn take_back_completes_when_a_uia_provider_hangs_after_press_admission() {
    for after_post in [false, true] {
        let (backend, core, id) = given_window();
        let (hwnd, other) = {
            let mut st = backend.state.lock();
            let hwnd = st.windows[0].hwnd;
            st.uia_trees.get_mut(&hwnd).unwrap().children[0].control_type = 50007;
            let mut second = st.windows[0].clone();
            second.hwnd = hwnd + 1;
            let page = st.uia_trees[&hwnd].clone();
            st.uia_trees.insert(second.hwnd, page);
            let other = second.hwnd;
            st.windows.push(second);
            (hwnd, other)
        };
        let press =
            map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
        let other_win = map(json!({"displayId": id, "windowId": other}));
        core.dispatch(
            1,
            "windowState",
            &map(json!({"displayId": id, "windowId": hwnd})),
        )
        .unwrap();
        core.dispatch(1, "windowState", &other_win).unwrap();
        let edit_other = |value: &str| {
            core.dispatch(
                1,
                "elementAction",
                &map(json!({"displayId": id, "windowId": other, "element": 3, "action": "set_value", "value": value})),
            )
        };
        let (hook, entered, release) = pause_once();
        {
            let mut st = backend.state.lock();
            st.uia_clicks = true;
            *(if after_post {
                &mut st.uia_act_hook
            } else {
                &mut st.uia_granted_hook
            }) = Some(hook);
        }
        let pressing = std::thread::spawn({
            let core = Arc::clone(&core);
            move || core.dispatch(1, "elementAction", &press)
        });
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let choice = core
            .transfer_candidates(id, Transfer::TakeBack)
            .unwrap()
            .into_iter()
            .find(|c| c.hwnd == hwnd)
            .unwrap();
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                core.transfer_window(id, Transfer::TakeBack, &choice)
                    .unwrap();
                done.send(()).unwrap();
            });
            if ended.recv_timeout(Duration::from_secs(5)).is_err() {
                release.send(()).unwrap();
                panic!("take_back hung (after_post={after_post})");
            }
        });
        // Check another window's delivery state while the hung worker is still blocked.
        if after_post {
            assert_eq!(edit_other("before").unwrap_err().code, "stale_element");
            core.dispatch(1, "windowState", &other_win).unwrap();
            edit_other("fresh").unwrap();
        } else {
            edit_other("still-valid").unwrap();
        }
        release.send(()).unwrap();
        if after_post {
            pressing.join().unwrap().unwrap();
            assert!(backend.state.lock().cancelled_presses.contains(&hwnd));
        } else {
            pressing.join().unwrap().unwrap_err();
            let st = backend.state.lock();
            assert!(!st.uia_actions.iter().any(|(w, ..)| *w == hwnd));
            assert!(st.holding.is_empty());
        }
        // Waking the abandoned worker must not count its delivery a second time.
        edit_other("after-wake").unwrap();
        assert_eq!(backend.state.lock().windows[0].bounds, HOME);
        assert!(!core.elements.lock().holds_button(backend.as_ref(), hwnd));
    }
}
