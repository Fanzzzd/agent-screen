//! User window moves against concurrent agent requests, failed teardown and window states.

use super::WindowsCore;
use super::handover::Transfer;
use super::semantic_mock::SemanticMockBackend;
use crate::win::ccd::ScreenRect;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

pub(super) const HOME: ScreenRect = ScreenRect {
    x: 40,
    y: 50,
    width: 900,
    height: 500,
};

pub(super) fn map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("expected object"),
    }
}

pub(super) fn typed(id: u64, text: &str) -> Map<String, Value> {
    map(json!({"displayId": id, "text": text, "viaInputMethod": false}))
}

pub(super) fn given_window() -> (Arc<SemanticMockBackend>, Arc<WindowsCore>, u64) {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = Arc::new(WindowsCore::with_backend(backend.clone()));
    let created = core
        .dispatch(
            1,
            "createDisplay",
            &map(json!({"client": "codex", "sessionKey": "s", "title": "t", "width": 1280, "height": 720, "new": false})),
        )
        .unwrap();
    let id = created["displayId"].as_u64().unwrap();
    backend.state.lock().windows[0].bounds = HOME;
    let choice = core
        .transfer_candidates(id, Transfer::Give)
        .unwrap()
        .remove(0);
    core.transfer_window(id, Transfer::Give, &choice).unwrap();
    assert_ne!(backend.state.lock().windows[0].bounds, HOME);
    (backend, core, id)
}

/// A hook that reports its first call and blocks it until the test releases it.
pub(super) fn pause_once() -> (
    Arc<dyn Fn() + Send + Sync>,
    Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (entered_tx, entered) = channel();
    let (release, release_rx) = channel::<()>();
    let gate = Mutex::new(release_rx);
    let used = AtomicBool::new(false);
    let hook = move || {
        if !used.swap(true, Ordering::SeqCst) {
            entered_tx.send(()).unwrap();
            gate.lock().recv().unwrap();
        }
    };
    (Arc::new(hook), entered, release)
}

#[test]
fn take_back_waits_for_input_already_on_its_way_to_the_window() {
    let (backend, core, id) = given_window();
    let choice = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    let (hook, entered, release) = pause_once();
    backend.state.lock().post_hook = Some(hook);
    let typing = std::thread::spawn({
        let core = Arc::clone(&core);
        move || core.dispatch(1, "type", &typed(id, "hi"))
    });
    entered
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| {
            panic!(
                "typing never reached the window: {:?}",
                backend.state.lock().post_texts
            )
        });
    let (moved_tx, moved) = channel();
    let taking = std::thread::spawn({
        let core = Arc::clone(&core);
        move || {
            let result = core.transfer_window(id, Transfer::TakeBack, &choice);
            moved_tx.send(()).unwrap();
            result
        }
    });
    assert!(moved.recv_timeout(Duration::from_millis(200)).is_err());
    assert_ne!(backend.state.lock().windows[0].bounds, HOME);
    release.send(()).unwrap();
    typing.join().unwrap().unwrap();
    taking.join().unwrap().unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    let late = core.dispatch(1, "type", &typed(id, "late")).unwrap_err();
    assert_ne!(late.code, "invalid", "{late}");
    assert_eq!(backend.state.lock().post_texts.len(), 1);
}

#[test]
fn placement_request_from_before_a_failed_close_cannot_move_the_returned_window() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let (hook, entered, release) = pause_once();
    backend.state.lock().list_windows_hook = Some(hook);
    let placing = std::thread::spawn({
        let core = Arc::clone(&core);
        move || {
            let params = map(json!({"displayId": id, "windowId": hwnd, "x": 5, "y": 5}));
            core.dispatch(1, "placeWindow", &params)
        }
    });
    entered.recv().unwrap();
    backend.state.lock().fail_remove = true;
    assert!(core.end_display_from_ui(id).is_err());
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    release.send(()).unwrap();
    assert_eq!(placing.join().unwrap().unwrap_err().code, "forbidden");
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn a_client_without_displays_can_leave_during_a_placement() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let (hook, entered, release) = pause_once();
    backend.state.lock().list_windows_hook = Some(hook);
    let placing = std::thread::spawn({
        let core = Arc::clone(&core);
        move || {
            let params = map(json!({"displayId": id, "windowId": hwnd, "x": 5, "y": 5}));
            core.dispatch(1, "placeWindow", &params)
        }
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    core.release_connection(2);
    release.send(()).unwrap();
    placing.join().unwrap().unwrap();
}

#[test]
fn closing_a_display_returns_minimized_hidden_and_cloaked_windows() {
    for state in ["minimized", "hidden", "cloaked"] {
        let (backend, core, id) = given_window();
        {
            let window = &mut backend.state.lock().windows[0];
            window.minimized = state == "minimized";
            window.visible = state != "hidden";
            window.cloaked = state == "cloaked";
        }
        core.end_display_from_ui(id).unwrap();
        let window = backend.state.lock().windows[0].clone();
        assert_eq!(window.bounds, HOME, "{state}");
        assert_eq!(window.minimized, state == "minimized");
        assert_eq!(window.visible, state != "hidden");
        assert_eq!(window.cloaked, state == "cloaked");
    }
}

#[test]
fn a_window_that_does_not_respond_stays_and_can_be_taken_back_later() {
    let (backend, core, id) = given_window();
    let choice = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    backend.state.lock().unresponsive = Some(choice.hwnd);
    assert!(
        core.transfer_window(id, Transfer::TakeBack, &choice)
            .is_err()
    );
    assert_eq!(backend.state.lock().windows[0].bounds, choice.bounds);
    backend.state.lock().unresponsive = None;
    core.transfer_window(id, Transfer::TakeBack, &choice)
        .unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn a_window_that_ignores_its_return_keeps_the_display_open() {
    let (backend, core, id) = given_window();
    let given = backend.state.lock().windows[0].bounds;
    let hwnd = backend.state.lock().windows[0].hwnd;
    backend.state.lock().reject_placement = Some(hwnd);
    assert!(core.end_display_from_ui(id).is_err());
    assert_eq!(backend.state.lock().windows[0].bounds, given);
    backend.state.lock().reject_placement = None;
    core.end_display_from_ui(id).unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
}

#[test]
fn an_unresponsive_window_does_not_keep_the_display_open() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    backend.state.lock().unresponsive = Some(hwnd);
    core.end_display_from_ui(id).unwrap();
}

fn second_display(core: &WindowsCore) -> (u64, ScreenRect) {
    let id = core
        .dispatch(
            1,
            "createDisplay",
            &map(json!({"client": "codex", "sessionKey": "s2", "title": "t", "width": 1280, "height": 720, "new": true})),
        )
        .unwrap()["displayId"]
        .as_u64()
        .unwrap();
    let bounds = core.registry.lock().displays[&id].bounds;
    let inside = ScreenRect::new(bounds.x + 10, bounds.y + 10, 400, 300);
    (id, inside)
}

pub(super) fn give(core: &WindowsCore, id: u64) -> Result<(), super::CoreError> {
    let choice = core
        .transfer_candidates(id, Transfer::Give)
        .unwrap()
        .remove(0);
    core.transfer_window(id, Transfer::Give, &choice)
}

/// `other` keeps the window given to it when `id`, which held it before, closes.
fn assert_only_owner(backend: &SemanticMockBackend, core: &WindowsCore, id: u64, other: u64) {
    assert!(core.registry.lock().displays[&id].handovers.is_empty());
    give(core, other).unwrap();
    let given = backend.state.lock().windows[0].bounds;
    core.end_display_from_ui(id).unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, given);
}

#[test]
fn a_window_whose_give_was_undone_belongs_to_the_next_display() {
    let (backend, core, id) = given_window();
    let (other, _) = second_display(&core);
    backend.state.lock().windows[0].bounds = HOME;
    let hwnd = backend.state.lock().windows[0].hwnd;
    backend.state.lock().reject_placement = Some(hwnd);
    assert!(give(&core, id).is_err());
    backend.state.lock().reject_placement = None;
    assert_only_owner(&backend, &core, id, other);
}

#[test]
fn a_window_returned_before_a_failed_close_belongs_to_the_next_display() {
    let (backend, core, id) = given_window();
    let (other, _) = second_display(&core);
    backend.state.lock().fail_remove = true;
    assert!(core.end_display_from_ui(id).is_err());
    backend.state.lock().fail_remove = false;
    assert_only_owner(&backend, &core, id, other);
}

#[test]
fn a_window_that_left_its_display_belongs_to_the_next_display() {
    let (backend, core, id) = given_window();
    let (other, _) = second_display(&core);
    backend.state.lock().windows[0].bounds = HOME;
    give(&core, other).unwrap();
    let given = backend.state.lock().windows[0].bounds;
    core.end_display_from_ui(id).unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, given);
}

#[test]
fn disconnect_and_quit_return_a_window_from_a_sibling_display() {
    for quit in [false, true] {
        let (backend, core, _) = given_window();
        let (_, inside) = second_display(&core);
        backend.state.lock().windows[0].bounds = inside;
        if quit {
            drop(core);
        } else {
            core.release_connection(1);
        }
        assert_eq!(backend.state.lock().windows[0].bounds, HOME, "quit: {quit}");
    }
}

#[test]
fn a_window_returned_to_another_agent_display_keeps_the_display_open() {
    let (backend, core, id) = given_window();
    let (_, elsewhere) = second_display(&core);
    for stray in [elsewhere, ScreenRect::new(-30_000, -30_000, 400, 300)] {
        backend.state.lock().redirect_placement = Some(stray);
        assert!(core.end_display_from_ui(id).is_err());
    }
    assert!(core.registry.lock().displays.contains_key(&id));
}

struct Interrupted {
    answer: Result<Map<String, Value>, super::CoreError>,
    reads: usize,
    backend: Arc<SemanticMockBackend>,
    core: Arc<WindowsCore>,
    id: u64,
}

/// Pause an agent's window read while `during` moves the window, then return its answer
/// and how often the window was read.
fn read_during(during: impl FnOnce(&WindowsCore, u64)) -> Interrupted {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let (pause, entered, release) = pause_once();
    let reads = Arc::new(AtomicUsize::new(0));
    backend.state.lock().read_tree_hook = Some(Arc::new({
        let reads = Arc::clone(&reads);
        move || {
            reads.fetch_add(1, Ordering::SeqCst);
            pause();
        }
    }));
    let reading = std::thread::spawn({
        let core = Arc::clone(&core);
        move || {
            let params = map(json!({"displayId": id, "windowId": hwnd}));
            core.dispatch(1, "windowState", &params)
        }
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    during(&core, id);
    release.send(()).unwrap();
    let answer = reading.join().unwrap();
    Interrupted {
        answer,
        reads: reads.load(Ordering::SeqCst),
        backend,
        core,
        id,
    }
}

pub(super) fn take_back(core: &WindowsCore, id: u64) {
    let choice = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    core.transfer_window(id, Transfer::TakeBack, &choice)
        .unwrap();
}

#[test]
fn reading_a_window_ends_when_the_user_takes_it_back() {
    let Interrupted {
        answer,
        backend,
        core,
        id,
        ..
    } = read_during(take_back);
    assert_eq!(answer.unwrap_err().code, "not_found");
    let hwnd = backend.state.lock().windows[0].hwnd;
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    assert!(core.dispatch(1, "elementAction", &press).is_err());
    assert!(backend.state.lock().uia_actions.is_empty());
}

#[test]
fn a_window_that_was_with_the_user_meanwhile_is_read_again() {
    let Interrupted { answer, reads, .. } = read_during(|core, id| {
        take_back(core, id);
        give(core, id).unwrap();
    });
    answer.unwrap();
    assert_eq!(reads, 2);
}

#[test]
fn a_display_that_is_gone_or_mirrored_can_be_closed() {
    for gone in [true, false] {
        for closed in [true, false] {
            let (backend, core, id) = given_window();
            {
                let mut st = backend.state.lock();
                if closed {
                    st.windows.clear();
                } else {
                    st.windows[0].bounds = HOME;
                }
                if gone {
                    st.ccd_displays.retain(|d| d.primary);
                } else {
                    let user = st.ccd_displays[0].clone();
                    st.ccd_displays[1].bounds = user.bounds;
                    st.ccd_displays[1].source_id = user.source_id;
                }
            }
            core.end_display_from_ui(id)
                .unwrap_or_else(|e| panic!("gone {gone}, closed {closed}: {e}"));
            assert!(core.registry.lock().displays.is_empty());
        }
    }
}

#[test]
fn a_failed_close_ends_the_element_numbers_from_before_it() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    core.dispatch(1, "windowState", &window).unwrap();
    backend.state.lock().fail_remove = true;
    assert!(core.end_display_from_ui(id).is_err());
    give(&core, id).unwrap();
    assert!(core.dispatch(1, "elementAction", &press).is_err());
    core.dispatch(1, "windowState", &window).unwrap();
    core.dispatch(1, "elementAction", &press).unwrap();
}

#[test]
fn a_display_that_disappears_returns_its_window_from_a_sibling() {
    let (backend, core, id) = given_window();
    let (other, inside) = second_display(&core);
    {
        let target = core.registry.lock().displays[&id].target_id;
        let mut st = backend.state.lock();
        st.windows[0].bounds = inside;
        st.ccd_displays.retain(|d| d.target_id != target);
    }
    let dyn_backend: Arc<dyn super::backend::HostBackend> = backend.clone();
    super::watchdog::reconcile_displays_against_ccd(
        &dyn_backend,
        &core.registry,
        &core.queue_state,
        &core.elements,
        &core.takeover_displays,
        &core.loan_cancel,
        &core.placement,
    );
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    let displays: Vec<u64> = core.registry.lock().displays.keys().copied().collect();
    assert_eq!(displays, [other]);
}

#[test]
fn take_back_from_a_sibling_display_returns_the_window_to_its_place() {
    let (backend, core, id) = given_window();
    let (other, inside) = second_display(&core);
    backend.state.lock().windows[0].bounds = inside;
    take_back(&core, other);
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    assert!(core.registry.lock().displays[&id].handovers.is_empty());
}

#[test]
fn a_window_returned_from_a_sibling_ends_its_element_numbers_there() {
    let (backend, core, id) = given_window();
    let (other, inside) = second_display(&core);
    let hwnd = backend.state.lock().windows[0].hwnd;
    backend.state.lock().windows[0].bounds = inside;
    let window = map(json!({"displayId": other, "windowId": hwnd}));
    let press = map(json!({"displayId": other, "windowId": hwnd, "element": 1, "action": "press"}));
    core.dispatch(1, "windowState", &window).unwrap();
    core.end_display_from_ui(id).unwrap();
    give(&core, other).unwrap();
    assert!(core.dispatch(1, "elementAction", &press).is_err());
    core.dispatch(1, "windowState", &window).unwrap();
    core.dispatch(1, "elementAction", &press).unwrap();
}

fn click_with_ctrl(id: u64, bounds: ScreenRect, display: ScreenRect) -> Map<String, Value> {
    map(json!({
        "displayId": id,
        "x": bounds.x - display.x + 50,
        "y": bounds.y - display.y + 50,
        "button": "left",
        "count": 1,
        "modifiers": ["ctrl"],
        "realInput": true,
    }))
}

#[test]
fn a_return_from_a_sibling_withdraws_the_input_waiting_there() {
    for manual in [true, false] {
        let (backend, core, id) = given_window();
        let (other, inside) = second_display(&core);
        backend.state.lock().windows[0].bounds = inside;
        let display = core.registry.lock().displays[&other].bounds;
        let click = click_with_ctrl(other, inside, display);
        let err = core.dispatch(1, "click", &click).unwrap_err();
        assert_eq!(err.code, "input_pending");
        assert_eq!(core.ui_snapshot().queue.pending.len(), 1);
        if manual {
            // The user moves it to the first display and takes it back there.
            let first = core.registry.lock().displays[&id].bounds;
            backend.state.lock().windows[0].bounds =
                ScreenRect::new(first.x + 10, first.y + 10, 400, 300);
            take_back(&core, id);
        } else {
            core.end_display_from_ui(id).unwrap();
        }
        assert!(core.ui_snapshot().queue.pending.is_empty(), "{manual}");
    }
}

#[test]
fn a_window_that_returns_once_it_responds_is_out_of_reach_until_then() {
    let (backend, core, id) = given_window();
    let (other, inside) = second_display(&core);
    let hwnd = {
        let mut st = backend.state.lock();
        st.windows[0].bounds = inside;
        st.unresponsive = Some(st.windows[0].hwnd);
        st.windows[0].hwnd
    };
    core.end_display_from_ui(id).unwrap();
    let list = map(json!({"displayId": other}));
    let seen = || {
        let reply = core.dispatch(1, "listWindows", &list).unwrap();
        reply["windows"].as_array().unwrap().len()
    };
    assert_eq!(seen(), 0);
    assert!(core.dispatch(1, "type", &typed(other, "hi")).is_err());
    let window = map(json!({"displayId": other, "windowId": hwnd}));
    assert!(core.dispatch(1, "windowState", &window).is_err());
    // The move lands; the user may hand the window over again.
    backend.state.lock().windows[0].bounds = HOME;
    backend.state.lock().unresponsive = None;
    give(&core, other).unwrap();
    assert_eq!(seen(), 1);
}

#[test]
fn real_input_never_lands_on_a_window_that_is_on_its_way_back() {
    for whole in [true, false] {
        let (backend, core, id) = given_window();
        let (other, inside) = second_display(&core);
        // Whole on the display, or with its center past the left edge.
        let at = if whole {
            inside
        } else {
            ScreenRect::new(inside.x - 300, inside.y, 400, 300)
        };
        let display = core.registry.lock().displays[&other].bounds;
        {
            let mut st = backend.state.lock();
            st.windows[0].bounds = at;
            st.unresponsive = Some(st.windows[0].hwnd);
            // Another window of the display lies below and beside it.
            let mut below = st.windows[0].clone();
            below.hwnd += 1;
            below.bounds = ScreenRect::new(inside.x, inside.y, 800, 300);
            st.windows.push(below);
        }
        core.end_display_from_ui(id).unwrap();
        let click = click_with_ctrl(other, inside, display);
        let drag = map(json!({
            "displayId": other,
            "fromX": inside.x - display.x + 600,
            "fromY": inside.y - display.y + 50,
            "toX": inside.x - display.x + 50,
            "toY": inside.y - display.y + 50,
            "modifiers": [],
            "realInput": true,
        }));
        for (method, params) in [("click", &click), ("drag", &drag)] {
            let err = core.dispatch(1, method, params).unwrap_err();
            assert_eq!(err.code, "forbidden", "{method}: {err}");
        }
        assert!(core.ui_snapshot().queue.pending.is_empty());
    }
}

fn renew(node: &mut crate::win::uia::UiaNode) {
    node.runtime_id.push(7);
    node.children.iter_mut().for_each(renew);
}

#[test]
fn an_element_number_never_moves_to_another_control() {
    let (backend, core, id) = given_window();
    let hwnd = backend.state.lock().windows[0].hwnd;
    let window = map(json!({"displayId": id, "windowId": hwnd}));
    let press = map(json!({"displayId": id, "windowId": hwnd, "element": 1, "action": "press"}));
    for failed_close in [false, true] {
        core.dispatch(1, "windowState", &window).unwrap();
        if failed_close {
            backend.state.lock().fail_remove = true;
            assert!(core.end_display_from_ui(id).is_err());
        } else {
            take_back(&core, id);
        }
        // The user opens another page, whose controls are new.
        let mut page = backend.state.lock().uia_trees[&hwnd].clone();
        renew(&mut page);
        backend.state.lock().uia_trees.insert(hwnd, page);
        give(&core, id).unwrap();
        core.dispatch(1, "windowState", &window).unwrap();
        assert!(core.dispatch(1, "elementAction", &press).is_err());
    }
}

#[test]
fn take_back_accepts_a_window_whose_title_changed_since_the_list_opened() {
    let (backend, core, id) = given_window();
    let choice = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    backend.state.lock().windows[0].title = "Copying, 41%".into();
    core.transfer_window(id, Transfer::TakeBack, &choice)
        .unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    backend.state.lock().windows[0].pid += 1;
    assert!(
        core.transfer_window(id, Transfer::TakeBack, &choice)
            .is_err()
    );
}

#[test]
fn take_back_finds_a_window_whose_app_cleared_its_title() {
    let (backend, core, id) = given_window();
    let choice = core
        .transfer_candidates(id, Transfer::TakeBack)
        .unwrap()
        .remove(0);
    backend.state.lock().windows[0].title.clear();
    let again = core.transfer_candidates(id, Transfer::TakeBack).unwrap();
    assert_eq!(again.len(), 1);
    core.transfer_window(id, Transfer::TakeBack, &choice)
        .unwrap();
    assert_eq!(backend.state.lock().windows[0].bounds, HOME);
    assert!(
        core.transfer_candidates(id, Transfer::Give)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_window_that_returns_from_a_sibling_has_let_go_of_the_button_first() {
    // Which display a disconnect returns first changes from run to run.
    let exits = [["take back", "close", "quit"], ["disconnect"; 3]].into_iter();
    // The app may have moved the pressed control into the window from another one, or do so
    // once the button is on its way up.
    let docks = [(false, false), (true, false), (true, true)];
    let cases = exits.flatten().flat_map(|exit| docks.map(|d| (exit, d)));
    for (exit, (docked, late)) in cases {
        let (backend, core, id) = given_window();
        let (other, inside) = second_display(&core);
        let hwnd = backend.state.lock().windows[0].hwnd;
        backend.state.lock().windows[0].bounds = inside;
        let display = core.registry.lock().displays[&other].bounds;
        let mut press = click_with_ctrl(other, inside, display);
        press.insert("modifiers".into(), json!([]));
        press.insert("realInput".into(), json!(false));
        core.dispatch(1, "mouseDown", &press).unwrap();
        backend.state.lock().cancel_takes = Duration::from_millis(100);
        if docked {
            let mut state = backend.state.lock();
            let press = state.holding.remove(&hwnd).unwrap();
            state.holding.insert(hwnd + 1, press);
            state.held_in = (!late).then_some(hwnd);
            drop(state);
            let mut reg = core.registry.lock();
            let pressed = reg.displays.get_mut(&other).unwrap().pressed.as_mut();
            pressed.unwrap().hwnd = hwnd + 1;
        }
        if late {
            core.drop_press(other);
            backend.state.lock().held_in = Some(hwnd);
        }
        match exit {
            "take back" => take_back(&core, other),
            "close" => core.end_display_from_ui(id).unwrap(),
            "disconnect" => core.release_connection(1),
            _ => drop(core),
        }
        let state = backend.state.lock();
        assert_eq!(
            state.cancelled_presses,
            [hwnd + u64::from(docked)],
            "{exit}"
        );
        assert!(state.moved_while_held.is_empty(), "{exit}");
        assert_eq!(state.windows[0].bounds, HOME, "{exit}");
    }
}

#[test]
fn a_press_on_its_way_stops_when_the_user_takes_over() {
    let (backend, core, id) = given_window();
    let at = map(json!({
        "displayId": id, "x": 640.0, "y": 400.0, "modifiers": [], "realInput": false,
    }));
    let (hook, entered, release) = pause_once();
    backend.state.lock().post_hook = Some(hook);
    let pressing = std::thread::spawn({
        let core = Arc::clone(&core);
        move || core.dispatch(1, "mouseDown", &at)
    });
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    core.set_takeover(id, true).unwrap();
    release.send(()).unwrap();
    let err = pressing.join().unwrap().unwrap_err();
    assert_eq!(err.code, "forbidden", "{err}");
    assert!(err.message.contains("takeover"), "{err}");
    assert!(backend.state.lock().post_buttons.is_empty());
}

#[test]
fn input_stops_when_the_user_takes_over_while_its_policy_is_looked_up() {
    let at = json!({
        "x": 640.0, "y": 400.0, "deltaX": 0.0, "deltaY": -1.0, "modifiers": [],
        "realInput": false, "text": "hi", "keys": "Return", "button": "left", "count": 1, "viaInputMethod": false,
    });
    for method in ["click", "mouseDown", "scroll", "type", "key"] {
        let (backend, core, id) = given_window();
        let mut at = map(at.clone());
        at.insert("displayId".into(), json!(id));
        {
            let mut state = backend.state.lock();
            state.recipient = Some(4300);
            state.process_names.insert(4300, r"C:\guest.exe".into());
        }
        let (hook, entered, release) = pause_once();
        backend.state.lock().recipient_hook = Some(hook);
        let sending = std::thread::spawn({
            let core = Arc::clone(&core);
            move || core.dispatch(1, method, &at)
        });
        let waits = entered.recv_timeout(Duration::from_secs(5));
        assert!(waits.is_ok(), "{method}: {:?}", sending.join().unwrap());
        core.set_takeover(id, true).unwrap();
        release.send(()).unwrap();
        let err = sending.join().unwrap().unwrap_err();
        assert!(err.message.contains("takeover"), "{method}: {err}");
        let state = backend.state.lock();
        assert!(state.post_clicks.is_empty() && state.post_buttons.is_empty());
        assert!(state.post_scrolls.is_empty() && state.post_chars.is_empty());
        assert!(state.post_keys.is_empty(), "{method}");
    }
}

#[test]
fn a_window_that_a_late_drag_still_moves_is_not_taken_for_returned() {
    let (backend, core, id) = given_window();
    let astray = ScreenRect::new(HOME.x + 60, HOME.y + 60, HOME.width, HOME.height);
    {
        let mut state = backend.state.lock();
        state.windows[0].bounds = astray;
        state.unresponsive = Some(state.windows[0].hwnd);
        state.queued_moves.push(astray);
    }
    core.end_display_from_ui(id).unwrap();
    assert_eq!(backend.state.lock().queued_moves, [astray, HOME]);
    let hwnd = backend.state.lock().windows[0].hwnd;
    assert!(core.registry.lock().returning.contains_key(&hwnd));
}

#[test]
fn a_drag_that_rolls_back_while_its_window_is_checked_does_not_keep_it() {
    let (backend, core, id) = given_window();
    let agents = {
        let mut state = backend.state.lock();
        let agents = state.windows[0].bounds;
        state.windows[0].bounds = HOME;
        state.unresponsive = Some(state.windows[0].hwnd);
        state.queued_moves.push(agents);
        state.rolls_back = Some(agents);
        agents
    };
    assert_ne!(agents, HOME);
    core.end_display_from_ui(id).unwrap();
    let state = backend.state.lock();
    assert!(state.rolls_back.is_none());
    assert_eq!(state.windows[0].bounds, HOME);
}
